//! Local selection page: pick media without opening the Emby web UI.
//! Port of utils/local_browser.py; PAGE_HTML reused verbatim (page.html).
//! Browser only talks to loopback; all Emby requests carry Tsukimi identity.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path as AxumPath, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use etlp_config::matching::{PriorityRules, cmp_priority_orders};
use etlp_core::PlaybackData;
use etlp_media_server::{SYNTHETIC_SUBTITLE_INDEX_BASE, pick_by_prefer_rules};
use etlp_net::{HttpClient, RawRequest, auth_headers, wire_device_id};
use etlp_player::SyncEntry;

use crate::state::SharedState;

const PAGE_HTML: &str = include_str!("page.html");
const SESSION_FILENAME: &str = "local_browser_session.json";
/// Recent searches shared by the aggregate and single-server
/// search boxes, newest first. Stored with the other local
/// preferences in the session file (like aggregate_servers)
/// so the history follows the program, not one browser
/// profile, port or localhost/127.0.0.1 spelling. A term
/// longer than the cap is searched but not recorded rather
/// than truncated: a truncated entry would re-search the
/// wrong text when clicked.
const SEARCH_HISTORY_LIMIT: usize = 10;
const SEARCH_HISTORY_TERM_MAX_CHARS: usize = 200;
const LIST_CACHE_DAYS: i64 = 30;
const RESUME_CACHE_DAYS: i64 = 7;
/// Seasons/episode lists only: a newly released episode
/// must surface within a day even without the detail
/// page's manual refresh or tail-play force refresh.
/// Item meta, lists, resume and images keep their long
/// tiers — only the episode roster ages this fast.
const EPISODES_CACHE_DAYS: i64 = 1;
/// Minimum roster-cache age before a tail play (or the
/// mid-playback tail check) force-refreshes it: replaying
/// the tail within the hour reuses the roster fetched
/// moments ago instead of paying one request per play.
/// A new episode landing inside that hour is picked up
/// by the next check after it, the detail refresh
/// button, or the 1-day roster TTL.
const TAIL_FORCE_MIN_AGE_SEC: f64 = 3600.0;

/// True when a cached roster is old enough for a tail
/// force-refresh. Negative ages (clock skew) never are.
fn tail_force_due(age_sec: f64) -> bool {
    age_sec >= TAIL_FORCE_MIN_AGE_SEC
}
/// Short-window coalescing for resume fetches: a foreground
/// home render reuses a cache fetched this recently instead of
/// sending another identical request (mark/play/switch
/// background refreshes and rapid home returns land inside the
/// window). Data served is at most this old, and it was just
/// fetched from the server, so it is not the 7-day stale cache
/// the home refresh exists to bypass.
const RESUME_COALESCE_SEC: f64 = 10.0;
const RELOGIN_COOLDOWN_SEC: f64 = 60.0;
/// How long a just-hidden resume id is remembered locally so a
/// resume refresh that was already in flight when the hide landed
/// cannot resurrect the poster from its stale response. The
/// window only has to outlast one in-flight refresh (15 s
/// timeout, relogin included); 10 min is generous headroom, and
/// a fresh server response after the hide clears the entry
/// sooner (see filter_hidden_resume), so an item the user
/// resumes in another client comes back. Exception: an entry
/// is pinned (no TTL) when the resume cache file could be
/// neither scrubbed nor deleted, so the stale file (7-day TTL)
/// cannot resurrect the poster once the memory expires; a
/// fresh server response still clears a pinned entry through
/// the same restored path.
const HIDDEN_RESUME_TTL_SEC: f64 = 600.0;
const HIDDEN_RESUME_CAP: usize = 128;
const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
const IMAGE_TYPES: [&str; 6] =
    ["Primary", "Backdrop", "Thumb", "Logo", "Banner", "Art"];
const ITEM_FIELDS: &str = "PrimaryImageAspectRatio,BasicSyncInfo,MediaSourceCount,ProductionYear,CommunityRating,OfficialRating,RunTimeTicks";
const DETAIL_FIELDS: &str = "Overview,Genres,People,Studios,ProviderIds,Path,MediaSources,Chapters,Taglines,ProductionYear,CommunityRating,OfficialRating,RunTimeTicks,PremiereDate";
const EPISODE_FIELDS: &str = "MediaSources,Path,ProviderIds,Overview,RunTimeTicks,AlternateMediaSources,Chapters";
const IMAGE_EXTS: [(&str, &str); 6] = [
    ("image/jpeg", ".jpg"),
    ("image/png", ".png"),
    ("image/webp", ".webp"),
    ("image/gif", ".gif"),
    ("image/avif", ".avif"),
    ("image/bmp", ".bmp"),
];

#[derive(Debug)]
pub struct LocalError {
    pub message: String,
    pub status: u16,
}
impl LocalError {
    fn new(message: impl Into<String>, status: u16) -> Self {
        Self {
            message: message.into(),
            status,
        }
    }
    fn bad(message: impl Into<String>) -> Self {
        Self::new(message, 400)
    }
}
type LResult<T> = Result<T, LocalError>;

#[derive(Clone, Default)]
pub struct LocalCfg {
    pub image_days: i64,
    pub api_days: i64,
    pub cache_max_mb: i64,
    pub version_prefer: Vec<String>,
    pub subtitle_priority: Vec<String>,
}
impl LocalCfg {
    pub(crate) fn from_state(state: &SharedState) -> Self {
        let cfg = state
            .config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self {
            image_days: cfg.dev.local_browser_image_cache_days.max(0),
            api_days: cfg.dev.local_browser_api_cache_days.max(0),
            cache_max_mb: cfg.dev.local_browser_cache_max_mb.max(0),
            version_prefer: cfg.dev.version_prefer.clone(),
            subtitle_priority: cfg.dev.subtitle_priority.clone(),
        }
    }
}

fn now_epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}
fn sha_hex(text: &str) -> String {
    let mut h = Sha256::new();
    h.update(text.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}
fn valid_id(v: Option<&Value>) -> LResult<String> {
    let s = match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    // Underscore included: Emby media source ids look like
    // "mediasource_<item id>", and "_" is URL-unreserved, so
    // it cannot break out of a path segment or query value.
    let ok = !s.is_empty()
        && s.len() <= 64
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(s)
    } else {
        Err(LocalError::bad("条目 id 不对"))
    }
}
/// The optional media source a detail-page play pinned, if
/// any. Parsed (and rejected) before any server request, so
/// a malformed id costs no round trip. Missing, null and
/// empty keep the old meaning of "no pin"; a number is
/// accepted like item_id, and any other shape is rejected
/// instead of silently playing the default version with
/// the pinned version's track indexes applied to it.
fn parse_media_source_id(body: &Value) -> LResult<Option<String>> {
    match body.get("media_source_id") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(v) => valid_id(Some(v))
            .map(Some)
            .map_err(|_| LocalError::bad("媒体源 id 不对")),
    }
}
/// The one source matching `key` by Id, else by ItemId,
/// when that field's match is unique. Duplicate matches
/// on a field yield nothing from that field, but the
/// other field may still uniquely identify a source
/// (duplicate Ids where one source's ItemId also equals
/// the key). Only when neither field resolves uniquely
/// do callers fall back, instead of silently picking
/// whichever source was listed first.
fn unique_source_match<'a>(
    sources: &[&'a Value],
    key: &str,
) -> Option<&'a Value> {
    for field in ["Id", "ItemId"] {
        let matches: Vec<&&Value> = sources
            .iter()
            .filter(|s| s.get(field).is_some_and(|id| id_key(id) == key))
            .collect();
        if let [src] = matches.as_slice() {
            return Some(**src);
        }
    }
    None
}
/// Outcome of resolving a pinned media source against the
/// item as the server returns it now.
#[derive(Debug, PartialEq)]
enum PinResolution {
    /// The pin names a current source; carries its Id.
    Resolved(String),
    /// The current source list is present but the pin does
    /// not match it uniquely: the pinned version is gone
    /// (or ambiguous), so drop the pin and play default.
    Stale,
    /// The item response carries no usable source list, so
    /// there is no evidence the pin is stale. Keep it and
    /// let PlaybackInfo judge, as before this check existed.
    Unknown,
}
/// The detail page's version list can come from cache, so
/// the pin may name a source that has since been replaced;
/// sending it on would fail the downstream exact-id match
/// even though the item itself is playable. The pin may
/// also arrive in item-id form.
fn resolve_pinned_source(main: &Value, msid: &str) -> PinResolution {
    let Some(sources) = main
        .get("MediaSources")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    else {
        return PinResolution::Unknown;
    };
    if !sources
        .iter()
        .any(|s| s.get("Id").is_some_and(|id| !id_key(id).is_empty()))
    {
        return PinResolution::Unknown;
    }
    let key = id_key(&Value::String(msid.to_owned()));
    let refs: Vec<&Value> = sources.iter().collect();
    if let Some(src) = unique_source_match(&refs, &key) {
        let id = match src.get("Id") {
            Some(Value::String(v)) => v.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        };
        if !id.is_empty() {
            return PinResolution::Resolved(id);
        }
    }
    PinResolution::Stale
}
/// Whether a default-preselected pin should give way to
/// the version the current source list prefers. The detail
/// page preselects from its cached version list, which can
/// predate a newer release of the same episode (a web-dl
/// cached on day one, the preferred group's encode added
/// days later); the pin still resolves, so without this
/// the stale preselection silently beats version_prefer
/// for the cache TTL. Only a pin the frontend marks as
/// untouched preselection reaches here — a version picked
/// by hand is never overridden.
///
/// Returns None to keep the pin (it already is the
/// preferred version, or there is no usable source list
/// to judge by), or Some(replacement) to switch: the
/// preferred source's Id, or None when that source has
/// no unique Id to pin, leaving the choice to the
/// downstream version_prefer pick on the PlaybackInfo
/// list instead of guessing between duplicates.
fn default_pin_upgrade(
    cfg: &LocalCfg,
    main: &Value,
    pin_id: &str,
) -> Option<Option<String>> {
    let sources: Vec<&Value> = main
        .get("MediaSources")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|s| s.is_object()).collect())
        .unwrap_or_default();
    let winner = version_prefer_source(cfg, &sources)?;
    let winner_id = match winner.get("Id") {
        Some(Value::String(v)) => v.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    let winner_key = id_key(&Value::String(winner_id.clone()));
    if !winner_id.is_empty()
        && winner_key == id_key(&Value::String(pin_id.to_owned()))
    {
        return None;
    }
    let unique = !winner_id.is_empty()
        && sources
            .iter()
            .filter(|s| s.get("Id").is_some_and(|id| id_key(id) == winner_key))
            .count()
            == 1;
    Some(unique.then_some(winner_id))
}
fn clamp_int(v: Option<&Value>, lo: i64, hi: i64, fallback: i64) -> i64 {
    let n = match v {
        Some(Value::Number(n)) => {
            n.as_i64().or_else(|| n.as_f64().map(|f| f as i64))
        }
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    };
    n.unwrap_or(fallback).clamp(lo, hi)
}
fn clamp_str(s: Option<&str>, lo: i64, hi: i64, fallback: i64) -> i64 {
    clamp_int(
        s.map(|x| Value::String(x.to_owned())).as_ref(),
        lo,
        hi,
        fallback,
    )
}
/// Entry to take the playback token from after the
/// payload fetches: the freshly stored entry when it is
/// still the validated account (a relogin during the
/// fetches may have refreshed its token), otherwise the
/// validated entry itself — never the validated uid
/// paired with another account's token after a switch.
fn playback_entry_after_refetch(
    fresh: Option<Value>,
    validated: Value,
) -> Value {
    match fresh {
        Some(fresh)
            if id_key(&Value::String(
                str_field(&fresh, "user_id").to_owned(),
            )) == id_key(&Value::String(
                str_field(&validated, "user_id").to_owned(),
            )) =>
        {
            fresh
        }
        _ => validated,
    }
}

fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}
fn items_of(data: &Value) -> Vec<Value> {
    data.get("Items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}
fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
fn id_key(v: &Value) -> String {
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return String::new(),
    };
    let t = s.trim().to_lowercase().replace('-', "");
    if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) {
        let stripped = t.trim_start_matches('0');
        if stripped.is_empty() {
            "0".to_owned()
        } else {
            stripped.to_owned()
        }
    } else {
        t
    }
}

/// Cache kind for one series' episodes lists. The series
/// hash rides in the filename so settlement scrub can
/// select the played series' season files by name instead
/// of reading every cached series' episodes file to find
/// them. The id is id_key-normalized before hashing on
/// both sides — episodes_for passes the raw spelling,
/// scrub passes the already-normalized slot key (id_key
/// is idempotent) — so GUID case/hyphen and numeric
/// zero-padding variants land on the same filename.
fn episodes_cache_kind(series_id: &str) -> String {
    let key = id_key(&Value::String(series_id.to_owned()));
    format!("episodes_{}", &sha_hex(&key)[..16])
}

/// True when `item_id` is the last entry of a cached
/// episode list (matched by episode Id or by a media
/// source's ItemId, the alternate-version spelling).
/// Playing the cached tail is the one moment a stale
/// roster can strand the viewer: the next episode may
/// have landed on the server since the list was cached,
/// so the play path force-refreshes the list once
/// before assembling the playlist. Mid-list plays keep
/// the cached roster — the tail refresh fires when
/// playback reaches it.
fn episode_is_tail(eps: &[Value], item_id: &str) -> bool {
    let want = id_key(&Value::String(item_id.to_owned()));
    if want.is_empty() {
        return false;
    }
    let pos = eps.iter().rposition(|ep| {
        ep.get("Id").is_some_and(|id| id_key(id) == want)
            || ep
                .get("MediaSources")
                .and_then(Value::as_array)
                .is_some_and(|sources| {
                    sources.iter().any(|src| {
                        src.get("ItemId").is_some_and(|id| id_key(id) == want)
                    })
                })
    });
    let Some(pos) = pos else {
        return false;
    };
    // Multi-version rosters list the same episode as
    // several rows (e12a, e12b): every row of the final
    // episode is the tail, not just the last row, so
    // compare IndexNumber against the roster maximum.
    // Rows without an IndexNumber fall back to position.
    let index_of = |ep: &Value| ep.get("IndexNumber").and_then(Value::as_i64);
    // The maximum is only trustworthy when every row
    // carries an IndexNumber; a partial roster falls
    // back to position rather than crowning a mid-list
    // episode whose successors lack numbers.
    if eps.iter().all(|ep| index_of(ep).is_some()) {
        eps.iter().filter_map(index_of).max() == eps.get(pos).and_then(index_of)
    } else {
        pos + 1 == eps.len()
    }
}

/// Explicitly missing/virtual episode entry (the server
/// lists it but no file exists — e.g. missing-episodes
/// display for an unaired episode). Shared by the
/// next-up fallback and the tail new-episode check: a
/// missing entry is neither playable nor "newly
/// released", and reporting it would also burn the
/// toast dedupe key before the real episode lands.
/// Only explicit markers count; an empty Path alone
/// does not prove unplayable (remote .strm), so
/// PlaybackInfo stays the final judge there.
fn is_missing_episode(ep: &Value) -> bool {
    ep.get("LocationType")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind == "Virtual")
        || is_true(ep.get("IsMissing"))
        || is_true(ep.get("IsVirtualItem"))
}

/// A roster row that is actually an episode: a Type
/// present but not Episode (a season entry in a
/// malformed list) is not playable; a missing Type is
/// accepted as before.
fn is_episode_row(ep: &Value) -> bool {
    match ep.get("Type").and_then(Value::as_str) {
        Some(kind) => kind == "Episode",
        None => true,
    }
}

/// The next episode past `beyond_index` in a roster: the
/// smallest IndexNumber greater than it, with a usable
/// Id, in the same season (when both the watch and the
/// row carry a season number), and not a missing/virtual
/// placeholder. Multi-version rows share an index; any
/// qualifying row counts.
fn next_episode_beyond(
    eps: &[Value],
    beyond_index: i64,
    season_number: Option<i64>,
) -> Option<(String, i64)> {
    eps.iter()
        .filter(|ep| {
            is_episode_row(ep)
                && !is_missing_episode(ep)
                && has_usable_id(ep)
                && match (
                    season_number,
                    ep.get("ParentIndexNumber").and_then(Value::as_i64),
                ) {
                    (Some(want), Some(got)) => want == got,
                    _ => true,
                }
        })
        .filter_map(|ep| {
            let index = ep.get("IndexNumber").and_then(Value::as_i64)?;
            if index <= beyond_index {
                return None;
            }
            let id = match ep.get("Id") {
                Some(Value::String(s)) if !s.is_empty() => s.clone(),
                Some(Value::Number(n)) => n.to_string(),
                _ => return None,
            };
            Some((id, index))
        })
        .min_by_key(|(_, index)| *index)
}

pub fn normalize_server_url(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() || text.chars().any(|c| c.is_control() || c == ' ') {
        return Err("server address is empty or contains spaces".into());
    }
    let mut text = text.to_owned();
    if !text.contains("://") {
        let host_part = text.split('/').next().unwrap_or("");
        let hostname = host_part.rsplit('@').next().unwrap_or("");
        let port = if hostname.contains(':') {
            hostname.rsplit(':').next().unwrap_or("")
        } else {
            ""
        };
        let bare = hostname
            .split(':')
            .next()
            .unwrap_or("")
            .trim_matches(|c| c == '[' || c == ']')
            .to_lowercase();
        let is_local = bare == "localhost"
            || bare.ends_with(".local")
            || bare.parse::<std::net::IpAddr>().is_ok();
        let scheme = if port == "8920" {
            "https"
        } else if is_local || port == "8096" {
            "http"
        } else {
            "https"
        };
        text = format!("{scheme}://{text}");
    }
    let (scheme_raw, rest) = text
        .split_once("://")
        .ok_or("server address must be http(s)://host[:port]")?;
    let scheme = scheme_raw.to_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err("server address must be http(s)://host[:port]".into());
    }
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if authority.contains('@') {
        return Err("server address must not contain credentials".into());
    }
    if authority.is_empty() {
        return Err("server address must be http(s)://host[:port]".into());
    }
    // validate + normalize port (08096 == 8096, :0 dropped)
    let authority = {
        let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
            let (h, after) = stripped
                .split_once(']')
                .ok_or("server address must be http(s)://host[:port]")?;
            if h.is_empty() {
                return Err(
                    "server address must be http(s)://host[:port]".into()
                );
            }
            let port = match after.strip_prefix(':') {
                Some(p) => Some(
                    p.parse::<u16>().map_err(|_| "server port is invalid")?,
                ),
                None if after.is_empty() => None,
                None => return Err("server port is invalid".into()),
            };
            (format!("[{}]", h.to_lowercase()), port)
        } else if let Some((h, p)) = authority.rsplit_once(':') {
            if h.is_empty() || h.contains(':') {
                return Err(
                    "server address must be http(s)://host[:port]".into()
                );
            }
            (
                h.to_lowercase(),
                Some(p.parse::<u16>().map_err(|_| "server port is invalid")?),
            )
        } else {
            (authority.to_lowercase(), None)
        };
        match port {
            Some(0) | None => host,
            Some(p) => format!("{host}:{p}"),
        }
    };
    let mut path = path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches('/')
        .to_owned();
    let lower = path.to_lowercase();
    for suffix in ["/web/index.html", "/web"] {
        if lower.ends_with(suffix) {
            path.truncate(path.len() - suffix.len());
            break;
        }
    }
    if path.to_lowercase().ends_with("/emby") {
        path.truncate(path.len() - 5);
        path = path.trim_end_matches('/').to_owned();
    }
    if path.split('/').any(|seg| {
        seg == ".."
            || seg.eq_ignore_ascii_case("%2e%2e")
            || seg.eq_ignore_ascii_case(".%2e")
            || seg.eq_ignore_ascii_case("%2e.")
    }) {
        return Err("server path is invalid".into());
    }
    Ok(format!("{scheme}://{authority}{path}"))
}

// ── SessionStore ─────────────────────────────────────────────────────────────

pub struct SessionStore {
    path: PathBuf,
    data: Mutex<Value>,
    /// Per-process nonce sent with the history revision: if
    /// the session file is deleted or restored from an old
    /// backup across a restart, the revision restarts low
    /// and open tabs would discard every reply as stale.
    /// A changed epoch tells the page to reset its gate.
    /// Prefixed with the start time in milliseconds so the
    /// page can tell a newer restart from a delayed reply
    /// of an older one it never saw.
    epoch: String,
    /// Last accepted history-save sequence per page load,
    /// so a save the client already timed out on cannot
    /// land after its successor and reorder the list.
    /// `order` is least-recently-used first for eviction;
    /// the last field is the newest operation timestamp
    /// applied from any tab (same-browser clock), so a
    /// delayed save from one tab cannot resurrect history
    /// another tab already cleared.
    save_seqs: Mutex<(HashMap<String, u64>, VecDeque<String>, u64)>,
}

impl SessionStore {
    fn new(dir: &Path) -> Self {
        let path = dir.join(SESSION_FILENAME);
        // Regular-file read: a FIFO session store starts empty
        // instead of wedging startup in a blocking open.
        let mut data: Value = etlp_core::read_regular_file_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        let servers_ok = data
            .get("servers")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter(|(_, v)| v.is_object())
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect::<Map<_, _>>()
            })
            .unwrap_or_default();
        let first = servers_ok.keys().next().cloned();
        if let Some(obj) = data.as_object_mut() {
            obj.insert("servers".into(), Value::Object(servers_ok));
            let dev_ok = obj
                .get("device_id")
                .and_then(Value::as_str)
                .is_some_and(|s| {
                    valid_id(Some(&Value::String(s.to_owned()))).is_ok()
                });
            if !dev_ok {
                obj.insert(
                    "device_id".into(),
                    Value::String(uuid::Uuid::new_v4().simple().to_string()),
                );
            }
            let active_ok =
                obj.get("active").and_then(Value::as_str).is_some_and(|a| {
                    obj.get("servers")
                        .and_then(Value::as_object)
                        .is_some_and(|m| m.contains_key(a))
                });
            if !active_ok {
                obj.insert(
                    "active".into(),
                    first.map_or(Value::Null, Value::String),
                );
            }
        }
        Self {
            path,
            data: Mutex::new(data),
            epoch: format!(
                "{}-{}",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0),
                uuid::Uuid::new_v4().simple()
            ),
            save_seqs: Mutex::new((HashMap::new(), VecDeque::new(), 0)),
        }
    }

    fn save_locked(&self, data: &Value) -> bool {
        let tmp = self.path.with_extension(format!(
            "json.tmp-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let text = serde_json::to_string(data).unwrap_or_default();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            if let Ok(mut f) = etlp_core::open_regular_file_with_options(
                &tmp,
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600),
            ) {
                use std::io::Write;
                if f.write_all(text.as_bytes()).is_err() {
                    let _ = std::fs::remove_file(&tmp);
                    return false;
                }
            } else {
                return false;
            }
        }
        #[cfg(not(unix))]
        {
            if etlp_core::write_regular_file(&tmp, text.as_bytes()).is_err() {
                let _ = std::fs::remove_file(&tmp);
                return false;
            }
        }
        if std::fs::rename(&tmp, &self.path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return false;
        }
        true
    }

    fn with<T>(&self, f: impl FnOnce(&mut Value) -> T) -> T {
        let mut guard = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut guard)
    }
    fn with_save<T>(
        &self,
        f: impl FnOnce(&mut Value) -> LResult<T>,
    ) -> LResult<T> {
        let mut guard = self
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Roll back on any failure: memory must never claim
        // a change the disk does not have (state/version
        // would serve it until restart, then it vanishes).
        // The session file is small and saves are user-paced,
        // so cloning it per save is cheap.
        let backup = guard.clone();
        let out = match f(&mut guard) {
            Ok(out) => out,
            Err(e) => {
                *guard = backup;
                return Err(e);
            }
        };
        if !self.save_locked(&guard) {
            *guard = backup;
            return Err(LocalError::new("保存登录信息失败", 500));
        }
        Ok(out)
    }

    fn device_id(&self) -> String {
        self.with(|d| str_field(d, "device_id").to_owned())
    }
    fn servers_map(data: &Value) -> Map<String, Value> {
        data.get("servers")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    }
    fn display_name(url: &str, entry: &Value) -> String {
        let custom = str_field(entry, "custom_name");
        if !custom.is_empty() {
            return custom.to_owned();
        }
        let name = str_field(entry, "server_name");
        if !name.is_empty() {
            return name.to_owned();
        }
        url.to_owned()
    }
    fn active(&self) -> (Option<String>, Option<Value>) {
        self.with(|d| {
            let active =
                d.get("active").and_then(Value::as_str).map(str::to_owned);
            let entry = active.as_ref().and_then(|a| {
                d.get("servers")
                    .and_then(Value::as_object)
                    .and_then(|m| m.get(a))
                    .filter(|v| v.is_object())
                    .cloned()
            });
            if entry.is_none() {
                (None, None)
            } else {
                (active, entry)
            }
        })
    }
    fn entry(&self, server: &str) -> Option<Value> {
        self.with(|d| {
            d.get("servers")
                .and_then(Value::as_object)
                .and_then(|m| m.get(server))
                .cloned()
        })
    }
    fn aggregate_locked(data: &Value) -> Vec<String> {
        let servers: Vec<String> =
            Self::servers_map(data).keys().cloned().collect();
        match data.get("aggregate_servers").and_then(Value::as_array) {
            None => servers,
            Some(picked) => {
                let picked: Vec<&str> =
                    picked.iter().filter_map(Value::as_str).collect();
                servers
                    .into_iter()
                    .filter(|s| picked.contains(&s.as_str()))
                    .collect()
            }
        }
    }
    /// The stored history, normalised on every read so a
    /// hand-edited or older session file cannot surface
    /// blanks, duplicates (case-insensitive: re-searching
    /// "jojo" after "JOJO" is the same entry, newest casing
    /// wins), overlong terms or more than the limit. The
    /// page mirrors this rule for its optimistic update;
    /// keep the two in sync.
    fn search_history_locked(data: &Value) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if let Some(items) =
            data.get("search_history").and_then(Value::as_array)
        {
            // Bounded scan: a hand-edited file with a huge
            // array must not make every version poll walk it.
            for item in items.iter().take(SEARCH_HISTORY_LIMIT * 10) {
                let Some(term) = item.as_str().map(str::trim) else {
                    continue;
                };
                if term.is_empty()
                    || term.chars().count() > SEARCH_HISTORY_TERM_MAX_CHARS
                    || out
                        .iter()
                        .any(|t| t.to_lowercase() == term.to_lowercase())
                {
                    continue;
                }
                out.push(term.to_owned());
                if out.len() >= SEARCH_HISTORY_LIMIT {
                    break;
                }
            }
        }
        out
    }
    /// Monotonic revision of the history, bumped on every
    /// record/clear and persisted beside it (clearing the
    /// list must not reset it). The page drops poll/state
    /// replies carrying an older revision than one it has
    /// already adopted, so a slow reply generated before a
    /// save cannot revert the list after it.
    fn search_history_rev_locked(data: &Value) -> u64 {
        data.get("search_history_rev")
            .and_then(Value::as_u64)
            .unwrap_or(0)
    }
    fn bump_search_history_rev(
        obj: &mut Map<String, Value>,
        current: u64,
    ) -> u64 {
        let rev = current.saturating_add(1);
        obj.insert("search_history_rev".into(), json!(rev));
        rev
    }
    fn search_history(&self) -> (Vec<String>, u64) {
        self.with(|d| {
            (
                Self::search_history_locked(d),
                Self::search_history_rev_locked(d),
            )
        })
    }
    /// Record one dispatched search and return the list the
    /// page should show. An empty or overlong term is a
    /// no-op returning the current list (the search itself
    /// still ran; only the recording is skipped), so the
    /// page never has to surface an error for a search that
    /// worked.
    fn record_search(&self, term: &str) -> LResult<(Vec<String>, u64)> {
        let term = term.trim();
        if term.is_empty()
            || term.chars().count() > SEARCH_HISTORY_TERM_MAX_CHARS
        {
            return Ok(self.search_history());
        }
        let term = term.to_owned();
        self.with_save(|d| {
            let mut history = Self::search_history_locked(d);
            history.retain(|t| t.to_lowercase() != term.to_lowercase());
            history.insert(0, term);
            history.truncate(SEARCH_HISTORY_LIMIT);
            let mut rev = Self::search_history_rev_locked(d);
            if let Some(obj) = d.as_object_mut() {
                obj.insert(
                    "search_history".into(),
                    Value::Array(
                        history.iter().cloned().map(Value::String).collect(),
                    ),
                );
                rev = Self::bump_search_history_rev(obj, rev);
            }
            Ok((history, rev))
        })
        .map_err(|_| LocalError::new("保存搜索记录失败", 500))
    }
    fn clear_search_history(&self) -> LResult<(Vec<String>, u64)> {
        self.with_save(|d| {
            let mut rev = Self::search_history_rev_locked(d);
            if let Some(obj) = d.as_object_mut() {
                obj.remove("search_history");
                rev = Self::bump_search_history_rev(obj, rev);
            }
            Ok((Vec::new(), rev))
        })
        .map_err(|_| LocalError::new("保存搜索记录失败", 500))
    }
    /// Record/clear gated on the page's save sequence: a
    /// save at or below the last accepted sequence for that
    /// page load is a late arrival (the client timed it out
    /// and moved on) and is dropped, returning the current
    /// list. The sequence lock is held across the write so
    /// check and record cannot interleave out of order.
    /// Every save must carry client, seq and a valid ts;
    /// anything less is dropped, returning the current list.
    fn save_search_history(
        &self,
        client: Option<&str>,
        seq: Option<u64>,
        ts: Option<u64>,
        clear: bool,
        term: &str,
    ) -> LResult<(Vec<String>, u64)> {
        let apply = |store: &Self| {
            if clear {
                store.clear_search_history()
            } else {
                store.record_search(term)
            }
        };
        let (Some(client), Some(seq)) = (client, seq) else {
            // No shipped page saves without client+seq: the
            // endpoint and the sequenced protocol arrived in
            // the same commit, so an unsequenced save can
            // only be hand-crafted. Drop it rather than let
            // it bypass the ordering gates below.
            return Ok(self.search_history());
        };
        let mut guard = self
            .save_seqs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (seqs, order, last_ts) = &mut *guard;
        if seqs.get(client).is_some_and(|&last| seq <= last) {
            return Ok(self.search_history());
        }
        // A sequenced save must carry a valid operation
        // timestamp: a page from before ts existed (still
        // open across the upgrade) or a far-future ts must
        // not bypass cross-tab ordering by having no usable
        // ts. Drop it, returning the current list; the page
        // converges on refresh. The future tolerance is
        // small -- same-machine tabs share one clock, and a
        // tolerated future ts still pushes last_ts ahead of
        // honest saves until real time catches up.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let Some(ts) = ts.filter(|&ts| ts <= now_ms.saturating_add(60_000))
        else {
            return Ok(self.search_history());
        };
        // Cross-tab order: an operation timestamped before
        // the newest applied one is a late arrival, however
        // fresh its per-tab sequence is. Equal timestamps
        // apply in arrival order.
        if ts < *last_ts {
            return Ok(self.search_history());
        }
        let out = apply(self)?;
        *last_ts = (*last_ts).max(ts);
        // One entry per tab; cap the table by evicting the
        // least recently used, never active tabs en masse.
        if seqs.insert(client.to_owned(), seq).is_none() {
            order.push_back(client.to_owned());
            while order.len() > 128 {
                if let Some(old) = order.pop_front() {
                    seqs.remove(&old);
                }
            }
        } else if let Some(pos) = order.iter().position(|c| c == client) {
            order.remove(pos);
            order.push_back(client.to_owned());
        }
        Ok(out)
    }
    fn public_state(&self) -> Value {
        self.with(|d| {
            let servers = Self::servers_map(d);
            let server_list: Vec<Value> = servers
                .iter()
                .filter(|(_, e)| e.is_object())
                .map(|(url, e)| {
                    json!({"server": url,
                           "name": Self::display_name(url, e),
                           "custom_name": str_field(e, "custom_name")})
                })
                .collect();
            let active = d.get("active").and_then(Value::as_str).map(str::to_owned);
            let entry = active
                .as_ref()
                .and_then(|a| servers.get(a))
                .cloned()
                .unwrap_or_else(|| json!({}));
            let can_login = !str_field(&entry, "token").is_empty()
                || (!str_field(&entry, "username").is_empty()
                    && entry.get("password").is_some());
            json!({
                "logged_in": active.is_some() && can_login,
                "aggregate_servers": Self::aggregate_locked(d),
                "search_history": Self::search_history_locked(d),
                "search_history_rev":
                    Self::search_history_rev_locked(d),
                "search_history_epoch": self.epoch,
                "server": active,
                "name": active.as_ref().map_or(String::new(), |a| Self::display_name(a, &entry)),
                "custom_name": str_field(&entry, "custom_name"),
                "username": str_field(&entry, "username"),
                "servers": server_list,
            })
        })
    }
    fn set_aggregate(&self, picked: &Value) -> LResult<()> {
        let arr = picked
            .as_array()
            .ok_or_else(|| LocalError::bad("聚合搜索选择不对"))?;
        let mut names = Vec::new();
        for v in arr {
            names.push(
                v.as_str()
                    .ok_or_else(|| LocalError::bad("聚合搜索选择不对"))?
                    .to_owned(),
            );
        }
        self.with_save(|d| {
            let servers = Self::servers_map(d);
            if names.iter().any(|n| !servers.contains_key(n)) {
                return Err(LocalError::bad("聚合搜索选择不对"));
            }
            let ordered: Vec<Value> = servers
                .keys()
                .filter(|k| names.contains(k))
                .map(|k| Value::String(k.clone()))
                .collect();
            if let Some(obj) = d.as_object_mut() {
                obj.insert("aggregate_servers".into(), Value::Array(ordered));
            }
            Ok(())
        })
    }
    fn check_name(name: &Value) -> LResult<String> {
        match name {
            Value::Null => Ok(String::new()),
            Value::String(s) => Ok(s.trim().chars().take(60).collect()),
            _ => Err(LocalError::bad("服务器名称不对")),
        }
    }
    fn rename(&self, server: &str, name: &Value) -> LResult<()> {
        let name = Self::check_name(name)?;
        self.with_save(|d| {
            let servers =
                d.get_mut("servers")
                    .and_then(Value::as_object_mut)
                    .ok_or_else(|| LocalError::new("该服务器尚未登录", 404))?;
            let entry = servers
                .get_mut(server)
                .and_then(Value::as_object_mut)
                .ok_or_else(|| LocalError::new("该服务器尚未登录", 404))?;
            if name.is_empty() {
                entry.remove("custom_name");
            } else {
                entry.insert("custom_name".into(), Value::String(name));
            }
            Ok(())
        })
    }
    fn put(&self, server: &str, entry: Value, activate: bool) {
        let _ = self.with_save(|d| {
            if let Some(obj) = d.as_object_mut() {
                if let Some(servers) =
                    obj.get_mut("servers").and_then(Value::as_object_mut)
                {
                    servers.insert(server.to_owned(), entry);
                }
                if activate {
                    obj.insert(
                        "active".into(),
                        Value::String(server.to_owned()),
                    );
                }
            }
            Ok(())
        });
    }
    fn switch(&self, server: &str) -> LResult<()> {
        self.with_save(|d| {
            if !Self::servers_map(d).contains_key(server) {
                return Err(LocalError::new("该服务器尚未登录", 404));
            }
            if let Some(obj) = d.as_object_mut() {
                obj.insert("active".into(), Value::String(server.to_owned()));
            }
            Ok(())
        })
    }
    fn replace(&self, old: &str, new: &str, entry: Value) -> LResult<()> {
        self.with_save(|d| {
            let servers = Self::servers_map(d);
            if !servers.contains_key(old) {
                return Err(LocalError::new("该服务器尚未登录", 404));
            }
            if new != old && servers.contains_key(new) {
                return Err(LocalError::bad("这个服务器地址已经保存过了"));
            }
            let mut rebuilt = Map::new();
            for (k, v) in servers {
                if k == old {
                    rebuilt.insert(new.to_owned(), entry.clone());
                } else {
                    rebuilt.insert(k, v);
                }
            }
            if let Some(obj) = d.as_object_mut() {
                obj.insert("servers".into(), Value::Object(rebuilt));
                if obj.get("active").and_then(Value::as_str) == Some(old) {
                    obj.insert("active".into(), Value::String(new.to_owned()));
                }
                if let Some(agg) = obj
                    .get_mut("aggregate_servers")
                    .and_then(Value::as_array_mut)
                {
                    for v in agg.iter_mut() {
                        if v.as_str() == Some(old) {
                            *v = Value::String(new.to_owned());
                        }
                    }
                }
            }
            Ok(())
        })
    }
    fn reorder(&self, order: &Value) -> LResult<()> {
        let arr = order
            .as_array()
            .ok_or_else(|| LocalError::bad("服务器排序不对"))?;
        let mut names = Vec::new();
        for v in arr {
            names.push(
                v.as_str()
                    .ok_or_else(|| LocalError::bad("服务器排序不对"))?
                    .to_owned(),
            );
        }
        self.with_save(|d| {
            let servers = Self::servers_map(d);
            let mut sorted_new = names.clone();
            sorted_new.sort();
            let mut sorted_old: Vec<String> = servers.keys().cloned().collect();
            sorted_old.sort();
            if sorted_new != sorted_old {
                return Err(LocalError::bad("服务器排序不对"));
            }
            let mut rebuilt = Map::new();
            for name in &names {
                if let Some(v) = servers.get(name) {
                    rebuilt.insert(name.clone(), v.clone());
                }
            }
            if let Some(obj) = d.as_object_mut() {
                obj.insert("servers".into(), Value::Object(rebuilt));
            }
            Ok(())
        })
    }
    fn remove(&self, server: Option<&str>) {
        let _ = self.with_save(|d| {
            let target = server.map(str::to_owned).or_else(|| {
                d.get("active").and_then(Value::as_str).map(str::to_owned)
            });
            if let Some(target) = target
                && let Some(obj) = d.as_object_mut()
            {
                if let Some(servers) =
                    obj.get_mut("servers").and_then(Value::as_object_mut)
                {
                    servers.remove(&target);
                }
                if let Some(agg) = obj
                    .get_mut("aggregate_servers")
                    .and_then(Value::as_array_mut)
                {
                    agg.retain(|v| v.as_str() != Some(target.as_str()));
                }
                if obj.get("active").and_then(Value::as_str)
                    == Some(target.as_str())
                {
                    let first = obj
                        .get("servers")
                        .and_then(Value::as_object)
                        .and_then(|m| m.keys().next().cloned());
                    obj.insert(
                        "active".into(),
                        first.map_or(Value::Null, Value::String),
                    );
                }
            }
            Ok(())
        });
    }
}

// ── Emby client + cache ──────────────────────────────────────────────────────

pub struct LocalClient {
    store: SessionStore,
    cache_root: PathBuf,
    resume_version: AtomicU64,
    /// Bumped when apply_played_marks sees a confirmed mark
    /// or an unconfirmed completion for a locally saved
    /// server+user, so an open detail page re-reads its
    /// episode list and ticks episodes just watched. The
    /// bump is tied to the mark event, not to whether a
    /// cache file happened to change: with caching disabled
    /// or the cache cleared mid-playback there is no file
    /// to patch, but the open page still needs the signal
    /// (its re-read then refetches server truth). Same
    /// epoch seed as resume_version.
    played_version: AtomicU64,
    relogin_lock: tokio::sync::Mutex<()>,
    last_relogin: Mutex<HashMap<String, f64>>,
    pruned: AtomicBool,
    timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Serializes cache file writes/scrubs/deletes so parallel
    /// scrubs (or a scrub racing a refresh write) cannot
    /// overwrite each other with stale read-modify-write data.
    cache_lock: Mutex<()>,
    /// prefix -> [(item id, hidden-at epoch, pinned)], see
    /// HIDDEN_RESUME_TTL_SEC. Pinned entries skip the TTL.
    hidden_resume: Mutex<HiddenResume>,
    /// Serializes resume network fetches so concurrent home
    /// renders / background refreshes merge into one request:
    /// waiters re-check the cache and the last attempt's
    /// recorded outcome after acquiring it, so a fetch that
    /// just landed — fresh, stale fallback, or failed — turns
    /// them into reuses instead of repeat requests. Cache
    /// hits never take this lock.
    resume_fetch_lock: tokio::sync::Mutex<()>,
    /// Outcomes of recent fetches that actually reached the
    /// server, reusable for RESUME_COALESCE_SEC after they
    /// finished (see FetchAttempts). Explicit invalidations
    /// (cache clear, login, mark, play) clear them and bump
    /// the generation so a negative-cached failure cannot
    /// block the user's intent — including one from a fetch
    /// that was still in flight when the invalidation landed.
    fetch_attempts: Mutex<FetchAttempts>,
    /// Striped locks serializing fetches per cache file, so
    /// concurrent tabs merge into one request (waiters reuse
    /// the recorded attempt) without serializing unrelated
    /// reads against each other: the home page fires latest
    /// plus two library rows at once, and a single lock
    /// would queue them behind a slow server. A stripe
    /// collision between different files only costs a wait,
    /// never correctness.
    fetch_stripes: [tokio::sync::Mutex<()>; FETCH_STRIPES],
}

/// Number of striped locks for fetch merging. 256 keeps
/// the chance that any two of a detail page's four
/// concurrent fetches (item/seasons/episodes/next-up)
/// collide on one stripe (and serialize) at ~2%.
const FETCH_STRIPES: usize = 256;
/// Cap on recorded shared attempts; expired entries are
/// pruned on every record, this only bounds a burst of
/// distinct files inside one coalesce window. 128 leaves
/// headroom for aggregate mode, where one search or
/// favorites read records one file per server.
const SHARED_ATTEMPT_CAP: usize = 128;

/// Recorded fetch outcomes for coalescing, plus the
/// invalidation generation they belong to. A fetch captures
/// the generation before it starts and records only if it is
/// unchanged when it lands, so an explicit invalidation
/// (which clears the records and bumps the generation under
/// this same lock) cannot be undone by an in-flight fetch
/// completing afterwards with pre-invalidation data — the
/// stale-401-after-relogin race. Resume keeps a single
/// slot keyed by cache file: different servers/users/limits
/// are different payloads and must not cover for each other,
/// so interleaved fetches for different files simply lose
/// the merge. Every other kind shares a small map instead,
/// since the page legitimately fetches several of them at
/// once (home rows, detail plus seasons/episodes/next-up)
/// and each must merge independently.
#[derive(Default)]
struct FetchAttempts {
    generation: u64,
    resume: Option<ResumeAttempt>,
    shared: HashMap<PathBuf, ResumeAttempt>,
}

/// Why a resume payload is being read; decides whether the
/// local cache may answer instead of the server.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ResumeFetch {
    /// Background redraw / plain read: cache within its TTL.
    Cached,
    /// Foreground home render (page open, returning home):
    /// refetch unless the cache was fetched within
    /// RESUME_COALESCE_SEC.
    Home,
    /// Background refresh after mark/play/switch: refetch
    /// unless a fetch that started at or after `not_before`
    /// already refreshed the cache (concurrent merge).
    Background,
}

/// Where a resume payload actually came from. The
/// stale-fallback state matters: the network was attempted
/// and failed, so a caller must not retry the same fetch
/// (the page's stale-while-revalidate second phase) and must
/// not treat the payload as authoritative for hidden items.
/// Coalesced is a fresh server payload fetched by a
/// concurrent/recent attempt and shared with this caller:
/// authoritative for hidden items like Network, but this
/// caller did not fetch it, so it must not bump
/// resume_version again (the fetching caller did, or a
/// background refresh is about to).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PayloadSource {
    Cache,
    Network,
    Coalesced,
    StaleFallback,
}

impl PayloadSource {
    /// This very call fetched fresh data from the server;
    /// the resume_version bump gate.
    fn is_from_network(self) -> bool {
        self == PayloadSource::Network
    }
    /// The payload is a fresh server response (fetched by
    /// this call or shared from a coalesced attempt), so a
    /// hidden item it still lists was resumed elsewhere.
    fn authoritative(self) -> bool {
        matches!(self, PayloadSource::Network | PayloadSource::Coalesced)
    }
    /// The network was attempted for this payload, so the
    /// page must not retry the fetch in a second phase.
    fn attempted_network(self) -> bool {
        self != PayloadSource::Cache
    }
}

/// One completed resume network attempt, recorded so
/// concurrent waiters and requests inside the coalesce
/// window share its outcome instead of repeating the
/// request — including failures, which the disk cache alone
/// cannot merge (a stale fallback leaves the cache file's
/// timestamp untouched, an error leaves nothing, and with
/// api_days=0 there is no cache file at all). Keyed by
/// cache file, which encodes server, user and limit.
/// `started` is when the request went out (the hidden
/// filter's and Background mode's reference point),
/// `finished` when the outcome landed (the reuse window's
/// reference point, so a slow fetch still coalesces the
/// requests that piled up behind it).
#[derive(Clone)]
struct ResumeAttempt {
    file: PathBuf,
    started: f64,
    finished: f64,
    outcome: ResumeOutcome,
}

#[derive(Clone)]
enum ResumeOutcome {
    /// Fresh server payload.
    Fresh(Value),
    /// Fetch failed; this is the stale cache payload served
    /// instead. Not authoritative for hidden items.
    Stale(Value),
    /// Fetch failed with nothing to fall back to; replayed
    /// verbatim inside the window (negative caching).
    Failed { status: u16, message: String },
}

/// Whether `attempt` may answer a resume read for `file`
/// instead of a new server request: same cache file,
/// finished within the coalesce window, and — Background
/// only — started at or after the triggering event, so
/// pre-event data (or a pre-event failure) cannot satisfy a
/// post-event refresh. Home/Cached reads have no event to
/// stay ahead of and may reuse any in-window outcome.
fn resume_attempt_reusable(
    attempt: &ResumeAttempt,
    file: &Path,
    mode: ResumeFetch,
    not_before: f64,
    now: f64,
) -> bool {
    attempt.file == file
        && (0.0..RESUME_COALESCE_SEC).contains(&(now - attempt.finished))
        && (mode != ResumeFetch::Background || attempt.started >= not_before)
}

/// Whether the cached resume payload may answer this read.
/// `age` is the cache file's age in seconds, `ttl` its tier
/// TTL (0 = caching disabled, never serve), `last_fetch` the
/// start epoch of the last successful network fetch for this
/// cache file, and `not_before` the triggering event's epoch
/// (Background only).
fn resume_serve_cache(
    mode: ResumeFetch,
    age: Option<f64>,
    ttl: f64,
    last_fetch: Option<f64>,
    not_before: f64,
) -> bool {
    if ttl <= 0.0 {
        return false;
    }
    let Some(age) = age else { return false };
    match mode {
        ResumeFetch::Cached => (0.0..ttl).contains(&age),
        ResumeFetch::Home => (0.0..RESUME_COALESCE_SEC).contains(&age),
        ResumeFetch::Background => {
            (0.0..RESUME_COALESCE_SEC).contains(&age)
                && last_fetch.is_some_and(|start| start >= not_before)
        }
    }
}

/// Bump `version` for a completed network resume fetch and
/// return the new value for the requesting tab to adopt as
/// its poll baseline — but only if the version still equals
/// `before` (recorded before the fetch started). If another
/// bump landed meanwhile (a hide in another tab, a background
/// refresh), the returned value would silently include it:
/// the tab would adopt a baseline covering a change its
/// rendered data predates, and the poll would never redraw
/// it. In that case still bump (other tabs need the sync for
/// this fetch) but return None, leaving the tab's baseline
/// behind so its next poll redraws from the current cache.
/// The compare-exchange closes the window between checking
/// and bumping; a lost race is exactly the changed case.
fn bump_resume_version(version: &AtomicU64, before: u64) -> Option<u64> {
    match version.compare_exchange(
        before,
        before + 1,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => Some(before + 1),
        Err(_) => {
            version.fetch_add(1, Ordering::AcqRel);
            None
        }
    }
}

/// Whether a successful mark_played should spawn the
/// background resume refresh, which reads the *active*
/// server's resume. A mark bound to a named non-active
/// server (a switch raced the click) already dropped that
/// server's resume cache inside mark_played; refreshing the
/// active server would spend a request on data the mark did
/// not touch. No server named (older page) keeps the
/// historical always-refresh behavior.
fn mark_refreshes_resume(body: &Value, active: Option<&str>) -> bool {
    match body
        .get("server")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        None => true,
        Some(named) => Some(named) == active,
    }
}

/// Whether a completed resume read should bump (and return)
/// the global `resume_version`: only a real network refresh
/// for the currently active server wakes other home tabs.
/// A named non-active read (or an active read overtaken by a
/// switch while in flight) must not churn active-server tabs.
fn resume_bumps_version(
    source: PayloadSource,
    server: Option<&str>,
    active: Option<&str>,
) -> bool {
    source.is_from_network() && server.is_some() && server == active
}

/// prefix -> [(item id, hidden-at epoch, pinned)]
type HiddenResume = HashMap<String, Vec<(String, f64, bool)>>;

type Params = Vec<(String, String)>;

/// Parameters for [`LocalClient::episodes_for`].
struct EpisodesRequest<'a> {
    http: &'a HttpClient,
    cfg: &'a LocalCfg,
    server: &'a str,
    entry: &'a Value,
    series: Option<&'a str>,
    season: Option<&'a str>,
    force: bool,
}

impl LocalClient {
    pub fn new(dir: &Path) -> Self {
        let cache_root = dir.join("cache");
        // legacy migration
        let legacy = dir.join("local_browser_cache").join("images");
        let images = cache_root.join("images");
        if legacy.is_dir() {
            let _ = std::fs::create_dir_all(&images);
            if let Ok(entries) = std::fs::read_dir(&legacy) {
                for e in entries.flatten() {
                    let dest = images.join(e.file_name());
                    if !dest.exists() {
                        let _ = std::fs::rename(e.path(), &dest);
                    }
                }
            }
            let _ = std::fs::remove_dir(&legacy);
            let _ = std::fs::remove_dir(dir.join("local_browser_cache"));
        }
        Self {
            store: SessionStore::new(dir),
            cache_root,
            // Seed with the start epoch, not 0: a tab left open
            // across a backend restart holds the old version,
            // and a counter restarting from small numbers could
            // climb back to exactly that value before the tab's
            // next poll, silently swallowing one sync. Epoch
            // seconds stay far inside JS safe integers; only a
            // clock rollback across restarts could still collide.
            resume_version: AtomicU64::new(now_epoch() as u64),
            played_version: AtomicU64::new(now_epoch() as u64),
            relogin_lock: tokio::sync::Mutex::new(()),
            last_relogin: Mutex::new(HashMap::new()),
            pruned: AtomicBool::new(false),
            timer: Mutex::new(None),
            cache_lock: Mutex::new(()),
            hidden_resume: Mutex::new(HashMap::new()),
            resume_fetch_lock: tokio::sync::Mutex::new(()),
            fetch_attempts: Mutex::new(FetchAttempts::default()),
            fetch_stripes: std::array::from_fn(|_| tokio::sync::Mutex::new(())),
        }
    }

    fn headers(
        &self,
        token: Option<&str>,
        user_id: Option<&str>,
    ) -> Vec<(String, String)> {
        // UA is set once by HttpClient::prepare.
        let mut h = vec![("Accept".into(), "application/json".into())];
        let uid = if token.is_some() { user_id } else { None };
        h.extend(auth_headers(&self.store.device_id(), uid, token));
        h
    }

    #[allow(clippy::too_many_arguments)]
    async fn request(
        &self,
        http: &HttpClient,
        server: &str,
        path: &str,
        token: Option<&str>,
        user_id: Option<&str>,
        params: &Params,
        body: Option<&Value>,
        timeout: u64,
        method: &str,
        retry: u32,
    ) -> LResult<Value> {
        self.request_inner(
            http, server, path, token, user_id, params, body, timeout, method,
            retry, true,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn request_inner(
        &self,
        http: &HttpClient,
        server: &str,
        path: &str,
        token: Option<&str>,
        user_id: Option<&str>,
        params: &Params,
        body: Option<&Value>,
        timeout: u64,
        method: &str,
        retry: u32,
        get_json: bool,
    ) -> LResult<Value> {
        let url = format!("{server}/emby/{path}");
        let pref: Vec<(&str, &str)> = params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let (status, _, bytes) = http
            .request_raw(RawRequest {
                method,
                url: &url,
                params: &pref,
                headers: &self.headers(token, user_id),
                body,
                timeout: Duration::from_secs(timeout),
                retry,
            })
            .await
            .map_err(|e| {
                LocalError::new(format!("连不上服务器：{}", err_kind(&e)), 502)
            })?;
        if let Some(e) = status_error(status) {
            return Err(e);
        }
        // Write replies (HideFromResume etc.) are not JSON-parsed:
        // 204/empty/plain bodies are success, only the status
        // counts. Tsukimi's post() likewise ignores the body.
        if !get_json || bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes)
            .map_err(|_| LocalError::new("服务器返回的不是 JSON", 502))
    }

    fn session(&self) -> LResult<(String, Value)> {
        let (server, entry) = self.store.active();
        match (server, entry) {
            (Some(s), Some(e)) => Ok((s, e)),
            _ => Err(LocalError::new("尚未登录", 401)),
        }
    }

    async fn authenticate(
        &self,
        http: &HttpClient,
        server: &str,
        username: &str,
        password: &str,
    ) -> LResult<Value> {
        let url = format!("{server}/emby/Users/AuthenticateByName");
        let body = json!({"Username": username, "Pw": password});
        let (status, _, bytes) = http
            .request_raw(RawRequest {
                method: "POST",
                url: &url,
                params: &[],
                headers: &self.headers(None, None),
                body: Some(&body),
                timeout: Duration::from_secs(15),
                retry: 1,
            })
            .await
            .map_err(|e| {
                LocalError::new(format!("连不上服务器：{}", err_kind(&e)), 502)
            })?;
        if status == 401 || status == 403 {
            return Err(LocalError::new("用户名或密码不对", 401));
        }
        if !(200..300).contains(&status) {
            return Err(LocalError::new(
                format!("登录失败，服务器返回 HTTP {status}"),
                502,
            ));
        }
        let data: Value = serde_json::from_slice(&bytes)
            .map_err(|_| LocalError::new("登录响应不完整", 502))?;
        let token = str_field(&data, "AccessToken");
        let user = data.get("User").cloned().unwrap_or_else(|| json!({}));
        let uid = str_field(&user, "Id");
        if token.is_empty()
            || valid_id(Some(&Value::String(uid.to_owned()))).is_err()
        {
            return Err(LocalError::new("登录响应不完整", 502));
        }
        let display = str_field(&user, "Name");
        Ok(json!({
            "token": token,
            "user_id": uid,
            "username": username,
            "display_name": if display.is_empty() { username } else { display },
            "password": password,
        }))
    }

    async fn relogin(
        &self,
        http: &HttpClient,
        server: &str,
        stale: &Value,
    ) -> LResult<Value> {
        let _guard = self.relogin_lock.lock().await;
        if let Some(current) = self.store.entry(server) {
            let tok = str_field(&current, "token");
            if !tok.is_empty() && tok != str_field(stale, "token") {
                return Ok(current);
            }
        }
        let entry = self.store.entry(server).unwrap_or_else(|| stale.clone());
        let username = str_field(&entry, "username").to_owned();
        if username.is_empty() || entry.get("password").is_none() {
            return Err(LocalError::new("登录已失效，请重新登录", 401));
        }
        let password = str_field(&entry, "password").to_owned();
        {
            let last = self
                .last_relogin
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(t) = last.get(server)
                && now_epoch() - t < RELOGIN_COOLDOWN_SEC
            {
                return Err(LocalError::new(
                    "登录已失效或账号无权访问，请重新登录",
                    401,
                ));
            }
        }
        match self.authenticate(http, server, &username, &password).await {
            Ok(mut new_entry) => {
                self.mark_relogin(server);
                if let Some(obj) = new_entry.as_object_mut() {
                    for key in [
                        "server_name",
                        "server_version",
                        "server_id",
                        "custom_name",
                    ] {
                        let v = str_field(&entry, key);
                        if !v.is_empty() {
                            obj.insert(key.into(), Value::String(v.to_owned()));
                        }
                    }
                }
                let current = self.store.entry(server);
                match current {
                    Some(cur)
                        if str_field(&cur, "username") == username
                            && str_field(&cur, "password") == password =>
                    {
                        self.store.put(server, new_entry.clone(), false);
                        Ok(new_entry)
                    }
                    _ => Err(LocalError::new("登录已失效，请重新登录", 401)),
                }
            }
            Err(e) => {
                if e.status == 401 {
                    self.mark_relogin(server);
                }
                Err(e)
            }
        }
    }
    fn mark_relogin(&self, server: &str) {
        self.last_relogin
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(server.to_owned(), now_epoch());
    }

    async fn get(
        &self,
        http: &HttpClient,
        server: &str,
        entry: &Value,
        path: &str,
        params: &Params,
        timeout: u64,
    ) -> LResult<Value> {
        let mut entry = entry.clone();
        if str_field(&entry, "token").is_empty() {
            entry = self.relogin(http, server, &entry).await?;
        }
        let token = str_field(&entry, "token").to_owned();
        let uid = str_field(&entry, "user_id").to_owned();
        match self
            .request(
                http,
                server,
                path,
                Some(&token),
                Some(&uid),
                params,
                None,
                timeout,
                "GET",
                2,
            )
            .await
        {
            Err(e) if e.status == 401 => {
                let entry = self.relogin(http, server, &entry).await?;
                let token = str_field(&entry, "token").to_owned();
                let uid = str_field(&entry, "user_id").to_owned();
                self.request(
                    http,
                    server,
                    path,
                    Some(&token),
                    Some(&uid),
                    params,
                    None,
                    timeout,
                    "GET",
                    2,
                )
                .await
            }
            other => other,
        }
    }

    /// Write via the caller's already-resolved (server, entry):
    /// resolving the session again here could send the request
    /// to a different server than the caller computed the path
    /// and cache prefix for (another tab switching servers in
    /// between). The path is built per attempt from the current
    /// entry's uid, so a relogin that changes the uid still
    /// produces a matching path. Returns the entry actually
    /// used. Retry is 1 on both attempts (minimum requests);
    /// only idempotent writes may use this (401 relogin resend).
    async fn send(
        &self,
        http: &HttpClient,
        server: &str,
        entry: &Value,
        path: impl Fn(&str) -> String,
        method: &str,
    ) -> LResult<Value> {
        let mut entry = entry.clone();
        if str_field(&entry, "token").is_empty() {
            entry = self.relogin(http, server, &entry).await?;
        }
        let attempt = |entry: &Value| {
            let token = str_field(entry, "token").to_owned();
            let uid = str_field(entry, "user_id").to_owned();
            let path = path(&uid);
            async move {
                self.request(
                    http,
                    server,
                    &path,
                    Some(&token),
                    Some(&uid),
                    &vec![],
                    None,
                    15,
                    method,
                    1,
                )
                .await
            }
        };
        match attempt(&entry).await {
            Err(e) if e.status == 401 => {
                let entry = self.relogin(http, server, &entry).await?;
                attempt(&entry).await?;
                Ok(entry)
            }
            Ok(_) => Ok(entry),
            Err(e) => Err(e),
        }
    }

    /// POST a write whose reply body carries nothing (Tsukimi's
    /// post() shape): params + JSON body, status-only success,
    /// one relogin retry on 401 (403 does not retry). Takes the
    /// caller's resolved (server, entry) and builds path+params
    /// per attempt from the current uid, like send(). Returns
    /// the entry actually used. Callers must only use it for
    /// idempotent writes, since a 401 retry re-sends the request.
    async fn send_write(
        &self,
        http: &HttpClient,
        server: &str,
        entry: &Value,
        request: impl Fn(&str) -> (String, Params),
        body: &Value,
    ) -> LResult<Value> {
        let mut entry = entry.clone();
        if str_field(&entry, "token").is_empty() {
            entry = self.relogin(http, server, &entry).await?;
        }
        let attempt = |entry: &Value| {
            let token = str_field(entry, "token").to_owned();
            let uid = str_field(entry, "user_id").to_owned();
            let (path, params) = request(&uid);
            async move {
                self.request_inner(
                    http,
                    server,
                    &path,
                    Some(&token),
                    Some(&uid),
                    &params,
                    Some(body),
                    15,
                    "POST",
                    1,
                    false,
                )
                .await
            }
        };
        match attempt(&entry).await {
            Err(e) if e.status == 401 => {
                let entry = self.relogin(http, server, &entry).await?;
                attempt(&entry).await?;
                Ok(entry)
            }
            Ok(_) => Ok(entry),
            Err(e) => Err(e),
        }
    }

    // cache helpers
    fn prefix(server: &str, entry: &Value) -> String {
        sha_hex(&format!("{}|{}", server, str_field(entry, "user_id")))[..16]
            .to_owned()
    }
    fn api_dir(&self) -> PathBuf {
        self.cache_root.join("api")
    }
    fn image_dir(&self) -> PathBuf {
        self.cache_root.join("images")
    }
    fn tier_ttl(cfg: &LocalCfg, tier: &str) -> f64 {
        if cfg.api_days == 0 {
            return 0.0;
        }
        let days = match tier {
            "list" => LIST_CACHE_DAYS.min(cfg.api_days),
            "resume" => RESUME_CACHE_DAYS.min(cfg.api_days),
            "episodes" => EPISODES_CACHE_DAYS.min(cfg.api_days),
            _ => cfg.api_days,
        };
        days as f64 * 86400.0
    }
    fn cache_file(
        &self,
        server: &str,
        entry: &Value,
        kind: &str,
        path: &str,
        params: &Params,
    ) -> PathBuf {
        let mut sorted = params.clone();
        sorted.sort();
        let canonical = serde_json::to_string(
            &sorted
                .iter()
                .cloned()
                .collect::<std::collections::BTreeMap<_, _>>(),
        )
        .unwrap_or_default();
        let key = sha_hex(&format!("{path}?{canonical}"));
        self.api_dir().join(format!(
            "{}_{}_v1_{}.json",
            Self::prefix(server, entry),
            kind,
            key
        ))
    }
    fn read_cache(&self, file: &Path) -> Option<(f64, Value)> {
        let text = etlp_core::read_regular_file_to_string(file).ok()?;
        let data: Value = serde_json::from_str(&text).ok()?;
        let fetched = data.get("fetched_at")?.as_f64()?;
        Some((fetched, data.get("data")?.clone()))
    }
    /// Only the stored payload's timestamps — when its
    /// fetch finished (`fetched_at`, the TTL anchor) and
    /// when that fetch started (`started_at`, the write
    /// guard's ordering key) — without materializing (or
    /// cloning) the payload itself: the guard below runs
    /// inside cache_lock on every cache write, including
    /// season-sized files. Files written before
    /// `started_at` existed fall back to `fetched_at`;
    /// they predate any fetch that could overlap them.
    fn read_cache_stamps(&self, file: &Path) -> Option<(f64, f64)> {
        #[derive(serde::Deserialize)]
        struct CacheStamp {
            fetched_at: f64,
            started_at: Option<f64>,
        }
        let text = etlp_core::read_regular_file_to_string(file).ok()?;
        let stamp = serde_json::from_str::<CacheStamp>(&text).ok()?;
        Some((
            stamp.fetched_at,
            stamp.started_at.unwrap_or(stamp.fetched_at),
        ))
    }
    /// Write a fetched payload to its cache file, unless an
    /// explicit invalidation landed while the fetch was in
    /// flight (generation moved on): pre-invalidation data
    /// must not reappear with a fresh timestamp after the
    /// invalidation deleted the file, or the refresh/mark/
    /// login that deleted it is silently undone for the
    /// cache TTL. The generation check and the write run
    /// together inside cache_lock; the generation bump
    /// itself happens under the fetch_attempts lock, and
    /// every invalidation bumps before deleting files (the
    /// delete takes cache_lock). That ordering closes both
    /// races: write-then-delete removes the file,
    /// bump-then-check skips the write.
    ///
    /// The cache also never regresses to an earlier fetch:
    /// when the stored payload's fetch started after this
    /// one (`fetch_started`), a concurrent fetch that
    /// began later has already landed newer data, so this
    /// write is skipped. The comparison is start against
    /// start, persisted as `started_at`: comparing against
    /// the stored write-completion time instead would
    /// make overlapping fetches first-finisher-wins,
    /// blocking exactly the later-started fetch whose
    /// snapshot is fresher. Overlapping fetches of one
    /// file are otherwise possible wherever a writer does
    /// not hold the fetch stripe (the play write-back, a
    /// forced episodes read). A stored timestamp in the
    /// future (clock skew) does not block the write; such
    /// a file is never served as fresh.
    fn write_cache(
        &self,
        file: &Path,
        data: &Value,
        generation: u64,
        fetch_started: f64,
    ) {
        let _guard = self
            .cache_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.attempt_generation() != generation {
            return;
        }
        if let Some((fetched, stored_started)) = self.read_cache_stamps(file) {
            let now = now_epoch();
            if fetch_started < stored_started
                && stored_started <= now
                && fetched <= now
            {
                return;
            }
        }
        let payload = json!({"fetched_at": now_epoch(),
                             "started_at": fetch_started,
                             "data": data});
        if let Err(e) = write_cache_payload(file, &payload) {
            tracing::warn!("local cache write failed {}: {e}", file.display());
        }
    }
    #[allow(clippy::too_many_arguments)]
    async fn cached_get(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        server: &str,
        entry: &Value,
        kind: &str,
        tier: &str,
        path: &str,
        params: &Params,
        force: bool,
    ) -> LResult<Value> {
        // Captured at entry, before any queueing on a fetch
        // lock: the session/entry this read resolved belongs
        // to this generation, and an invalidation landing
        // while it waits must discard its outcome (record
        // and cache write alike), not let it record into the
        // new generation with pre-invalidation credentials.
        let generation = self.attempt_generation();
        Ok(self
            .cached_get_sourced(
                http, cfg, server, entry, kind, tier, path, params, force,
                generation,
            )
            .await?
            .0)
    }
    /// cached_get plus the payload's source. Resume filtering
    /// needs the distinction: a fresh server response is
    /// authoritative, a cache file may predate a hide.
    ///
    /// Every kind except resume (which has its own slot and
    /// lock in resume()) coalesces: concurrent tabs merge
    /// into one request, and the outcome — fresh, stale
    /// fallback or failure — is shared for
    /// RESUME_COALESCE_SEC, which is what stops
    /// repeat/failed requests when the disk cache cannot
    /// (expired cache, server down, api_days=0). Explicit
    /// invalidations clear the recorded attempts (mark,
    /// favorite, login, edit, clear, play; hide drops the
    /// next-up record), so a coalesced payload never
    /// outlives the user's intent beyond what the disk
    /// cache already allowed.
    ///
    /// A forced read bypasses the merge on purpose: force
    /// means data from after the caller's trigger, and a
    /// waiter sharing a fetch that started before its
    /// trigger could be served pre-trigger data. Episodes
    /// and continue-watching next-up force, as explicit
    /// user actions whose result must be current.
    #[allow(clippy::too_many_arguments)]
    async fn cached_get_sourced(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        server: &str,
        entry: &Value,
        kind: &str,
        tier: &str,
        path: &str,
        params: &Params,
        force: bool,
        generation: u64,
    ) -> LResult<(Value, PayloadSource)> {
        let ttl = Self::tier_ttl(cfg, tier);
        let file = self.cache_file(server, entry, kind, path, params);
        let coalesce = kind != "resume";
        if ttl > 0.0 {
            self.prune_once(cfg);
            // Fast path: a fresh cache file answers without
            // any lock, coalesced kinds included.
            if !force && let Some((fetched, data)) = self.read_cache(&file) {
                let age = now_epoch() - fetched;
                if (0.0..ttl).contains(&age) {
                    return Ok((data, PayloadSource::Cache));
                }
            }
        }
        if coalesce && !force {
            // Serialize fetches for this file (striped, so
            // the three home rows still fetch in parallel),
            // then re-check: a fetch that just landed turns
            // this read into a cache hit or an attempt reuse
            // instead of a second identical request.
            let _guard = self.fetch_stripe(&file).lock().await;
            if ttl > 0.0
                && let Some((fetched, data)) = self.read_cache(&file)
            {
                let age = now_epoch() - fetched;
                if (0.0..ttl).contains(&age) {
                    return Ok((data, PayloadSource::Cache));
                }
            }
            if let Some(reused) = self.reuse_shared_attempt(&file) {
                return reused;
            }
            let started = now_epoch();
            let result = self
                .fetch_and_cache(
                    http, server, entry, path, params, &file, ttl, generation,
                    started,
                )
                .await;
            self.record_attempt(generation, &file, started, &result, true);
            return result;
        }
        let started = now_epoch();
        let result = self
            .fetch_and_cache(
                http, server, entry, path, params, &file, ttl, generation,
                started,
            )
            .await;
        if coalesce {
            // A forced fetch bypasses reuse but still records,
            // so following reads share its outcome.
            self.record_attempt(generation, &file, started, &result, true);
        }
        result
    }
    /// The striped fetch lock for a cache file.
    /// FNV-1a over the path bytes: the hash must be stable
    /// across calls (DefaultHasher is randomly keyed per
    /// instance, which would scatter one file over stripes
    /// and break the merge).
    #[allow(clippy::indexing_slicing)] // index is modulo the array length
    fn fetch_stripe(&self, file: &Path) -> &tokio::sync::Mutex<()> {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in file.as_os_str().as_encoded_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        &self.fetch_stripes[(hash % FETCH_STRIPES as u64) as usize]
    }
    /// One real server fetch with cache write and stale
    /// fallback. With caching disabled (ttl 0) there is no
    /// cache write and no stale fallback, exactly as before.
    #[allow(clippy::too_many_arguments)]
    async fn fetch_and_cache(
        &self,
        http: &HttpClient,
        server: &str,
        entry: &Value,
        path: &str,
        params: &Params,
        file: &Path,
        ttl: f64,
        generation: u64,
        fetch_started: f64,
    ) -> LResult<(Value, PayloadSource)> {
        if ttl == 0.0 {
            return Ok((
                self.get(http, server, entry, path, params, 15).await?,
                PayloadSource::Network,
            ));
        }
        let cached = self.read_cache(file);
        match self.get(http, server, entry, path, params, 15).await {
            Ok(data) if data.is_object() || data.is_array() => {
                self.write_cache(file, &data, generation, fetch_started);
                Ok((data, PayloadSource::Network))
            }
            Ok(_) => {
                if let Some((_, data)) = cached {
                    return Ok((data, PayloadSource::StaleFallback));
                }
                Err(LocalError::new("服务器返回的不是 JSON", 502))
            }
            Err(e) => {
                if e.status == 502
                    && let Some((_, data)) = cached
                {
                    return Ok((data, PayloadSource::StaleFallback));
                }
                Err(e)
            }
        }
    }
    fn prune_once(&self, cfg: &LocalCfg) {
        if self.pruned.swap(true, Ordering::AcqRel) {
            return;
        }
        let root = self.cache_root.clone();
        let image_days = cfg.image_days;
        let api_days = cfg.api_days;
        let max_bytes = cfg.cache_max_mb.max(0) as u64 * 1024 * 1024;
        tokio::task::spawn_blocking(move || {
            prune_cache(&root, image_days, api_days, max_bytes);
        });
    }
    fn delete_files(&self, dir: &Path, pred: impl Fn(&str) -> bool) -> i64 {
        let _guard = self
            .cache_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut removed = 0;
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                if pred(&e.file_name().to_string_lossy())
                    && std::fs::remove_file(e.path()).is_ok()
                {
                    removed += 1;
                }
            }
        }
        removed
    }
    fn clear_for_entry(&self, server: &str, entry: &Value, scope: &str) -> i64 {
        let prefix = format!("{}_", Self::prefix(server, entry));
        let mut removed =
            self.delete_files(&self.api_dir(), |n| n.starts_with(&prefix));
        if scope == "all" {
            removed += self
                .delete_files(&self.image_dir(), |n| n.starts_with(&prefix));
        }
        removed
    }
    /// Drop every recorded fetch attempt: an explicit
    /// invalidation (cache clear, login, mark, play) must not
    /// be answered by a coalesced payload or a negative-cached
    /// failure from before it. Bumping the generation under
    /// the same lock also stops a fetch that was in flight
    /// across the invalidation from recording its
    /// pre-invalidation outcome when it lands. Losing the
    /// merge for an unrelated server's attempt is the only
    /// cost.
    fn clear_fetch_attempts(&self) {
        let mut attempts = self
            .fetch_attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        attempts.generation = attempts.generation.wrapping_add(1);
        attempts.resume = None;
        attempts.shared.clear();
    }
    /// The invalidation generation a fetch starting now
    /// belongs to; pass it back when recording the outcome.
    fn attempt_generation(&self) -> u64 {
        self.fetch_attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generation
    }
    /// Record a completed fetch for coalescing, unless an
    /// invalidation landed while it was in flight (generation
    /// moved on), in which case its outcome predates the
    /// user's intent and is dropped. A Cache result attempted
    /// no network and records nothing. The payload is cloned
    /// into the record; each reuser clones it back out, so
    /// hidden-item scrubbing of one caller's copy cannot
    /// pollute the shared record. Like the disk cache, the
    /// record never regresses: an earlier-started fetch
    /// finishing after a later-started one for the same file
    /// does not overwrite its still-reusable record.
    fn record_attempt(
        &self,
        generation: u64,
        file: &Path,
        started: f64,
        result: &LResult<(Value, PayloadSource)>,
        shared: bool,
    ) {
        let outcome = match result {
            Ok((data, PayloadSource::Network)) => {
                ResumeOutcome::Fresh(data.clone())
            }
            Ok((data, PayloadSource::StaleFallback)) => {
                ResumeOutcome::Stale(data.clone())
            }
            Ok(_) => return,
            Err(e) => ResumeOutcome::Failed {
                status: e.status,
                message: e.message.clone(),
            },
        };
        let now = now_epoch();
        let mut attempts = self
            .fetch_attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if attempts.generation != generation {
            return;
        }
        let existing = if shared {
            attempts.shared.get(file)
        } else {
            attempts.resume.as_ref().filter(|a| a.file == file)
        };
        if existing.is_some_and(|a| {
            a.started > started
                && (0.0..RESUME_COALESCE_SEC).contains(&(now - a.finished))
        }) {
            return;
        }
        let attempt = ResumeAttempt {
            file: file.to_path_buf(),
            started,
            finished: now,
            outcome,
        };
        if shared {
            // Prune expired entries on every record so the
            // map only ever holds one window's worth; the cap
            // then bounds a burst of distinct files.
            attempts.shared.retain(|_, a| {
                (0.0..RESUME_COALESCE_SEC).contains(&(now - a.finished))
            });
            if attempts.shared.len() >= SHARED_ATTEMPT_CAP
                && !attempts.shared.contains_key(file)
                && let Some(oldest) = attempts
                    .shared
                    .iter()
                    .min_by(|a, b| {
                        a.1.finished
                            .partial_cmp(&b.1.finished)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .map(|(k, _)| k.clone())
            {
                attempts.shared.remove(&oldest);
            }
            attempts.shared.insert(file.to_path_buf(), attempt);
        } else {
            attempts.resume = Some(attempt);
        }
    }
    /// Shape a recorded attempt like a fetch result:
    /// (payload, source, original fetch start). Fresh
    /// payloads report Coalesced — authoritative, but no
    /// resume_version bump for the reuser.
    fn attempt_result(
        attempt: &ResumeAttempt,
    ) -> LResult<(Value, PayloadSource, f64)> {
        match &attempt.outcome {
            ResumeOutcome::Fresh(data) => {
                Ok((data.clone(), PayloadSource::Coalesced, attempt.started))
            }
            ResumeOutcome::Stale(data) => Ok((
                data.clone(),
                PayloadSource::StaleFallback,
                attempt.started,
            )),
            ResumeOutcome::Failed { status, message } => {
                Err(LocalError::new(message.clone(), *status))
            }
        }
    }
    /// The recorded resume attempt's outcome, if it may
    /// answer this read (see resume_attempt_reusable).
    fn reuse_resume_attempt(
        &self,
        file: &Path,
        mode: ResumeFetch,
        not_before: f64,
    ) -> Option<LResult<(Value, PayloadSource, f64)>> {
        let attempts = self
            .fetch_attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let attempt = attempts.resume.as_ref()?;
        if !resume_attempt_reusable(
            attempt,
            file,
            mode,
            not_before,
            now_epoch(),
        ) {
            return None;
        }
        Some(Self::attempt_result(attempt))
    }
    /// The recorded shared attempt for `file`, if it
    /// finished inside the coalesce window. No mode or
    /// not_before gate: these reads have no triggering event
    /// to stay ahead of, and explicit invalidations clear
    /// the records (see clear_fetch_attempts).
    fn reuse_shared_attempt(
        &self,
        file: &Path,
    ) -> Option<LResult<(Value, PayloadSource)>> {
        let attempts = self
            .fetch_attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let attempt = attempts.shared.get(file)?;
        if !(0.0..RESUME_COALESCE_SEC)
            .contains(&(now_epoch() - attempt.finished))
        {
            return None;
        }
        Some(
            Self::attempt_result(attempt)
                .map(|(data, source, _)| (data, source)),
        )
    }
    fn clear_cache(&self, scope: &str, server: Option<&str>) -> LResult<Value> {
        // 刷新数据 / logout: the next resume read must reach
        // the server, not a coalesced outcome from before the
        // clear (least of all a negative-cached failure).
        self.clear_fetch_attempts();
        let removed = if scope == "all" && server.is_none() {
            self.delete_files(&self.api_dir(), |_| true)
                + self.delete_files(&self.image_dir(), |_| true)
        } else if let Some(server) = server {
            let entry = self.store.entry(server).unwrap_or_else(|| json!({}));
            self.clear_for_entry(server, &entry, scope)
        } else {
            let (server, entry) = self.session()?;
            self.clear_for_entry(&server, &entry, scope)
        };
        Ok(json!({"ok": true, "removed": removed}))
    }
    fn cache_stats(&self) -> Value {
        let (server, entry) = self.store.active();
        let (Some(server), Some(entry)) = (server, entry) else {
            return json!({"files": 0, "bytes": 0});
        };
        let prefix = format!("{}_", Self::prefix(&server, &entry));
        let (mut files, mut bytes) = (0i64, 0u64);
        for dir in [self.api_dir(), self.image_dir()] {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for e in entries.flatten() {
                    if e.file_name().to_string_lossy().starts_with(&prefix) {
                        files += 1;
                        bytes += e.metadata().map_or(0, |m| m.len());
                    }
                }
            }
        }
        json!({"files": files, "bytes": bytes})
    }
    fn invalidate_after_play(&self) -> LResult<()> {
        let (server, entry) = self.session()?;
        self.invalidate_after_play_on(&server, &entry);
        Ok(())
    }

    fn invalidate_after_play_on(&self, server: &str, entry: &Value) {
        // The pre-play coalesced payload must not answer the
        // next home render either; the background refresh's
        // not_before gate alone would not stop a Home read.
        self.clear_fetch_attempts();
        let prefix = format!("{}_", Self::prefix(server, entry));
        self.delete_files(&self.api_dir(), |n| {
            n.starts_with(&format!("{prefix}resume_"))
                || n.starts_with(&format!("{prefix}nextup_"))
        });
    }
}

fn err_kind(e: &etlp_net::NetError) -> String {
    format!("{e}").chars().take(80).collect()
}

fn prune_cache(root: &Path, image_days: i64, api_days: i64, max_bytes: u64) {
    let mut all: Vec<(SystemTime, PathBuf, u64)> = Vec::new();
    for (dir, days) in [
        (root.join("images"), image_days),
        (root.join("api"), api_days),
    ] {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                let Ok(meta) = e.metadata() else { continue };
                let Ok(mtime) = meta.modified() else { continue };
                if days > 0
                    && mtime.elapsed().is_ok_and(|age| {
                        age.as_secs_f64() > days as f64 * 86400.0
                    })
                {
                    let _ = std::fs::remove_file(e.path());
                    continue;
                }
                all.push((mtime, e.path(), meta.len()));
            }
        }
    }
    if max_bytes > 0 {
        let mut total: u64 = all.iter().map(|(_, _, s)| s).sum();
        all.sort_by_key(|(t, _, _)| *t);
        for (_, path, size) in all {
            if total <= max_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(size);
            }
        }
    }
}

fn p(pairs: &[(&str, &str)]) -> Params {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}
fn sorts(sort: &str) -> (&'static str, &'static str) {
    match sort {
        "name" => ("SortName", "Ascending"),
        "year" => ("PremiereDate,SortName", "Descending"),
        "rating" => ("CommunityRating,SortName", "Descending"),
        "played" => ("DatePlayed", "Descending"),
        _ => ("DateCreated", "Descending"),
    }
}
fn favorites_params() -> Params {
    p(&[
        ("Recursive", "true"),
        ("StartIndex", "0"),
        ("Limit", "200"),
        ("Fields", ITEM_FIELDS),
        ("SortBy", "SortName"),
        ("SortOrder", "Ascending"),
        ("EnableImageTypes", "Primary,Backdrop,Thumb"),
        ("IncludeItemTypes", "Movie,Series,Video"),
        ("Filters", "IsFavorite"),
        ("CollapseBoxSetItems", "false"),
    ])
}

impl LocalClient {
    async fn views(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        server: Option<&str>,
    ) -> LResult<Value> {
        // List reads bind the tab's named server like detail
        // reads do: another tab switching the active server
        // must not swap this tab's libraries/posters under
        // its stale partition label, and the response server
        // stamps every poster with its true origin.
        let (server, entry) = self.resolve_named_server(server)?;
        let uid = str_field(&entry, "user_id").to_owned();
        let data = self
            .cached_get(
                http,
                cfg,
                &server,
                &entry,
                "views",
                "meta",
                &format!("Users/{uid}/Views"),
                &vec![],
                false,
            )
            .await?;
        Ok(json!({"items": items_of(&data), "server": server}))
    }
    async fn resume(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        limit: Option<&str>,
        mode: ResumeFetch,
        not_before: f64,
        server: Option<&str>,
    ) -> LResult<(Value, PayloadSource)> {
        // The source lets callers bump resume_version only for
        // a real refresh, and lets the page skip its
        // stale-while-revalidate second phase when the first
        // phase already attempted the network (fresh data or
        // stale fallback after a failure). A named server
        // binds the read to the requesting tab's server;
        // background refreshes pass None (active semantics).
        let (server, entry) = self.resolve_named_server(server)?;
        // Captured with the session, before any queueing on
        // the fetch lock: an invalidation landing while this
        // read waits (or fetches) discards its outcome —
        // attempt record and cache write alike — instead of
        // letting pre-invalidation credentials record into
        // the new generation.
        let generation = self.attempt_generation();
        let uid = str_field(&entry, "user_id").to_owned();
        let limit = clamp_str(limit, 1, 100, 24).to_string();
        let params = p(&[
            ("Limit", &limit),
            ("Fields", ITEM_FIELDS),
            ("MediaTypes", "Video"),
            ("EnableImageTypes", "Primary,Backdrop,Thumb"),
        ]);
        let path = format!("Users/{uid}/Items/Resume");
        let prefix = Self::prefix(&server, &entry);
        let ttl = Self::tier_ttl(cfg, "resume");
        let file = self.cache_file(&server, &entry, "resume", &path, &params);
        // May the cache answer without a server request? Checked
        // once lock-free (the common case: poll redraws and
        // coalesced home returns never wait), then again under
        // the fetch lock, where a concurrent fetch that just
        // landed turns this read into a cache hit instead of a
        // second identical request. Only a successful fetch's
        // start counts as last_fetch: a stale/failed attempt
        // must not make pre-event cache data look post-event
        // to a Background read.
        let serve_cache = |this: &Self| -> Option<Value> {
            let (fetched, data) = this.read_cache(&file)?;
            let last_fetch = {
                let attempts = this
                    .fetch_attempts
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match &attempts.resume {
                    Some(attempt)
                        if attempt.file == file
                            && matches!(
                                attempt.outcome,
                                ResumeOutcome::Fresh(_)
                            ) =>
                    {
                        Some(attempt.started)
                    }
                    _ => None,
                }
            };
            resume_serve_cache(
                mode,
                Some(now_epoch() - fetched),
                ttl,
                last_fetch,
                not_before,
            )
            .then_some(data)
        };
        // fetch_start is when the network request actually
        // started (after any lock wait), and the same value
        // feeds the attempt record and the hidden filter
        // below: a hide that landed while waiting for the lock
        // is "before the fetch", so a fresh response still
        // listing the item means it was resumed elsewhere.
        // Cache hits never reach the filter's restore branch,
        // so their timestamp is inert. A coalesced payload
        // keeps the original attempt's fetch_start, so the
        // filter judges hides against when the data was
        // actually fetched, not when it was shared.
        let (mut data, source, fetch_start) =
            if let Some(data) = serve_cache(self) {
                (data, PayloadSource::Cache, now_epoch())
            } else {
                let _guard = self.resume_fetch_lock.lock().await;
                if let Some(data) = serve_cache(self) {
                    (data, PayloadSource::Cache, now_epoch())
                } else if let Some(reused) =
                    self.reuse_resume_attempt(&file, mode, not_before)
                {
                    // Checked only under the fetch lock: a
                    // waiter must share the in-flight fetch's
                    // outcome, not an older attempt's, and a
                    // window-fresh request takes the uncontended
                    // lock just to read the record. This is
                    // what merges stale fallbacks, errors and
                    // api_days=0 successes, none of which the
                    // disk cache can coalesce.
                    reused?
                } else {
                    let fetch_start = now_epoch();
                    let result = self
                        .cached_get_sourced(
                            http,
                            cfg,
                            &server,
                            &entry,
                            "resume",
                            "resume",
                            &path,
                            &params,
                            mode != ResumeFetch::Cached,
                            generation,
                        )
                        .await;
                    // Record before releasing the lock (and
                    // before propagating an error), so every
                    // waiter shares this outcome.
                    self.record_attempt(
                        generation,
                        &file,
                        fetch_start,
                        &result,
                        false,
                    );
                    let (data, source) = result?;
                    (data, source, fetch_start)
                }
            };
        // A hide that landed while this fetch was in flight (or
        // after the cache file was written) must not resurrect
        // from the stale payload; a fresh server response that
        // still lists an item hidden before the fetch started
        // means it was resumed elsewhere and clears the memory.
        let scrubbed = self.apply_hidden_resume(
            &prefix,
            &mut data,
            fetch_start,
            source.authoritative(),
        );
        for id in &scrubbed {
            self.scrub_resume_cache(&server, &entry, id);
        }
        let items: Vec<Value> = items_of(&data)
            .into_iter()
            .map(|mut it| {
                if let Some(obj) = it.as_object_mut() {
                    obj.insert("_server".into(), json!(server));
                }
                it
            })
            .collect();
        Ok((json!({"items": items, "server": server}), source))
    }
    async fn latest(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        parent: Option<&str>,
        limit: Option<&str>,
        server: Option<&str>,
    ) -> LResult<Value> {
        let (server, entry) = self.resolve_named_server(server)?;
        let uid = str_field(&entry, "user_id").to_owned();
        let limit = clamp_str(limit, 1, 100, 24).to_string();
        let mut params = p(&[
            ("Limit", &limit),
            ("Fields", ITEM_FIELDS),
            ("EnableImageTypes", "Primary,Backdrop,Thumb"),
        ]);
        if let Some(parent) = parent.filter(|s| !s.is_empty()) {
            params.push((
                "ParentId".into(),
                valid_id(Some(&Value::String(parent.into())))?,
            ));
        }
        let data = self
            .cached_get(
                http,
                cfg,
                &server,
                &entry,
                "latest",
                "list",
                &format!("Users/{uid}/Items/Latest"),
                &params,
                false,
            )
            .await?;
        if data.is_array() {
            return Ok(json!({"items": data, "server": server}));
        }
        Ok(json!({"items": items_of(&data), "server": server}))
    }
    async fn items(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        q: &HashMap<String, String>,
    ) -> LResult<Value> {
        let (server, entry) =
            self.resolve_named_server(q.get("server").map(String::as_str))?;
        let uid = str_field(&entry, "user_id").to_owned();
        let (sort_by, sort_order) =
            sorts(q.get("sort").map_or("added", String::as_str));
        let start = clamp_str(q.get("start").map(String::as_str), 0, 100000, 0)
            .to_string();
        let limit = clamp_str(q.get("limit").map(String::as_str), 1, 200, 36)
            .to_string();
        let mut params = p(&[
            ("Recursive", "true"),
            ("StartIndex", &start),
            ("Limit", &limit),
            ("Fields", ITEM_FIELDS),
            ("SortBy", sort_by),
            ("SortOrder", sort_order),
            ("EnableImageTypes", "Primary,Backdrop,Thumb"),
            ("IncludeItemTypes", "Movie,Series,Video"),
        ]);
        let search = q.get("search").filter(|s| !s.is_empty());
        if let Some(parent) = q.get("parent_id").filter(|s| !s.is_empty()) {
            params.push((
                "ParentId".into(),
                valid_id(Some(&Value::String(parent.clone())))?,
            ));
        }
        if let Some(term) = search {
            let term: String = term.chars().take(200).collect();
            params.push(("SearchTerm".into(), term));
        }
        let kind = if search.is_some() { "search" } else { "items" };
        let data = self
            .cached_get(
                http,
                cfg,
                &server,
                &entry,
                kind,
                "list",
                &format!("Users/{uid}/Items"),
                &params,
                false,
            )
            .await?;
        Ok(json!({"items": items_of(&data), "server": server,
                  "total": data.get("TotalRecordCount").cloned().unwrap_or(Value::Null)}))
    }
    async fn favorites_for(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        server: &str,
        entry: &Value,
    ) -> LResult<Value> {
        let uid = str_field(entry, "user_id").to_owned();
        let data = self
            .cached_get(
                http,
                cfg,
                server,
                entry,
                "favorites",
                "list",
                &format!("Users/{uid}/Items"),
                &favorites_params(),
                false,
            )
            .await?;
        Ok(json!({"items": items_of(&data), "server": server,
                  "total": data.get("TotalRecordCount").cloned().unwrap_or(Value::Null)}))
    }
    async fn favorites(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        server: Option<&str>,
    ) -> LResult<Value> {
        let (server, entry) = self.resolve_named_server(server)?;
        self.favorites_for(http, cfg, &server, &entry).await
    }
    async fn item(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        id: Option<&str>,
        server: Option<&str>,
    ) -> LResult<Value> {
        // Bind to the named server like the writes do: the
        // detail identity the page records (and later marks
        // against) must be the server that actually served
        // this item, even if another tab switched the active
        // server while the request was in flight. The
        // resolved server rides back in the response so the
        // page adopts the backend's word, not its guess.
        let (server, entry) = self.resolve_named_server(server)?;
        let uid = str_field(&entry, "user_id").to_owned();
        let id = valid_id(id.map(|s| Value::String(s.into())).as_ref())?;
        let params = p(&[("Fields", DETAIL_FIELDS)]);
        let mut data = self
            .cached_get(
                http,
                cfg,
                &server,
                &entry,
                "item",
                "meta",
                &format!("Users/{uid}/Items/{id}"),
                &params,
                false,
            )
            .await?;
        normalize_detail_subtitle_indexes(&mut data);
        let defaults = playback_defaults(cfg, &data);
        Ok(json!({"item": data, "server": server,
                  "preferred_source_id": defaults.0,
                  "source_defaults": defaults.1}))
    }
    async fn seasons(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        id: Option<&str>,
        force: bool,
        server: Option<&str>,
    ) -> LResult<Value> {
        let (server, entry) = self.resolve_named_server(server)?;
        let uid = str_field(&entry, "user_id").to_owned();
        let id = valid_id(id.map(|s| Value::String(s.into())).as_ref())?;
        let params = p(&[("UserId", &uid), ("Fields", ITEM_FIELDS)]);
        let data = self
            .cached_get(
                http,
                cfg,
                &server,
                &entry,
                "seasons",
                "episodes",
                &format!("Shows/{id}/Seasons"),
                &params,
                force,
            )
            .await?;
        Ok(json!({"items": items_of(&data), "server": server}))
    }
    async fn episodes(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        series: Option<&str>,
        season: Option<&str>,
        force: bool,
        server: Option<&str>,
    ) -> LResult<Value> {
        let (server, entry) = self.resolve_named_server(server)?;
        let mut data = self
            .episodes_for(EpisodesRequest {
                http,
                cfg,
                server: &server,
                entry: &entry,
                series,
                season,
                force,
            })
            .await?;
        if let Some(obj) = data.as_object_mut() {
            obj.insert("server".into(), json!(server));
        }
        Ok(data)
    }
    async fn episodes_for(
        &self,
        request: EpisodesRequest<'_>,
    ) -> LResult<Value> {
        let EpisodesRequest {
            http,
            cfg,
            server,
            entry,
            series,
            season,
            force,
        } = request;
        let uid = str_field(entry, "user_id").to_owned();
        let series =
            valid_id(series.map(|s| Value::String(s.into())).as_ref())?;
        let mut params = p(&[("UserId", &uid), ("Fields", EPISODE_FIELDS)]);
        if let Some(season) = season.filter(|s| !s.is_empty()) {
            params.push((
                "SeasonId".into(),
                valid_id(Some(&Value::String(season.into())))?,
            ));
        }
        let kind = episodes_cache_kind(&series);
        let data = self
            .cached_get(
                http,
                cfg,
                server,
                entry,
                &kind,
                "episodes",
                &format!("Shows/{series}/Episodes"),
                &params,
                force,
            )
            .await?;
        Ok(json!({"items": items_of(&data)}))
    }
    /// Mid-playback tail check: is there an episode past
    /// `beyond_index` (the playing playlist's tail) on the
    /// server this playback came from? Request discipline:
    /// a roster cache inside its 1-day TTL that already
    /// lists the new episode answers with zero requests;
    /// a cache younger than the 1-hour tail gate without
    /// one also costs nothing (the gate's accepted blind
    /// window); otherwise exactly one forced roster
    /// request, which also refreshes the detail cache.
    /// Playback that did not come from a stored selector
    /// server (userscript, Plex) matches no entry and
    /// costs nothing. The server+user attribution is the
    /// same strict one cache scrubbing uses
    /// (resolve_stored_server): a user id that matches no
    /// stored entry on that host resolves to nothing —
    /// never another account's token or cache — and a
    /// path prefix (/jellyfin) distinguishes servers
    /// sharing a host.
    ///
    /// Accepted residual (P2-2, recorded 2026-12-28):
    /// only the current season's roster is checked, so a
    /// next-season premiere past this tail is not
    /// notified. Covering it would cost a seasons-list
    /// request (plus the new season's roster) on every
    /// tail check; cross-season premieres are rare and
    /// the detail page's 1-day seasons TTL surfaces the
    /// new season on next open.
    #[allow(clippy::too_many_arguments)]
    pub async fn check_tail_new_episode(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        scheme: &str,
        netloc: &str,
        user_id: &str,
        series: &str,
        season: &str,
        season_number: Option<i64>,
        beyond_index: i64,
    ) -> Option<(String, String, String, i64)> {
        if series.is_empty() || season.is_empty() {
            return None;
        }
        let (server, entry) =
            self.resolve_stored_server(scheme, netloc, user_id)?;
        let uid = str_field(&entry, "user_id").to_owned();
        let params = p(&[
            ("UserId", &uid),
            ("Fields", EPISODE_FIELDS),
            ("SeasonId", season),
        ]);
        let file = self.cache_file(
            &server,
            &entry,
            &episodes_cache_kind(series),
            &format!("Shows/{series}/Episodes"),
            &params,
        );
        if let Some((fetched, data)) = self.read_cache(&file) {
            let age = now_epoch() - fetched;
            if age >= 0.0 && age < Self::tier_ttl(cfg, "episodes") {
                if let Some((episode_id, index)) = next_episode_beyond(
                    &items_of(&data),
                    beyond_index,
                    season_number,
                ) {
                    return Some((server, uid, episode_id, index));
                }
                if !tail_force_due(age) {
                    return None;
                }
            }
        }
        let v = self
            .episodes_for(EpisodesRequest {
                http,
                cfg,
                server: &server,
                entry: &entry,
                series: Some(series),
                season: Some(season),
                force: true,
            })
            .await
            .ok()?;
        let items = v.get("items").and_then(Value::as_array)?;
        let (episode_id, index) =
            next_episode_beyond(items, beyond_index, season_number)?;
        Some((server, uid, episode_id, index))
    }
    async fn next_up(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        series: Option<&str>,
        force: bool,
    ) -> LResult<Value> {
        let (server, entry) = self.session()?;
        let uid = str_field(&entry, "user_id").to_owned();
        let series =
            valid_id(series.map(|s| Value::String(s.into())).as_ref())?;
        let params = nextup_params(&uid, &series);
        let data = self
            .cached_get(
                http,
                cfg,
                &server,
                &entry,
                "nextup",
                "list",
                "Shows/NextUp",
                &params,
                force,
            )
            .await?;
        let items = items_of(&data);
        // Same emptiness test as the page (find(ep => ep.Id)):
        // a next-up entry without a usable Id plays nothing
        // there, so it takes the fallback too.
        if items.iter().any(has_usable_id) {
            return Ok(json!({"items": items}));
        }
        // Empty next-up is ambiguous: finished series, or a
        // never-started one the server does not surface here
        // (LegacyNextUp notwithstanding, observed on a real
        // Emby). Resolve from the episode list instead of
        // reporting no next episode: first unplayed episode
        // plays, all-played stays empty so the page opens the
        // detail view. One extra request, only on this empty
        // path, fetched fresh (cached episode lists carry
        // played flags up to the meta TTL old) with minimal
        // fields; not written to the episodes cache, whose
        // shape other readers expect.
        // EnableUserData explicit: the pick below is decided
        // by UserData.Played, and without user data every
        // episode reads unplayed, so a finished series would
        // restart from episode one. Do not rely on the
        // server default for a correctness-critical field.
        let ep_params = p(&[("UserId", &uid), ("EnableUserData", "true")]);
        let episodes = self
            .get(
                http,
                &server,
                &entry,
                &format!("Shows/{series}/Episodes"),
                &ep_params,
                15,
            )
            .await?;
        Ok(json!({"items": first_unplayed_episode(&episodes)
            .map(|ep| vec![ep])
            .unwrap_or_default()}))
    }
    /// Background resume refresh after an event at `not_before`
    /// (epoch): a concurrent fetch that started at or after the
    /// event already carries post-event data and is reused
    /// instead of sending a second identical request.
    async fn refresh_resume(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        not_before: f64,
    ) -> bool {
        if cfg.api_days == 0 {
            self.resume_version.fetch_add(1, Ordering::AcqRel);
            return true;
        }
        match self
            .resume(http, cfg, None, ResumeFetch::Background, not_before, None)
            .await
        {
            // Bump even when coalesced into another fetch: that
            // fetch may not have bumped (a plain cache-miss
            // read), and this refresh is the sync signal other
            // home tabs wait for. A duplicate bump only costs a
            // local redraw.
            Ok(_) => {
                self.resume_version.fetch_add(1, Ordering::AcqRel);
                true
            }
            Err(_) => false,
        }
    }
    fn schedule_resume_refresh(
        self: &Arc<Self>,
        state: SharedState,
        delay: u64,
    ) {
        let (active, _) = self.store.active();
        let Some(active) = active else { return };
        // Scheduled after the playback progress writeback finished;
        // the delay lets the server settle the new resume point
        // before fetching. Only a fetch starting at or after that
        // point may substitute for this refresh.
        let not_before = now_epoch() + delay as f64;
        let me = self.clone();
        let handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(delay)).await;
            let (current, _) = me.store.active();
            if current.as_deref() == Some(active.as_str()) {
                let cfg = LocalCfg::from_state(&state);
                me.refresh_resume(&state.http_client(), &cfg, not_before)
                    .await;
            }
        });
        let mut timer = self
            .timer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(old) = timer.replace(handle) {
            old.abort();
        }
    }

    async fn server_info(
        &self,
        http: &HttpClient,
        server: &str,
    ) -> LResult<Value> {
        let data = self
            .request(
                http,
                server,
                "System/Info/Public",
                None,
                None,
                &vec![],
                None,
                10,
                "GET",
                2,
            )
            .await?;
        if !data.is_object() || str_field(&data, "Id").is_empty() {
            return Err(LocalError::new("这不像一个 Emby 服务器", 502));
        }
        Ok(data)
    }
    async fn login(&self, http: &HttpClient, body: &Value) -> LResult<Value> {
        let name =
            SessionStore::check_name(body.get("name").unwrap_or(&Value::Null))?;
        let server_text =
            body.get("server").and_then(Value::as_str).unwrap_or("");
        let server = normalize_server_url(server_text)
            .map_err(|e| LocalError::bad(format!("服务器地址不对：{e}")))?;
        let username = body
            .get("username")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if username.is_empty() {
            return Err(LocalError::bad("请填写用户名"));
        }
        let password = body
            .get("password")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let info = self.server_info(http, &server).await?;
        let mut entry = self
            .authenticate(http, &server, &username, &password)
            .await?;
        let old = self.store.entry(&server);
        if let Some(obj) = entry.as_object_mut() {
            obj.insert(
                "server_name".into(),
                json!(str_field(&info, "ServerName")),
            );
            obj.insert(
                "server_version".into(),
                json!(str_field(&info, "Version")),
            );
            obj.insert("server_id".into(), json!(str_field(&info, "Id")));
            let custom = if !name.is_empty() {
                name.clone()
            } else {
                old.as_ref()
                    .map_or("", |o| str_field(o, "custom_name"))
                    .to_owned()
            };
            if !custom.is_empty() {
                obj.insert("custom_name".into(), Value::String(custom));
            }
        }
        // A fresh login must not be answered by a coalesced
        // outcome from before it — same server/user would key
        // to the same cache file, failure included. Bump
        // before deleting files and storing the session, so
        // an in-flight pre-login fetch can neither record nor
        // write its outcome back over the cleared state.
        self.clear_fetch_attempts();
        if let Some(old) = &old
            && str_field(old, "user_id") != str_field(&entry, "user_id")
        {
            self.clear_for_entry(&server, old, "all");
        }
        self.store.put(&server, entry, true);
        Ok(self.store.public_state())
    }
    async fn edit_server(
        &self,
        http: &HttpClient,
        body: &Value,
    ) -> LResult<Value> {
        let server = body
            .get("server")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| self.store.active().0)
            .unwrap_or_default();
        let old = self
            .store
            .entry(&server)
            .ok_or_else(|| LocalError::new("该服务器尚未登录", 404))?;
        let name =
            SessionStore::check_name(body.get("name").unwrap_or(&Value::Null))?;
        let address = body.get("address").and_then(Value::as_str).unwrap_or("");
        let new_server = normalize_server_url(address)
            .map_err(|e| LocalError::bad(format!("服务器地址不对：{e}")))?;
        let username = body
            .get("username")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if username.is_empty() {
            return Err(LocalError::bad("请填写用户名"));
        }
        let password = match body.get("password") {
            None | Some(Value::Null) => str_field(&old, "password").to_owned(),
            Some(Value::String(s)) if s.trim().is_empty() => {
                str_field(&old, "password").to_owned()
            }
            Some(Value::String(s)) => s.clone(),
            Some(_) => return Err(LocalError::bad("密码不对")),
        };
        let name_only = new_server == server
            && username == str_field(&old, "username")
            && password == str_field(&old, "password");
        let mut entry = if name_only {
            old.clone()
        } else {
            let info = self.server_info(http, &new_server).await?;
            let mut e = self
                .authenticate(http, &new_server, &username, &password)
                .await?;
            if let Some(obj) = e.as_object_mut() {
                obj.insert(
                    "server_name".into(),
                    json!(str_field(&info, "ServerName")),
                );
                obj.insert(
                    "server_version".into(),
                    json!(str_field(&info, "Version")),
                );
                obj.insert("server_id".into(), json!(str_field(&info, "Id")));
            }
            e
        };
        if let Some(obj) = entry.as_object_mut() {
            if name.is_empty() {
                obj.remove("custom_name");
            } else {
                obj.insert("custom_name".into(), Value::String(name));
            }
        }
        let user_changed =
            str_field(&old, "user_id") != str_field(&entry, "user_id");
        if !name_only {
            // Address/credentials changed: a coalesced failure
            // from the old ones must not block the fixed
            // server (same address+user keys to the same
            // file). A pure rename changes nothing fetchable.
            // Bump before deleting files and replacing the
            // session, so an in-flight old-credentials fetch
            // can neither record nor write back.
            self.clear_fetch_attempts();
        }
        self.store.replace(&server, &new_server, entry)?;
        if new_server != server || user_changed {
            self.clear_for_entry(&server, &old, "all");
        }
        Ok(self.store.public_state())
    }

    async fn aggregate_search(
        self: &Arc<Self>,
        http: &HttpClient,
        cfg: &LocalCfg,
        term: Option<&str>,
    ) -> LResult<Value> {
        let term: String =
            term.unwrap_or("").trim().chars().take(200).collect();
        if term.is_empty() {
            return Err(LocalError::bad("请输入搜索词"));
        }
        let picked = self.store.with(|d| SessionStore::aggregate_locked(d));
        if picked.is_empty() {
            return Err(LocalError::bad(
                "还没有选择参与聚合搜索的服务器，在设置里勾选",
            ));
        }
        let groups = self
            .aggregate_groups(http, cfg, &picked, Some(term.clone()))
            .await;
        Ok(json!({"term": term, "groups": groups}))
    }
    async fn aggregate_favorites(
        self: &Arc<Self>,
        http: &HttpClient,
        cfg: &LocalCfg,
    ) -> Value {
        let servers: Vec<String> = self
            .store
            .with(|d| SessionStore::servers_map(d).keys().cloned().collect());
        let groups = self.aggregate_groups(http, cfg, &servers, None).await;
        json!({"groups": groups})
    }
    async fn aggregate_groups(
        self: &Arc<Self>,
        http: &HttpClient,
        cfg: &LocalCfg,
        servers: &[String],
        term: Option<String>,
    ) -> Vec<Value> {
        let mut groups = Vec::new();
        for chunk in servers.chunks(4) {
            let mut handles = Vec::new();
            for server in chunk {
                let me = self.clone();
                let http = http.clone();
                let cfg = cfg.clone();
                let server = server.clone();
                let term = term.clone();
                handles.push(tokio::spawn(async move {
                    me.aggregate_group(&http, &cfg, &server, term.as_deref())
                        .await
                }));
            }
            for handle in handles {
                if let Ok(group) = handle.await {
                    groups.push(group);
                }
            }
        }
        groups
    }
    async fn aggregate_group(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        server: &str,
        term: Option<&str>,
    ) -> Value {
        let entry = self.store.entry(server).unwrap_or_else(|| json!({}));
        let name = SessionStore::display_name(server, &entry);
        if str_field(&entry, "user_id").is_empty() {
            return json!({"server": server, "name": name, "items": [],
                          "error": "该服务器尚未登录"});
        }
        let result = if let Some(term) = term {
            let uid = str_field(&entry, "user_id").to_owned();
            let params = p(&[
                ("Recursive", "true"),
                ("StartIndex", "0"),
                ("Limit", "36"),
                ("Fields", ITEM_FIELDS),
                ("SortBy", "SortName"),
                ("SortOrder", "Ascending"),
                ("EnableImageTypes", "Primary,Backdrop,Thumb"),
                ("SearchTerm", term),
                ("IncludeItemTypes", "Movie,Series,Video"),
            ]);
            self.cached_get(
                http,
                cfg,
                server,
                &entry,
                "search",
                "list",
                &format!("Users/{uid}/Items"),
                &params,
                false,
            )
            .await
            .map(|data| {
                (items_of(&data), data.get("TotalRecordCount").cloned())
            })
        } else {
            self.favorites_for(http, cfg, server, &entry)
                .await
                .map(|v| (items_of(&v), v.get("total").cloned()))
        };
        match result {
            Ok((items, total)) => {
                let items: Vec<Value> = items
                    .into_iter()
                    .map(|mut it| {
                        if let Some(obj) = it.as_object_mut() {
                            obj.insert("_server".into(), json!(server));
                            obj.insert("_server_name".into(), json!(name));
                        }
                        it
                    })
                    .collect();
                let total = total
                    .filter(|t| !t.is_null())
                    .unwrap_or_else(|| json!(items.len()));
                json!({"server": server, "name": name, "items": items, "total": total})
            }
            Err(e) => json!({"server": server, "name": name, "items": [],
                              "error": e.message}),
        }
    }

    async fn mark_played(
        &self,
        http: &HttpClient,
        body: &Value,
    ) -> LResult<Value> {
        let played = body
            .get("played")
            .and_then(Value::as_bool)
            .ok_or_else(|| LocalError::bad("played 参数不对"))?;
        // Bind to the server the page named (the item's own):
        // resolving the active session here could mark a
        // same-id item on another server when a switch lands
        // between the click and this handler.
        let (server, entry) = self.resolve_write_target(body)?;
        let id = valid_id(body.get("item_id"))?;
        let entry = self
            .send(
                http,
                &server,
                &entry,
                |uid| format!("Users/{uid}/PlayedItems/{id}"),
                if played { "POST" } else { "DELETE" },
            )
            .await?;
        // Pre-mark coalesced payload must not answer a Home
        // read before the background refresh lands (its
        // not_before gate covers only Background reads).
        self.clear_fetch_attempts();
        let prefix = format!("{}_", Self::prefix(&server, &entry));
        self.delete_files(&self.api_dir(), |n| {
            ["resume_", "nextup_", "item_", "episodes_"]
                .iter()
                .any(|k| n.starts_with(&format!("{prefix}{k}")))
        });
        Ok(json!({"ok": true, "played": played}))
    }
    async fn mark_favorite(
        &self,
        http: &HttpClient,
        body: &Value,
    ) -> LResult<Value> {
        let favorite = body
            .get("favorite")
            .and_then(Value::as_bool)
            .ok_or_else(|| LocalError::bad("favorite 参数不对"))?;
        // Same binding as mark_played: the named server, not
        // whichever happens to be active when this runs.
        let (server, entry) = self.resolve_write_target(body)?;
        let id = valid_id(body.get("item_id"))?;
        let entry = self
            .send(
                http,
                &server,
                &entry,
                |uid| {
                    if favorite {
                        format!("Users/{uid}/FavoriteItems/{id}")
                    } else {
                        format!("Users/{uid}/FavoriteItems/{id}/Delete")
                    }
                },
                "POST",
            )
            .await?;
        let uid = str_field(&entry, "user_id").to_owned();
        // A coalesced payload from before the
        // toggle would replay the old favorite flag for up
        // to the coalesce window (api_days=0 has no disk
        // cache to mask it); explicit writes clear attempts.
        self.clear_fetch_attempts();
        let prefix = format!("{}_", Self::prefix(&server, &entry));
        self.delete_files(&self.api_dir(), |n| {
            n.starts_with(&format!("{prefix}favorites_"))
        });
        let params = p(&[("Fields", DETAIL_FIELDS)]);
        let file = self.cache_file(
            &server,
            &entry,
            "item",
            &format!("Users/{uid}/Items/{id}"),
            &params,
        );
        let _ = std::fs::remove_file(file);
        Ok(json!({"ok": true, "favorite": favorite}))
    }

    /// Resolve the (server, entry) a request should go to:
    /// the server the item belongs to when the page names
    /// one (resume items are tagged _server, detail reads
    /// and writes name theirs), else the active server. A
    /// named server must be a saved one — the entry (and its
    /// token) only ever comes from the session store, never
    /// from the request. Binding reads as well as writes
    /// keeps the detail identity the page records identical
    /// to the server that served it, so a later mark cannot
    /// land on a same-id item elsewhere when another tab
    /// switches the active server mid-flight.
    fn resolve_named_server(
        &self,
        server: Option<&str>,
    ) -> LResult<(String, Value)> {
        match server {
            Some(server) if !server.is_empty() => self
                .store
                .entry(server)
                .filter(Value::is_object)
                .map(|entry| (server.to_owned(), entry))
                // 404, not 401: the named server is gone, the
                // current session is fine — a 401 would make the
                // page drop into the login panel.
                .ok_or_else(|| LocalError::new("该服务器已移除", 404)),
            _ => self.session(),
        }
    }

    fn resolve_write_target(&self, body: &Value) -> LResult<(String, Value)> {
        self.resolve_named_server(body.get("server").and_then(Value::as_str))
    }

    /// Hide an item from continue-watching, exactly as Tsukimi
    /// does (jellyfin_client.rs hide_from_resume):
    /// POST Users/{uid}/Items/{id}/HideFromResume?Hide=true
    /// with an empty JSON body. One server request total: the
    /// resume cache is scrubbed locally instead of invalidated,
    /// so the home redraw stays cache-only. Hide=true is
    /// idempotent, so send_write's relogin retry is safe.
    async fn hide_from_resume(
        &self,
        http: &HttpClient,
        body: &Value,
    ) -> LResult<Value> {
        let (server, entry) = self.resolve_write_target(body)?;
        let id = valid_id(body.get("item_id"))?;
        let series = match body.get("series_id") {
            Some(v)
                if !matches!(v, Value::Null)
                    && v.as_str().is_none_or(|t| !t.is_empty()) =>
            {
                Some(valid_id(Some(v))?)
            }
            _ => None,
        };
        let entry = self
            .send_write(
                http,
                &server,
                &entry,
                |uid| hide_from_resume_request(uid, &id),
                &json!({}),
            )
            .await?;
        self.finish_hide(&server, &entry, &id, series.as_deref());
        Ok(json!({"ok": true}))
    }

    /// Local bookkeeping after a successful HideFromResume.
    /// Split out so tests can pin the version bump without a
    /// live server. Only reached on success: failures return
    /// earlier and leave the version untouched.
    fn finish_hide(
        &self,
        server: &str,
        entry: &Value,
        id: &str,
        series: Option<&str>,
    ) {
        // Remember the hide before scrubbing so a resume
        // refresh already in flight cannot resurrect the item
        // when its stale response lands (see resume()).
        self.note_hidden_resume(server, entry, id);
        self.scrub_resume_cache(server, entry, id);
        // Tsukimi invalidates its next-up cache for the series;
        // drop exactly that series' file (no request now, only
        // if next-up is asked for again). Movies have no
        // series and nothing to drop.
        if let Some(series) = series {
            self.drop_nextup_cache(server, entry, series);
        }
        // Signal other tabs to redraw from the scrubbed cache.
        // A bare bump, not refresh_resume(): no server request
        // of its own. The version is global, so every home tab
        // redraws once, including one viewing another server;
        // with fresh cache that is local reads only, but an
        // expired cache or api_days=0 makes the redraw refetch
        // (a few requests, possibly to that other server) —
        // the same pattern mark/playback bumps already cause.
        self.resume_version.fetch_add(1, Ordering::AcqRel);
    }

    fn note_hidden_resume(&self, server: &str, entry: &Value, id: &str) {
        let prefix = Self::prefix(server, entry);
        let now = now_epoch();
        let mut map = self
            .hidden_resume
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let list = map.entry(prefix).or_default();
        list.retain(|(old, at, pinned)| {
            old != id && (*pinned || now - at <= HIDDEN_RESUME_TTL_SEC)
        });
        list.push((id.to_owned(), now, false));
        enforce_hidden_cap(list);
    }

    /// Pin a hidden id past its TTL: the resume cache file
    /// could be neither scrubbed nor deleted (or not even
    /// scanned), so only this in-memory filter stands between
    /// the stale file and a resurrecting poster. The original
    /// hidden-at is kept, so a fresh server response listing
    /// the item still clears the entry as restored.
    fn pin_hidden_resume(&self, prefix: &str, id: &str) {
        let mut map = self
            .hidden_resume
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let list = map.entry(prefix.to_owned()).or_default();
        match list.iter_mut().find(|(old, _, _)| old == id) {
            Some(entry) => entry.2 = true,
            None => list.push((id.to_owned(), now_epoch(), true)),
        }
        enforce_hidden_cap(list);
    }

    /// Filter just-hidden ids out of a resume payload and
    /// maintain the hidden set. Returns ids scrubbed from the
    /// payload (caller scrubs the cache file to match).
    fn apply_hidden_resume(
        &self,
        prefix: &str,
        data: &mut Value,
        fetch_start: f64,
        from_network: bool,
    ) -> Vec<String> {
        let now = now_epoch();
        let mut map = self
            .hidden_resume
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(list) = map.get_mut(prefix) else {
            return Vec::new();
        };
        list.retain(|(_, at, pinned)| {
            *pinned || now - at <= HIDDEN_RESUME_TTL_SEC
        });
        let (scrubbed, restored) =
            filter_hidden_resume(data, list, fetch_start, from_network);
        if !restored.is_empty() {
            list.retain(|(id, _, _)| !restored.contains(id));
        }
        scrubbed
    }

    /// The exact cache file next_up() writes for a series:
    /// same kind, path and params, so the key recomputes
    /// identically (cache_file sorts params before hashing).
    fn nextup_cache_file(
        &self,
        server: &str,
        entry: &Value,
        series: &str,
    ) -> PathBuf {
        let uid = str_field(entry, "user_id");
        self.cache_file(
            server,
            entry,
            "nextup",
            "Shows/NextUp",
            &nextup_params(uid, series),
        )
    }
    fn drop_nextup_cache(&self, server: &str, entry: &Value, series: &str) {
        let file = self.nextup_cache_file(server, entry, series);
        // Partial invalidation: drop this file's recorded
        // attempt and bump the generation so a next-up fetch
        // already in flight can neither record nor write its
        // pre-hide payload back. Other records stay valid —
        // hide must not cost the resume merge — but fetches
        // in flight for other files also lose their record/
        // write-back and their waiters may refetch once;
        // hide is a rare, explicit action. Bump before
        // deleting the file, like every invalidation.
        {
            let mut attempts = self
                .fetch_attempts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            attempts.generation = attempts.generation.wrapping_add(1);
            attempts.shared.remove(&file);
        }
        let _guard = self
            .cache_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match std::fs::remove_file(&file) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(
                    "local nextup cache delete failed {}: {e}",
                    file.display()
                );
            }
        }
    }

    /// Remove one item from every cached resume list of this
    /// server in place, preserving fetched_at so the TTL and
    /// the no-refetch redraw behavior are unchanged. Runs
    /// under cache_lock so parallel scrubs and refresh writes
    /// serialize instead of overwriting each other.
    fn scrub_resume_cache(&self, server: &str, entry: &Value, id: &str) {
        self.scrub_resume_cache_with(
            server,
            entry,
            id,
            write_cache_payload,
            |file| std::fs::remove_file(file),
        );
    }

    /// scrub_resume_cache with the payload writer and the
    /// fallback deleter injectable so tests can force the
    /// write/delete-failure paths (permission tricks do not
    /// fail reliably, e.g. under root or on Windows).
    fn scrub_resume_cache_with(
        &self,
        server: &str,
        entry: &Value,
        id: &str,
        write: impl Fn(&Path, &Value) -> std::io::Result<()>,
        remove: impl Fn(&Path) -> std::io::Result<()>,
    ) {
        let _guard = self
            .cache_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = Self::prefix(server, entry);
        let prefix = format!("{key}_resume_");
        let entries = match std::fs::read_dir(self.api_dir()) {
            Ok(entries) => entries,
            // No cache dir, no stale file to resurrect from.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                // Cannot tell whether a stale file exists; pin
                // the hide so the in-memory filter keeps
                // covering it past the TTL.
                tracing::warn!("local resume cache scrub scan failed: {e}");
                self.pin_hidden_resume(&key, id);
                return;
            }
        };
        let mut scan_failed = false;
        for e in entries {
            let e = match e {
                Ok(e) => e,
                Err(_) => {
                    scan_failed = true;
                    continue;
                }
            };
            if !e.file_name().to_string_lossy().starts_with(&prefix) {
                continue;
            }
            let file = e.path();
            let Some((fetched, mut data)) = self.read_cache(&file) else {
                continue;
            };
            if !scrub_resume_data(&mut data, id) {
                continue;
            }
            // Preserve both timestamps: fetched_at anchors
            // the TTL, started_at is the write guard's
            // ordering key for fetches overlapping the hide.
            let started = self
                .read_cache_stamps(&file)
                .map_or(fetched, |(_, started)| started);
            let payload = json!({"fetched_at": fetched,
                                 "started_at": started,
                                 "data": data});
            if let Err(err) = write(&file, &payload) {
                // The poster is already gone from the page; a
                // stale file would resurrect it on redraw once
                // the hidden memory expires. Delete the file
                // instead: the next redraw refetches clean data
                // (one request, failure path only). If even the
                // delete fails, pin the hide past its TTL.
                tracing::warn!(
                    "local resume cache scrub write failed {}: {err}",
                    file.display()
                );
                match remove(&file) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        tracing::warn!(
                            "local resume cache delete failed {}: {e}",
                            file.display()
                        );
                        self.pin_hidden_resume(&key, id);
                    }
                }
            }
        }
        if scan_failed {
            self.pin_hidden_resume(&key, id);
        }
    }
    /// Mirror confirmed played marks into cached detail
    /// payloads after playback write-back, so entering the
    /// detail page shows the played check on episodes just
    /// watched instead of the pre-play `Played=false` the
    /// meta cache (180-day TTL by default) was populated
    /// with at play launch. Zero server requests on the
    /// normal path: the episodes/item cache files are
    /// patched in place like `scrub_resume_cache` patches
    /// resume lists.
    ///
    /// Only `played_marked` entries (the server acknowledged
    /// `mark_as_played`) are patched. An entry that reached
    /// the completion threshold without a confirmed mark
    /// leaves the server state unknown — it may have
    /// auto-marked on the `Stopped` position under its own
    /// threshold, or not — so the cache files actually
    /// holding that episode are invalidated instead and the
    /// next detail open refetches the truth (one deferred
    /// episodes request, plus the item detail if it was
    /// cached; failure path only). Invalidation is targeted
    /// at those files, never the whole server cache, and
    /// confirmed marks in the same group still scrub
    /// normally. Entries below the threshold are left
    /// alone; partial positions are not mirrored. Playback
    /// that cannot be tied to a locally saved server+user
    /// (userscript route, Plex, another user) is skipped
    /// silently.
    ///
    /// `played_version` bumps once per call that carried a
    /// mark/invalidate intent for a resolved server+user,
    /// whether or not any file changed, so a detail page
    /// left open during playback re-reads its list even
    /// when there was no cache file to patch (caching
    /// disabled, cache cleared mid-playback, manual-mark
    /// delete racing the scrub, cache already played but
    /// the DOM row rendered before the mark).
    pub fn apply_played_marks(&self, entries: &[SyncEntry<'_>]) {
        let mut groups: Vec<PlayedGroup> = Vec::new();
        for e in entries {
            if !e.data.server.is_emby_like()
                || (!e.played_marked && !e.completed)
            {
                continue;
            }
            let Some((server, entry)) = self.resolve_playback_server(e.data)
            else {
                continue;
            };
            // Group by server+user: cache prefixes are per
            // user, so one user's marks must never scrub
            // another user's files on the same server.
            let group = match groups.iter_mut().find(|g| {
                g.server == server
                    && str_field(&g.entry, "user_id")
                        == str_field(&entry, "user_id")
            }) {
                Some(g) => g,
                None => {
                    groups.push(PlayedGroup {
                        server,
                        entry,
                        ..PlayedGroup::default()
                    });
                    match groups.last_mut() {
                        Some(g) => g,
                        None => continue,
                    }
                }
            };
            let key = id_key(&Value::String(e.data.item_id.clone()));
            let series = id_key(&Value::String(e.data.series_id.clone()));
            let slot = (!series.is_empty()).then(|| {
                (key.clone(), series, e.data.season_number, e.data.index)
            });
            if e.played_marked {
                if !key.is_empty() {
                    group.marked.insert(key);
                    if !group.marked_raw.contains(&e.data.item_id) {
                        group.marked_raw.push(e.data.item_id.clone());
                    }
                    if let Some(slot) = slot {
                        group.marked_episodes.push(slot);
                    }
                }
            } else {
                group.unconfirmed_intent = true;
                if !key.is_empty() {
                    group.unconfirmed.insert(key);
                    if !group.unconfirmed_raw.contains(&e.data.item_id) {
                        group.unconfirmed_raw.push(e.data.item_id.clone());
                    }
                }
                if let Some(slot) = slot {
                    group.unconfirmed_episodes.push(slot);
                }
            }
        }
        let mut signal = false;
        for mut group in groups {
            // A confirmed mark for the same episode supersedes
            // an unconfirmed completion (two sessions, one
            // mark landed): scrub it, do not invalidate.
            group.unconfirmed.retain(|key| !group.marked.contains(key));
            // Slot supersede must drop the unconfirmed
            // identity too, not just the slot: when one
            // session completed the canonical item without a
            // confirmed mark and another marked its alternate
            // version (or vice versa), the identities differ
            // but the episode is the same, so keeping the
            // unconfirmed key would delete the very files
            // the confirmed mark is about to scrub. Only an
            // exact series/season/index slot match counts;
            // same index in another season is a different
            // episode and supersedes nothing.
            let superseded: HashSet<String> = group
                .unconfirmed_episodes
                .iter()
                .filter(|slot| {
                    slot.2.is_some()
                        && slot.3.is_some()
                        && group.marked_episodes.iter().any(|m| {
                            m.1 == slot.1 && m.2 == slot.2 && m.3 == slot.3
                        })
                })
                .map(|slot| slot.0.clone())
                .collect();
            if !superseded.is_empty() {
                group.unconfirmed.retain(|key| !superseded.contains(key));
                group.unconfirmed_raw.retain(|raw| {
                    !superseded.contains(&id_key(&Value::String(raw.clone())))
                });
            }
            group.unconfirmed_episodes.retain(|slot| {
                !group.marked.contains(&slot.0)
                    && !group.marked_episodes.iter().any(|m| {
                        m.1 == slot.1
                            && m.2 == slot.2
                            && m.3 == slot.3
                            && slot.2.is_some()
                            && slot.3.is_some()
                    })
            });
            // Intent survives only while a locatable
            // unconfirmed target (id or slot) remains.
            // Untargetable completions — no item id and no
            // series slot — deliberately neither bump nor
            // scan: with nothing to scrub or invalidate, a
            // bump would only re-read the same stale cache,
            // and scanning for them is waste. They recover
            // on detail re-entry like any stale row.
            if group.unconfirmed.is_empty()
                && group.unconfirmed_episodes.is_empty()
            {
                group.unconfirmed_intent = false;
            }
            if !group.has_intent() {
                continue;
            }
            signal = true;
            self.process_played_group_with(
                &group,
                write_cache_payload,
                |file| std::fs::remove_file(file),
            );
        }
        if signal {
            self.played_version.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Tie a playback entry back to a locally saved
    /// server+user so its caches — and only its caches —
    /// are patched. The playback address is reconstructed
    /// from scheme+netloc, where netloc is not just the
    /// authority: parse splits _serverAddress at the first
    /// "://", so a path prefix (/jellyfin) rides along in
    /// it. The local page passes the full saved server key
    /// as _serverAddress, so the prefix round-trips and
    /// path-prefix servers match and scrub like root-path
    /// ones; a userscript address is normalized the same
    /// way login input is. The user must match too:
    /// cache prefixes are per server+user, and another
    /// user's mark must not tick this user's list. An
    /// entry without a user id cannot be attributed and
    /// is skipped.
    fn resolve_playback_server(
        &self,
        data: &PlaybackData,
    ) -> Option<(String, Value)> {
        self.resolve_stored_server(&data.scheme, &data.netloc, &data.user_id)
    }

    /// The strict stored-server attribution shared by
    /// cache scrubbing and the tail new-episode check:
    /// scheme+netloc (path prefix included, default port
    /// optional) and user id must both match a stored
    /// entry; anything else resolves to nothing rather
    /// than guessing another server or account.
    fn resolve_stored_server(
        &self,
        scheme: &str,
        netloc: &str,
        user_id: &str,
    ) -> Option<(String, Value)> {
        if user_id.is_empty() || netloc.is_empty() {
            return None;
        }
        let candidate = format!("{scheme}://{netloc}");
        let normalized = normalize_server_url(&candidate).ok()?;
        let candidate_key = strip_default_port(&normalized);
        let uid = id_key(&Value::String(user_id.to_owned()));
        // Scan the saved servers rather than keying on the
        // candidate string alone: the same server saved
        // without its default port (https://host) and played
        // through an address carrying it (https://host:443,
        // common from the userscript route) is one server,
        // and the returned key must be the saved spelling —
        // cache prefixes derive from it. An exact-spelling
        // match wins over a default-port variant. A saved
        // path prefix (/jellyfin) matches the same way: it
        // rides along in netloc (see above) and
        // strip_default_port preserves the path, so
        // https://host:443/jellyfin resolves to a saved
        // https://host/jellyfin. What still cannot match is
        // a playback address lacking the prefix the saved
        // key has (root-path web client, API via rewrite)
        // or a path differing in case — those are
        // indistinguishable from a different server, and
        // guessing could scrub the wrong server's cache, so
        // they skip.
        let mut variant: Option<(String, Value)> = None;
        let servers = self.store.with(|d| SessionStore::servers_map(d));
        for (saved, entry) in servers {
            if !entry.is_object() {
                continue;
            }
            let entry_uid =
                id_key(&Value::String(str_field(&entry, "user_id").to_owned()));
            if entry_uid.is_empty() || entry_uid != uid {
                continue;
            }
            if saved == normalized || saved == candidate {
                return Some((saved, entry));
            }
            let saved_key = normalize_server_url(&saved)
                .map(|n| strip_default_port(&n))
                .unwrap_or_else(|_| strip_default_port(&saved));
            if saved_key == candidate_key && variant.is_none() {
                variant = Some((saved, entry));
            }
        }
        variant
    }

    /// Bump the invalidation generation and drop recorded
    /// fetch attempts for this server's episodes/item
    /// files, so neither an in-flight fetch nor a coalesced
    /// pre-mark payload can undo the scrub/invalidation
    /// that follows. See apply_played_marks.
    ///
    /// The generation bump is unconditional (not gated on
    /// a relevant file or recorded attempt existing):
    /// attempts are recorded only after a fetch completes,
    /// so there is no in-flight registry to consult, and a
    /// cache-miss detail fetch that started before the mark
    /// landed could otherwise write its pre-mark payload
    /// after the scrub — including when no cache file
    /// existed at scrub time, which is exactly the case a
    /// file-existence gate would skip. The collateral is
    /// bounded: unrelated in-flight fetches lose only their
    /// cache write-back (callers still get the payload),
    /// and recorded attempts for other kinds are kept.
    fn guard_played_cache_writes(&self, server: &str, entry: &Value) {
        let key = Self::prefix(server, entry);
        let episodes_prefix = format!("{key}_episodes_");
        let item_prefix = format!("{key}_item_");
        let mut attempts = self
            .fetch_attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        attempts.generation = attempts.generation.wrapping_add(1);
        attempts.shared.retain(|file, _| {
            let name = file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            !name.starts_with(&episodes_prefix)
                && !name.starts_with(&item_prefix)
        });
    }

    /// Patch confirmed marks and drop targeted stale files
    /// for one server+user group, preserving
    /// fetched_at/started_at so TTL and write-guard ordering
    /// are unchanged. Runs under cache_lock like
    /// scrub_resume_cache; the writer and deleter are
    /// injectable for failure-path tests. A file that
    /// cannot be rewritten is deleted instead (next detail
    /// open refetches, one deferred request); if the delete
    /// also fails the stale file stays and the tick waits
    /// for TTL/refresh, no worse than before this scrub
    /// existed.
    ///
    /// Scan cost: episodes files cannot be named exactly
    /// (the cache key embeds the season item id, which
    /// playback data does not carry), but the filename
    /// carries a hash of the series id (episodes_cache_kind)
    /// — the filename is the index — so the directory
    /// listing selects only the played series' season
    /// files by name, and only those are read and parsed;
    /// identity/slot matching on the parsed rows is the
    /// final gate. Other series' files are never opened.
    /// Entries lacking a series id —
    /// a movie-only group, or episode entries without
    /// one alongside located entries in the same group —
    /// are skipped for episodes scrub/invalidation, with
    /// no full-scan fallback: their episode-row state
    /// recovers only on cache expiry or manual refresh
    /// (a bump reread still hits the old row), while the
    /// item loop below still applies by exact id.
    /// Pre-upgrade episodes files (no series hash in the
    /// name) are never read or scrubbed: each season
    /// cache variant (season_id present/absent are
    /// separate keys) refetches once on first use after
    /// upgrade, detail open or play whichever comes
    /// first. Prune reclaims the old files only when
    /// TTL/size pruning is enabled (api_days > 0 or
    /// cache_max_mb > 0; it runs once per process on
    /// triggering paths); otherwise they stay on disk
    /// until a manual cache clear or a mark-played
    /// prefix deletion.
    /// Item
    /// details are read by exact cache filename (the detail
    /// fetch's path+Fields are fixed), for the marked/
    /// unconfirmed ids plus the canonical episode ids the
    /// episodes scan matched them to, so the accumulated
    /// item files of unrelated details are never parsed.
    /// Residual: with no episodes cache to learn the
    /// canonical id from, an alternate-version mark cannot
    /// name the canonical item file, so that header can stay
    /// stale until TTL/refresh; the episode row itself
    /// refetches fresh in that state.
    ///
    /// An episodes file holding a marked episode's exact
    /// slot (same series/season/index) under an identity
    /// none of the match keys recognize is deleted rather
    /// than left stale: the identity mismatch means the
    /// patch cannot reach that row, and only a refetch
    /// shows the server's played state for it. The same
    /// slot/identity test, applied to unconfirmed
    /// completions, is what targets invalidation at only
    /// the files holding those episodes.
    ///
    /// The same slot match also names the canonical item
    /// detail: when that payload does not carry the played
    /// identity (MediaSources not aggregated across
    /// versions), it cannot be scrubbed by identity, so it
    /// is deleted for a refetch rather than left with a
    /// stale header — never slot-scrubbed, since in the
    /// un-grouped shape the canonical item may genuinely
    /// be unplayed. An identity match against the marked
    /// set always wins and scrubs/keeps the file.
    fn process_played_group_with(
        &self,
        group: &PlayedGroup,
        write: impl Fn(&Path, &Value) -> std::io::Result<()>,
        remove: impl Fn(&Path) -> std::io::Result<()>,
    ) {
        // Bump the invalidation generation before touching
        // files, like drop_nextup_cache: a detail fetch
        // already in flight across the write-back must not
        // land its pre-mark payload over the scrubbed (or
        // deleted) cache afterwards. Fetches starting after
        // the bump read post-mark server state, so their
        // writes stay authoritative.
        self.guard_played_cache_writes(&group.server, &group.entry);
        let _guard = self
            .cache_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = Self::prefix(&group.server, &group.entry);
        // Filename prefixes of the played series' episodes
        // files. Slot series keys are already id_key-
        // normalized; episodes_cache_kind normalizes again
        // (idempotent) so this matches the write side's
        // raw-spelling hash. Empty when no entry carries a
        // series id: the episodes scan is skipped outright
        // rather than falling back to reading every series'
        // files for entries that cannot be located anyway.
        let series_prefixes: Vec<String> = group
            .marked_episodes
            .iter()
            .chain(group.unconfirmed_episodes.iter())
            .map(|slot| slot.1.as_str())
            .filter(|series| !series.is_empty())
            .collect::<HashSet<_>>()
            .into_iter()
            .map(|series| format!("{key}_{}_", episodes_cache_kind(series)))
            .collect();
        let mut canonical_raw: Vec<String> = Vec::new();
        // Canonical ids (normalized keys) whose episodes row
        // matched by exact slot, for the item-loop delete
        // below when identity matching cannot reach them.
        let mut slot_canonical_keys: HashSet<String> = HashSet::new();
        // Scan failures are counted and warned once below,
        // like the delete failures in this function: a file
        // that cannot be read or parsed keeps its stale
        // played state, and without a log line that is
        // undiagnosable. A missing cache dir is not a
        // failure — there is simply nothing cached yet.
        let api_dir = self.api_dir();
        let mut scan_failures = 0usize;
        let entries = if series_prefixes.is_empty() {
            None
        } else {
            match std::fs::read_dir(&api_dir) {
                Ok(entries) => Some(entries),
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                    tracing::warn!(
                        "local episodes cache scan failed {}: {err}",
                        api_dir.display()
                    );
                    None
                }
                Err(_) => None,
            }
        };
        if let Some(entries) = entries {
            for e in entries {
                let Ok(e) = e else {
                    scan_failures += 1;
                    continue;
                };
                let name = e.file_name().to_string_lossy().into_owned();
                if !series_prefixes
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                {
                    continue;
                }
                let file = e.path();
                let Ok(text) = etlp_core::read_regular_file_to_string(&file)
                else {
                    scan_failures += 1;
                    continue;
                };
                let Some((fetched, started, mut data)) =
                    parse_cache_text(&text)
                else {
                    scan_failures += 1;
                    continue;
                };
                // Canonical ids of rows this group touches, so
                // their item detail files can be named exactly
                // below even when playback used an alternate
                // version id.
                if let Some(items) = data.get("Items").and_then(Value::as_array)
                {
                    for item in items {
                        let slot_matched =
                            slot_row_matches(item, &group.marked_episodes)
                                || slot_row_matches(
                                    item,
                                    &group.unconfirmed_episodes,
                                );
                        let touches = !played_item_matches(item, &group.marked)
                            .is_empty()
                            || !played_item_matches(item, &group.unconfirmed)
                                .is_empty()
                            || slot_matched;
                        if touches && let Some(raw) = raw_id(item.get("Id")) {
                            if slot_matched {
                                slot_canonical_keys.insert(id_key(
                                    &Value::String(raw.clone()),
                                ));
                            }
                            if !canonical_raw.contains(&raw) {
                                canonical_raw.push(raw);
                            }
                        }
                    }
                }
                let unconfirmed_matched: HashSet<String> = data
                    .get("Items")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .flat_map(|item| {
                                played_item_matches(item, &group.unconfirmed)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let holds_unconfirmed = !unconfirmed_matched.is_empty()
                    || episodes_file_is_stale(
                        &data,
                        &group.unconfirmed_episodes,
                        &unconfirmed_matched,
                    );
                let (matched, changed) =
                    patch_played_payload(&mut data, true, &group.marked);
                let stale_slot = episodes_file_is_stale(
                    &data,
                    &group.marked_episodes,
                    &matched,
                );
                if holds_unconfirmed || stale_slot {
                    if let Err(err) = remove(&file) {
                        tracing::warn!(
                            "local episodes cache delete failed {}: {err}",
                            file.display()
                        );
                    }
                    continue;
                }
                if changed {
                    rewrite_cache_file(
                        &file, fetched, started, &data, &write, &remove,
                    );
                }
            }
        }
        if scan_failures > 0 {
            tracing::warn!(
                "local episodes cache scan skipped {scan_failures} \
                 unreadable file(s) in {}",
                api_dir.display()
            );
        }
        // Item details by exact filename only: the detail
        // fetch always uses Users/{uid}/Items/{id} with
        // DETAIL_FIELDS, so every candidate id names at most
        // one file.
        let uid = str_field(&group.entry, "user_id");
        let params = p(&[("Fields", DETAIL_FIELDS)]);
        let mut candidates: Vec<String> = Vec::new();
        for raw in group
            .marked_raw
            .iter()
            .chain(group.unconfirmed_raw.iter())
            .chain(canonical_raw.iter())
        {
            if !candidates.contains(raw) {
                candidates.push(raw.clone());
            }
        }
        for raw in candidates {
            let file = self.cache_file(
                &group.server,
                &group.entry,
                "item",
                &format!("Users/{uid}/Items/{raw}"),
                &params,
            );
            let Ok(text) = etlp_core::read_regular_file_to_string(&file) else {
                continue;
            };
            let Some((fetched, started, mut data)) = parse_cache_text(&text)
            else {
                continue;
            };
            // Delete when the payload itself holds an
            // unconfirmed identity (existing precedence), or
            // when the episodes scan slot-matched this
            // canonical item but its payload carries no
            // marked identity to scrub by — leaving it would
            // serve a stale header until TTL. A marked
            // identity match scrubs and keeps the file, so a
            // superseded unconfirmed alternate never deletes
            // the canonical file the confirmed mark scrubbed.
            // The slot delete also spares an already-terminal
            // header (Played, no resume position): the target
            // state is already cached, so deleting it would
            // only buy an unnecessary refetch. A server-side
            // unmark after that fetch is generic cache-TTL
            // staleness, not something this guard introduces.
            let unconfirmed_hit =
                !played_item_matches(&data, &group.unconfirmed).is_empty();
            let marked_hit =
                !played_item_matches(&data, &group.marked).is_empty();
            let slot_canonical = slot_canonical_keys
                .contains(&id_key(&Value::String(raw.clone())));
            let already_terminal = data.get("UserData").is_some_and(|ud| {
                ud.get("Played").and_then(Value::as_bool) == Some(true)
                    && ud
                        .get("PlaybackPositionTicks")
                        .is_none_or(|t| t.as_i64() == Some(0))
            });
            if unconfirmed_hit
                || (!marked_hit && slot_canonical && !already_terminal)
            {
                if let Err(err) = remove(&file) {
                    tracing::warn!(
                        "local item cache delete failed {}: {err}",
                        file.display()
                    );
                }
                continue;
            }
            if let Some((_, true)) = patch_played_item(&mut data, &group.marked)
            {
                rewrite_cache_file(
                    &file, fetched, started, &data, &write, &remove,
                );
            }
        }
    }
}

/// One marked or unconfirmed episode's identity for
/// stale-slot detection: (item id key, series id key,
/// season number, episode index), ids normalized by id_key.
type MarkedEpisode = (String, String, Option<i64>, Option<i64>);

/// One server+user's played-mark work: confirmed marks to
/// scrub into the caches, unconfirmed completions whose
/// files must be invalidated, and the raw id spellings the
/// exact item filenames are keyed by.
#[derive(Default)]
struct PlayedGroup {
    server: String,
    entry: Value,
    marked: HashSet<String>,
    marked_episodes: Vec<MarkedEpisode>,
    marked_raw: Vec<String>,
    unconfirmed: HashSet<String>,
    unconfirmed_episodes: Vec<MarkedEpisode>,
    unconfirmed_raw: Vec<String>,
    /// A completed-but-unconfirmed entry with a locatable
    /// target (item id or series slot) was seen: the intent
    /// signals open detail pages to re-read even when no
    /// cache file held the episode. Entries with neither
    /// id nor slot are untargetable and clear this again
    /// in apply_played_marks — they neither bump nor scan.
    unconfirmed_intent: bool,
}

impl PlayedGroup {
    fn has_intent(&self) -> bool {
        !self.marked.is_empty() || self.unconfirmed_intent
    }
}

/// Strip an explicit default port (https:443, http:80) from
/// a server URL so spelling variants compare equal. Other
/// ports, paths and IPv6 authorities are preserved.
fn strip_default_port(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let default = match scheme.to_lowercase().as_str() {
        "https" => Some(":443"),
        "http" => Some(":80"),
        _ => None,
    };
    match default.and_then(|suffix| authority.strip_suffix(suffix)) {
        // The suffix must be the whole port: a host ending in
        // digits before it (host443) has no colon to strip,
        // and [::1]:443 strips to [::1] as intended.
        Some(host) if !host.is_empty() => {
            format!("{}://{}{}", scheme.to_lowercase(), host, path)
        }
        _ => url.to_owned(),
    }
}

/// Parse one cache envelope from its file text:
/// (fetched_at, started_at, data), started_at falling back
/// to fetched_at for pre-stamp files like read_cache_stamps.
fn parse_cache_text(text: &str) -> Option<(f64, f64, Value)> {
    let envelope: Value = serde_json::from_str(text).ok()?;
    let fetched = envelope.get("fetched_at")?.as_f64()?;
    let started = envelope
        .get("started_at")
        .and_then(Value::as_f64)
        .unwrap_or(fetched);
    Some((fetched, started, envelope.get("data")?.clone()))
}

/// The raw id spelling of a payload Id (string as-is,
/// number decimal), for naming its exact item cache file.
fn raw_id(id: Option<&Value>) -> Option<String> {
    match id {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

/// Rewrite one scrubbed cache file preserving its stamps;
/// a failed write deletes the file instead so the next
/// detail open refetches server truth.
fn rewrite_cache_file(
    file: &Path,
    fetched: f64,
    started: f64,
    data: &Value,
    write: &impl Fn(&Path, &Value) -> std::io::Result<()>,
    remove: &impl Fn(&Path) -> std::io::Result<()>,
) {
    let payload = json!({"fetched_at": fetched,
                         "started_at": started,
                         "data": data});
    if let Err(err) = write(file, &payload) {
        tracing::warn!(
            "local played cache scrub write failed {}: {err}",
            file.display()
        );
        if let Err(err) = remove(file) {
            tracing::warn!(
                "local played cache delete failed {}: {err}",
                file.display()
            );
        }
    }
}

/// Whether one episodes row sits in any of these episodes'
/// exact slots (series/season/index all known and equal),
/// whatever identity the row carries.
fn slot_row_matches(item: &Value, episodes: &[MarkedEpisode]) -> bool {
    episodes.iter().any(|(_, series, season, index)| {
        let (Some(season), Some(index)) = (season, index) else {
            return false;
        };
        item.get("SeriesId").map(id_key).as_deref() == Some(series.as_str())
            && item.get("ParentIndexNumber").and_then(Value::as_i64)
                == Some(*season)
            && item.get("IndexNumber").and_then(Value::as_i64) == Some(*index)
    })
}

/// Every marked id key this cached item represents: its
/// own Id plus any media source's ItemId — multi-version
/// playback retargets the played item id to the chosen
/// version's ItemId, which the canonical episode row only
/// carries inside MediaSources/AlternateMediaSources.
/// All keys, not just the first: one settlement can mark
/// the same episode under both its canonical and alternate
/// identities, and stale-slot detection must see both as
/// recognized or it deletes the file it just patched.
fn played_item_matches(
    item: &Value,
    marked: &HashSet<String>,
) -> HashSet<String> {
    let mut candidates = vec![item.get("Id")];
    for field in ["MediaSources", "AlternateMediaSources"] {
        if let Some(sources) = item.get(field).and_then(Value::as_array) {
            candidates.extend(sources.iter().map(|src| src.get("ItemId")));
        }
    }
    candidates
        .into_iter()
        .flatten()
        .map(id_key)
        .filter(|key| marked.contains(key))
        .collect()
}

/// Set played state on one cached item when it represents
/// a marked id. Returns every matched key and whether the
/// payload actually changed (an already-played row with a
/// cleared position needs no rewrite).
fn patch_played_item(
    item: &mut Value,
    marked: &HashSet<String>,
) -> Option<(HashSet<String>, bool)> {
    let keys = played_item_matches(item, marked);
    if keys.is_empty() {
        return None;
    }
    let obj = item.as_object_mut()?;
    let ud = obj
        .entry("UserData".to_owned())
        .or_insert_with(|| json!({}));
    if !ud.is_object() {
        *ud = json!({});
    }
    let ud = ud.as_object_mut()?;
    let changed = ud.get("Played") != Some(&Value::Bool(true))
        || ud.get("PlaybackPositionTicks").and_then(Value::as_i64) != Some(0);
    if changed {
        ud.insert("Played".into(), Value::Bool(true));
        ud.insert("PlaybackPositionTicks".into(), json!(0));
    }
    Some((keys, changed))
}

/// Patch every marked row in one cached payload: an
/// episodes list (`{"Items": [...]}`) or a single item
/// detail (the raw item object). Returns the matched id
/// keys and whether anything changed.
fn patch_played_payload(
    data: &mut Value,
    is_episodes: bool,
    marked: &HashSet<String>,
) -> (HashSet<String>, bool) {
    let mut matched = HashSet::new();
    let mut changed = false;
    if is_episodes {
        if let Some(items) = data
            .as_object_mut()
            .and_then(|o| o.get_mut("Items"))
            .and_then(Value::as_array_mut)
        {
            for item in items {
                if let Some((keys, item_changed)) =
                    patch_played_item(item, marked)
                {
                    matched.extend(keys);
                    changed |= item_changed;
                }
            }
        }
    } else if let Some((keys, item_changed)) = patch_played_item(data, marked) {
        matched.extend(keys);
        changed = item_changed;
    }
    (matched, changed)
}

/// Whether this episodes payload holds a marked episode's
/// exact slot (series/season/index) under an identity the
/// match keys did not recognize — the row the patch
/// cannot reach, leaving a stale unplayed tick until TTL
/// unless the file is dropped for a refetch. Slots are
/// only judged when both numbers are known; a payload
/// without SeriesId/season/index fields cannot be proven
/// stale and is left alone.
fn episodes_file_is_stale(
    data: &Value,
    marked_episodes: &[MarkedEpisode],
    matched: &HashSet<String>,
) -> bool {
    let Some(items) = data.get("Items").and_then(Value::as_array) else {
        return false;
    };
    marked_episodes.iter().any(|(id, series, season, index)| {
        let (Some(season), Some(index)) = (season, index) else {
            return false;
        };
        !matched.contains(id)
            && items.iter().any(|item| {
                item.get("SeriesId").map(id_key).as_deref()
                    == Some(series.as_str())
                    && item.get("ParentIndexNumber").and_then(Value::as_i64)
                        == Some(*season)
                    && item.get("IndexNumber").and_then(Value::as_i64)
                        == Some(*index)
            })
    })
}

/// Tsukimi's hide_from_resume request shape, kept pure for tests.
fn hide_from_resume_request(uid: &str, id: &str) -> (String, Params) {
    (
        format!("Users/{uid}/Items/{id}/HideFromResume"),
        p(&[("Hide", "true")]),
    )
}

/// Drop `id` from a cached resume payload ({"Items": [...]} or a
/// bare array). Returns whether anything was removed.
fn scrub_resume_data(data: &mut Value, id: &str) -> bool {
    let items = match data {
        Value::Array(a) => Some(a),
        Value::Object(o) => o.get_mut("Items").and_then(Value::as_array_mut),
        _ => None,
    };
    let Some(items) = items else { return false };
    let before = items.len();
    items.retain(|it| str_field(it, "Id") != id);
    let removed = before - items.len();
    if removed == 0 {
        return false;
    }
    if let Value::Object(o) = data
        && let Some(total) = o.get("TotalRecordCount").and_then(Value::as_i64)
    {
        let total = total.saturating_sub(removed as i64).max(0);
        o.insert("TotalRecordCount".into(), json!(total));
    }
    true
}

/// Bound one prefix's hidden list, evicting the oldest
/// unpinned entries first: a pinned entry is the only guard
/// against an undeletable stale cache file, so it goes last.
/// One exception: when the only unpinned entry is the newest
/// (last) one — a hide just noted against a list full of
/// pinned entries — evict the oldest pinned instead, or the
/// new hide would lose its in-flight-refresh guard at once.
fn enforce_hidden_cap(list: &mut Vec<(String, f64, bool)>) {
    while list.len() > HIDDEN_RESUME_CAP {
        let last = list.len() - 1;
        let idx = list
            .iter()
            .enumerate()
            .position(|(i, (_, _, pinned))| !pinned && i != last)
            .or_else(|| list.iter().position(|(_, _, pinned)| *pinned))
            .unwrap_or(0);
        list.remove(idx);
    }
}

/// Decide which just-hidden ids to scrub from a resume payload
/// and which to forget. `hidden` is (id, hidden-at epoch,
/// pinned); pinning only affects TTL retention, not this
/// decision — a pinned entry whose item a fresh response
/// still lists is restored and forgotten like any other.
/// - Hidden after the fetch started: the payload may predate
///   the hide (in-flight refresh race) — scrub.
/// - Hidden before the fetch started and the payload is a
///   fresh server response still listing it: the user resumed
///   it elsewhere — forget the hide, keep the item.
/// - Hidden before, payload from disk cache: the cache may
///   predate the hide — scrub, keep remembering.
///   Returns (scrubbed ids, restored ids).
fn filter_hidden_resume(
    data: &mut Value,
    hidden: &[(String, f64, bool)],
    fetch_start: f64,
    from_network: bool,
) -> (Vec<String>, Vec<String>) {
    let mut scrubbed = Vec::new();
    let mut restored = Vec::new();
    for (id, at, _) in hidden {
        let present = items_of(data).iter().any(|it| str_field(it, "Id") == id);
        if !present {
            continue;
        }
        if from_network && *at <= fetch_start {
            restored.push(id.clone());
        } else if scrub_resume_data(data, id) {
            scrubbed.push(id.clone());
        }
    }
    (scrubbed, restored)
}

/// HTTP status -> local error. 401 means the token is dead
/// (callers relogin once, the page shows the login panel);
/// 403 means authenticated but not allowed — relogin cannot
/// fix it, so it must not be mapped to 401.
fn status_error(status: u16) -> Option<LocalError> {
    match status {
        200..=299 => None,
        401 => {
            Some(LocalError::new("登录已失效或账号无权访问，请重新登录", 401))
        }
        403 => Some(LocalError::new("账号无权执行此操作", 403)),
        _ => Some(LocalError::new(format!("服务器返回 HTTP {status}"), 502)),
    }
}

/// An item the page can actually play: the Id must pass
/// valid_id (the play API's own check, so an illegal string
/// cannot masquerade as a usable next-up) and be truthy on
/// the page, whose find(ep => ep.Id) treats numeric 0 as
/// absent even though valid_id accepts it as "0".
fn has_usable_id(item: &Value) -> bool {
    match item.get("Id") {
        Some(Value::Number(n)) => {
            n.as_f64().is_some_and(|v| v != 0.0)
                && valid_id(item.get("Id")).is_ok()
        }
        _ => valid_id(item.get("Id")).is_ok(),
    }
}

/// First unplayed episode of a series episode list, for
/// next_up()'s empty-result fallback. Regular seasons before
/// specials (season 0), then season/episode number (an E0 in
/// a regular season sorts first, matching series play from
/// the start); unknown season numbers sort last. Only
/// explicitly missing entries are skipped (LocationType
/// Virtual / IsMissing / IsVirtualItem): an empty Path alone
/// does not prove unplayable, since playback resolves media
/// sources through PlaybackInfo (remote .strm included), so
/// PlaybackInfo stays the final judge. None when everything
/// is played (finished series).
fn first_unplayed_episode(data: &Value) -> Option<Value> {
    let mut episodes: Vec<Value> = items_of(data)
        .into_iter()
        .filter(|ep| {
            has_usable_id(ep)
                && is_episode_row(ep)
                && !is_missing_episode(ep)
                && !is_true(ep.pointer("/UserData/Played"))
        })
        .collect();
    episodes.sort_by_key(|ep| {
        let season = ep.get("ParentIndexNumber").and_then(Value::as_i64);
        let index = ep.get("IndexNumber").and_then(Value::as_i64);
        (
            match season {
                Some(0) => 1,
                Some(_) => 0,
                None => 2,
            },
            season.unwrap_or(i64::MAX),
            index.unwrap_or(i64::MAX),
        )
    });
    episodes.into_iter().next()
}

/// next_up()'s cache-key params, shared with the hide path so
/// the file dropped on hide is exactly the file written here.
/// LegacyNextUp: Emby merged NextUp into continue watching,
/// and without it a series the user has never started returns
/// an empty list on some servers (right-click play then
/// wrongly reports no next episode); Emby's own clients send
/// it, and servers that don't know the param ignore it. It
/// is not sufficient everywhere, so next_up() also resolves
/// an empty result from the episode list.
fn nextup_params(uid: &str, series: &str) -> Params {
    p(&[
        ("UserId", uid),
        ("SeriesId", series),
        ("Fields", EPISODE_FIELDS),
        ("Limit", "1"),
        ("LegacyNextUp", "true"),
    ])
}

/// Atomic cache payload write (tmp + rename). Callers hold
/// cache_lock.
fn write_cache_payload(file: &Path, payload: &Value) -> std::io::Result<()> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp =
        file.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    let result =
        etlp_core::write_regular_file(&tmp, payload.to_string().as_bytes())
            .and_then(|()| std::fs::rename(&tmp, file));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn is_true(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) => s.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}
fn stream_index(s: &Value) -> i64 {
    s.get("Index").and_then(Value::as_i64).unwrap_or(-1)
}
/// Priority match sequence (1-based ascending, empty = no match)
/// via the shared `PriorityRules`, so detail-page defaults break
/// ties the same way as the `-1` / `-3` playback paths.
fn subtitle_orders(rules: &PriorityRules, s: &Value) -> Vec<usize> {
    let title =
        format!("{},{}", str_field(s, "Title"), str_field(s, "DisplayTitle"));
    rules.orders(&title)
}
/// The stream's `DeliveryUrl` when it is loadable verbatim,
/// mirroring `MediaStream::usable_delivery_url`: trimmed,
/// server-relative (single leading `/`, not
/// protocol-relative `//`), and not a `sup` bitmap track.
fn usable_delivery_url(s: &Value) -> Option<&str> {
    let url = str_field(s, "DeliveryUrl").trim();
    let is_sup = str_field(s, "Codec").trim().eq_ignore_ascii_case("sup");
    (url.starts_with('/') && !url.starts_with("//") && !is_sup).then_some(url)
}
/// Whether an external subtitle stream is addressable the same
/// way the backend pool defines it (`subtitle_checker`): a
/// non-negative `Index` (via the `/Subtitles/{index}/Stream`
/// URL) or a usable `DeliveryUrl` (see `usable_delivery_url`).
/// One with neither must not count as an external subtitle, or
/// the detail default would skip the embedded fallback that
/// direct play applies.
fn external_addressable(s: &Value) -> bool {
    s.get("Index")
        .and_then(Value::as_i64)
        .is_some_and(|i| i >= 0)
        || usable_delivery_url(s).is_some()
}
/// Synthetic display index for an addressable external subtitle
/// with no real `Index` (DeliveryUrl-only): `-1000 - pos`, where
/// `pos` is the stream's position in its source's `MediaStreams`.
/// Distinct from `-1` (auto) and `-2` (none) so the detail
/// select can show the priority winner's label instead of
/// "自动", and an explicit pick of such a track can be resolved
/// back to that exact stream at play time (see
/// `synthetic_subtitle_delivery_url`) instead of silently
/// degrading to auto priority selection.
fn synthetic_subtitle_index(pos: usize) -> i64 {
    SYNTHETIC_SUBTITLE_INDEX_BASE - pos as i64
}
fn is_synthetic_subtitle_index(index: i64) -> bool {
    index <= SYNTHETIC_SUBTITLE_INDEX_BASE
}
/// Normalize a client subtitle choice: real indexes, `-1` (auto),
/// `-2` (none) and synthetic indexes pass through; anything else
/// below `-2` (e.g. a stray `-3`) keeps the pre-synthetic clamp
/// semantics of "no subtitles" rather than becoming auto.
fn parse_subtitle_choice(raw: i64) -> i64 {
    if raw < -2 && !is_synthetic_subtitle_index(raw) {
        -2
    } else {
        raw
    }
}
/// Resolve a synthetic index against the source it was minted
/// from, returning the track's `DeliveryUrl` — its stable
/// identity across the detail and PlaybackInfo payloads, whose
/// stream order need not agree. `None` when the position no
/// longer holds an addressable DeliveryUrl-only subtitle.
fn synthetic_subtitle_delivery_url(
    source: &Value,
    synthetic: i64,
) -> Option<String> {
    let pos =
        usize::try_from(SYNTHETIC_SUBTITLE_INDEX_BASE - synthetic).ok()?;
    let stream = source
        .get("MediaStreams")
        .and_then(Value::as_array)?
        .get(pos)?;
    (str_field(stream, "Type") == "Subtitle"
        && is_true(stream.get("IsExternal"))
        && stream_index(stream) < 0
        && external_addressable(stream))
    .then(|| str_field(stream, "DeliveryUrl").trim().to_owned())
}
/// The `DeliveryUrl` identity the detail page sends with an
/// explicit synthetic pick: `None` when the field is absent
/// (an older page; resolve by position against the detail
/// cache instead), `Some(None)` when present but unusable —
/// including `null`, which the current page sends whenever
/// the pick carries no identity — so a synthetic pick whose
/// identity went missing degrades to auto instead of falling
/// back to a position that could name another track, and
/// `Some(Some(url))` when usable. The value only ever
/// travels page -> local backend; it is matched against
/// PlaybackInfo streams, never sent to the server.
fn subtitle_delivery_url_choice(body: &Value) -> Option<Option<String>> {
    let raw = body.get("subtitle_delivery_url")?;
    let url = raw.as_str().map(str::trim).filter(|u| {
        u.len() <= 2048
            && u.starts_with('/')
            && !u.starts_with("//")
            && !u.chars().any(|c| c.is_whitespace() || c.is_control())
    });
    Some(url.map(str::to_owned))
}
/// Whether resolving this subtitle pick can need the detail
/// cache captured before the play fetch overwrites it: only
/// a synthetic pick from a page that sent no DeliveryUrl
/// identity at all resolves by position against that cache.
/// Every other play — ordinary indexes, auto, none, and
/// synthetic picks carrying (or explicitly lacking) an
/// identity — skips the cache read entirely. (A synthetic
/// pick whose version pin later drops still reads it; the
/// read is wasted, never wrong.)
fn needs_detail_cache_for_synthetic(
    subtitle: i64,
    choice: &Option<Option<String>>,
) -> bool {
    is_synthetic_subtitle_index(subtitle) && choice.is_none()
}
/// Stamp the synthetic index onto the stream with the same
/// `DeliveryUrl` in the source playback will actually use —
/// the pinned source, or the version-preference winner when
/// unpinned — so the pipeline's explicit selection finds
/// exactly the picked track by index. A match only in some
/// other version does not count: stamping it would report
/// success while the selected source has no such track.
/// The matched stream must also be loadable by that URL
/// (`usable_delivery_url`): stamping a `sup` or otherwise
/// unusable stream would make the pipeline build an invalid
/// `/Subtitles/{synthetic}/0/Stream` request instead of
/// degrading to auto. A stream that gained a real `Index`
/// in PlaybackInfo still stamps — it is the same track, and
/// playback loads it by DeliveryUrl either way. Returns
/// whether a stream was stamped.
fn stamp_synthetic_subtitle(
    cfg: &LocalCfg,
    playback: &mut Value,
    synthetic: i64,
    delivery_url: &str,
    chosen_id: Option<&str>,
) -> bool {
    let Some(sources) = playback
        .get_mut("MediaSources")
        .and_then(Value::as_array_mut)
    else {
        return false;
    };
    let refs: Vec<&Value> = sources.iter().collect();
    let target = match chosen_id {
        Some(id) => {
            let key = id_key(&Value::String(id.to_owned()));
            unique_source_match(&refs, &key)
        }
        None => version_prefer_source(cfg, &refs),
    };
    let Some(target) = target else {
        return false;
    };
    let Some(pos) = refs.iter().position(|s| std::ptr::eq(*s, target)) else {
        return false;
    };
    let Some(streams) = sources
        .get_mut(pos)
        .and_then(|s| s.get_mut("MediaStreams"))
        .and_then(Value::as_array_mut)
    else {
        return false;
    };
    for stream in streams.iter_mut() {
        if str_field(stream, "Type") == "Subtitle"
            && is_true(stream.get("IsExternal"))
            && usable_delivery_url(stream) == Some(delivery_url)
            && let Some(obj) = stream.as_object_mut()
        {
            obj.insert("Index".to_owned(), json!(synthetic));
            return true;
        }
    }
    false
}

/// Give DeliveryUrl-only external subtitles a synthetic display
/// `Index` in the detail payload (see `synthetic_subtitle_index`).
/// Real indexes and unaddressable tracks are untouched.
fn normalize_detail_subtitle_indexes(item: &mut Value) {
    let Some(sources) =
        item.get_mut("MediaSources").and_then(Value::as_array_mut)
    else {
        return;
    };
    for source in sources.iter_mut() {
        let Some(streams) =
            source.get_mut("MediaStreams").and_then(Value::as_array_mut)
        else {
            continue;
        };
        for (pos, stream) in streams.iter_mut().enumerate() {
            if str_field(stream, "Type") == "Subtitle"
                && is_true(stream.get("IsExternal"))
                && stream_index(stream) < 0
                && external_addressable(stream)
                && let Some(obj) = stream.as_object_mut()
            {
                obj.insert(
                    "Index".to_owned(),
                    json!(synthetic_subtitle_index(pos)),
                );
            }
        }
    }
}
fn source_defaults(cfg: &LocalCfg, source: &Value) -> Value {
    let streams: Vec<&Value> = source
        .get("MediaStreams")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|s| s.is_object()).collect())
        .unwrap_or_default();
    let audio = streams
        .iter()
        .find(|s| {
            str_field(s, "Type") == "Audio" && is_true(s.get("IsDefault"))
        })
        .map_or(-1, |s| stream_index(s));
    let subs: Vec<&&Value> = streams
        .iter()
        .filter(|s| str_field(s, "Type") == "Subtitle")
        .collect();
    let rules = PriorityRules::new(&cfg.subtitle_priority);
    let pick = |pool: &[&&Value]| -> Option<i64> {
        pool.iter()
            .enumerate()
            .filter_map(|(pos, s)| {
                let orders = subtitle_orders(&rules, s);
                (!orders.is_empty()).then_some((orders, pos, stream_index(s)))
            })
            // Exact ties keep array position, matching the
            // backend `min_by` first-wins order; stream Index
            // order can differ (or be missing) and must not
            // make the detail default diverge from playback.
            .min_by(|(a, ap, _), (b, bp, _)| {
                cmp_priority_orders(a, b).then_with(|| ap.cmp(bp))
            })
            .map(|(_, _, idx)| idx)
    };
    let external: Vec<&&Value> = subs
        .iter()
        .filter(|s| is_true(s.get("IsExternal")) && external_addressable(s))
        .copied()
        .collect();
    let internal: Vec<&&Value> = subs
        .iter()
        .filter(|s| !is_true(s.get("IsExternal")))
        .copied()
        .collect();
    // Match the backend `-1` semantics: the embedded pool is
    // only consulted when there is no addressable external
    // subtitle at all, not merely when no external track
    // matches the priority rules. Otherwise the detail
    // default could preselect an embedded track that direct
    // play would never pick. The
    // forced/default preselect below remains a selector-only
    // hint on top of that.
    let subtitle = pick(&external)
        .or_else(|| external.is_empty().then(|| pick(&internal)).flatten())
        // Forced/default preselect only tracks playback can
        // actually load by explicit index: a real non-negative
        // Index (which alone makes an external track
        // addressable). An unreachable
        // forced track must not block the default preselect,
        // and a DeliveryUrl-only (synthetic-index) forced track
        // is not loaded by auto selection when priority missed
        // it, so labelling it preselected would mislead.
        .or_else(|| {
            subs.iter()
                .find(|s| is_true(s.get("IsForced")) && stream_index(s) >= 0)
                .map(|s| stream_index(s))
        })
        .or_else(|| {
            subs.iter()
                .find(|s| is_true(s.get("IsDefault")) && stream_index(s) >= 0)
                .map(|s| stream_index(s))
        })
        .unwrap_or(-1);
    json!({"audio": audio, "subtitle": subtitle})
}
fn version_prefer_source<'a>(
    cfg: &LocalCfg,
    sources: &[&'a Value],
) -> Option<&'a Value> {
    if sources.is_empty() {
        return None;
    }
    if sources.len() == 1 {
        return sources.first().copied();
    }
    // Shared version_prefer semantics (ordered case-insensitive
    // regexes, empty rules skipped), same as playlist assembly.
    let candidates: Vec<Vec<String>> = sources
        .iter()
        .map(|source| {
            let path = str_field(source, "Path");
            let name = if path.starts_with("http") {
                str_field(source, "Name")
            } else {
                path.rsplit(['/', '\\']).next().unwrap_or(path)
            };
            vec![
                name.to_lowercase(),
                str_field(source, "Name").to_lowercase(),
            ]
        })
        .collect();
    pick_by_prefer_rules(&candidates, &cfg.version_prefer)
        .and_then(|index| sources.get(index).copied())
        .or_else(|| sources.first().copied())
}

/// Whether the playing item belongs to a legacy duplicate group
/// in the already-fetched season roster: another playable row
/// shares its season/episode number under a different item id.
/// In that shape the item identity itself is a version choice, so
/// entry points that cannot mark a hand pick (home/continue/
/// search cards, poster-entered detail) still count as one.
/// The collapsed alternate shape has one row per episode and
/// never triggers this. No extra request: the roster is the one
/// the play payload already fetched for `episodesInfo`.
fn legacy_duplicate_group(
    episodes_info: &Value,
    main: &Value,
    item_id: &str,
) -> bool {
    let Some(index) = main.get("IndexNumber").and_then(Value::as_i64) else {
        return false;
    };
    let Some(eps) = episodes_info.as_array() else {
        return false;
    };
    let want = id_key(&Value::String(item_id.to_owned()));
    // Playable rows sharing the episode number, with their season.
    let rows: Vec<(bool, Option<i64>)> = eps
        .iter()
        .filter(|ep| is_episode_row(ep) && !is_missing_episode(ep))
        .filter(|ep| {
            ep.get("IndexNumber").and_then(Value::as_i64) == Some(index)
        })
        .filter_map(|ep| {
            let key = ep.get("Id").map(id_key).unwrap_or_default();
            (!key.is_empty()).then(|| {
                (
                    key == want,
                    ep.get("ParentIndexNumber").and_then(Value::as_i64),
                )
            })
        })
        .collect();
    // Effective season: the item's own, else its roster row's.
    // A missing ParentIndexNumber must not let another season's
    // same-numbered episode count as a duplicate version; but a
    // single-season roster that omits it everywhere (or agrees on
    // one season) is a legitimate duplicate group.
    let parent = main
        .get("ParentIndexNumber")
        .and_then(Value::as_i64)
        .or_else(|| {
            rows.iter()
                .find(|(is_self, _)| *is_self)
                .and_then(|(_, parent)| *parent)
        });
    let seasons: Vec<i64> =
        rows.iter().filter_map(|(_, parent)| *parent).collect();
    let in_season = |row_parent: Option<i64>| match (parent, row_parent) {
        (Some(want_parent), Some(got_parent)) => want_parent == got_parent,
        // Season known, row's unknown: count it only when no
        // other-season row makes its season ambiguous.
        (Some(want_parent), None) => {
            seasons.iter().all(|season| *season == want_parent)
        }
        // Season unknown everywhere it matters: count rows only
        // when they agree on at most one season.
        (None, _) => seasons
            .iter()
            .all(|season| Some(*season) == seasons.first().copied()),
    };
    let seen_self = rows
        .iter()
        .any(|(is_self, row_parent)| *is_self && in_season(*row_parent));
    let seen_other = rows
        .iter()
        .any(|(is_self, row_parent)| !*is_self && in_season(*row_parent));
    seen_self && seen_other
}
fn playback_defaults(cfg: &LocalCfg, item: &Value) -> (Value, Value) {
    let sources: Vec<&Value> = item
        .get("MediaSources")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|s| s.is_object()).collect())
        .unwrap_or_default();
    let preferred = version_prefer_source(cfg, &sources);
    let preferred_id = preferred
        .and_then(|s| s.get("Id"))
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or(Value::Null);
    let mut defaults = Map::new();
    for source in &sources {
        let key = match source.get("Id") {
            Some(Value::String(s)) => s.clone(),
            Some(v) => v.to_string(),
            None => "None".to_owned(),
        };
        defaults.insert(key, source_defaults(cfg, source));
    }
    (preferred_id, Value::Object(defaults))
}
fn resolve_playing_source<'a>(
    cfg: &LocalCfg,
    main: &'a Value,
    chosen_id: Option<&str>,
) -> Option<&'a Value> {
    let sources: Vec<&Value> = main
        .get("MediaSources")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|s| s.is_object()).collect())
        .unwrap_or_default();
    if let Some(chosen) = chosen_id {
        let key = id_key(&Value::String(chosen.to_owned()));
        if let Some(src) = unique_source_match(&sources, &key) {
            return Some(src);
        }
    }
    version_prefer_source(cfg, &sources)
}

impl LocalClient {
    async fn image(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        q: &HashMap<String, String>,
    ) -> LResult<(Vec<u8>, String)> {
        let (server, entry) = if let Some(server) = q.get("server") {
            let entry = self
                .store
                .entry(server)
                .ok_or_else(|| LocalError::new("该服务器尚未登录", 404))?;
            (server.clone(), entry)
        } else {
            self.session()?
        };
        let item =
            valid_id(q.get("item").map(|s| Value::String(s.clone())).as_ref())?;
        let image_type = q.get("type").map_or("Primary", String::as_str);
        if !IMAGE_TYPES.contains(&image_type) {
            return Err(LocalError::bad("图片类型不对"));
        }
        let tag = q.get("tag").filter(|s| !s.is_empty());
        if let Some(tag) = tag {
            let ok = tag.len() <= 128
                && tag
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric())
                && tag
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
            if !ok {
                return Err(LocalError::bad("图片 tag 不对"));
            }
        }
        self.prune_once(cfg);
        let key = sha_hex(&format!(
            "{item}|{image_type}|{}",
            tag.map_or("", String::as_str)
        ));
        let base = self.image_dir().join(format!(
            "{}_img_v1_{}",
            Self::prefix(&server, &entry),
            key
        ));
        if cfg.image_days > 0 {
            for (ctype, ext) in IMAGE_EXTS {
                let file = base.with_extension(ext.trim_start_matches('.'));
                if let Ok(meta) = std::fs::metadata(&file) {
                    let fresh = meta.modified().is_ok_and(|t| {
                        t.elapsed().is_ok_and(|age| {
                            age.as_secs_f64() <= cfg.image_days as f64 * 86400.0
                        })
                    });
                    if fresh
                        && let Ok(bytes) = etlp_core::read_regular_file(&file)
                        && !bytes.is_empty()
                        && bytes.len() <= MAX_IMAGE_BYTES
                    {
                        return Ok((bytes, ctype.to_owned()));
                    }
                }
            }
        }
        let mut params = p(&[("maxWidth", "300"), ("maxHeight", "300")]);
        if let Some(tag) = tag {
            params.push(("tag".into(), tag.clone()));
        }
        let path = format!("Items/{item}/Images/{image_type}");
        let mut entry = entry;
        if str_field(&entry, "token").is_empty() {
            entry = self.relogin(http, &server, &entry).await?;
        }
        let mut attempt = 0;
        loop {
            attempt += 1;
            let token = str_field(&entry, "token").to_owned();
            let uid = str_field(&entry, "user_id").to_owned();
            let url = format!("{server}/emby/{path}");
            let pref: Vec<(&str, &str)> = params
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let (status, ctype, bytes) = http
                .request_raw(RawRequest {
                    method: "GET",
                    url: &url,
                    params: &pref,
                    headers: &self.headers(Some(&token), Some(&uid)),
                    body: None,
                    timeout: Duration::from_secs(15),
                    retry: 2,
                })
                .await
                .map_err(|e| {
                    LocalError::new(
                        format!("图片拉取失败：{}", err_kind(&e)),
                        502,
                    )
                })?;
            if (status == 401 || status == 403) && attempt == 1 {
                entry = self.relogin(http, &server, &entry).await?;
                continue;
            }
            if status == 404 {
                return Err(LocalError::new("图片不存在", 404));
            }
            if !(200..300).contains(&status) {
                return Err(LocalError::new("图片不存在", 502));
            }
            let ctype = ctype
                .as_deref()
                .map(|c| {
                    c.split(';').next().unwrap_or("").trim().to_lowercase()
                })
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| "image/jpeg".to_owned());
            let Some((_, ext)) = IMAGE_EXTS.iter().find(|(t, _)| *t == ctype)
            else {
                return Err(LocalError::new("服务器返回的不是图片", 502));
            };
            if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
                return Err(LocalError::new("图片过大", 502));
            }
            if cfg.image_days > 0 {
                let _ = std::fs::create_dir_all(self.image_dir());
                let file = base.with_extension(ext.trim_start_matches('.'));
                let tmp = file.with_extension(format!(
                    "{}.tmp",
                    uuid::Uuid::new_v4().simple()
                ));
                if etlp_core::write_regular_file(&tmp, &bytes).is_ok() {
                    let _ = std::fs::rename(&tmp, &file);
                }
            }
            return Ok((bytes, ctype));
        }
    }

    async fn build_play_payload(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        body: &Value,
    ) -> LResult<Value> {
        let (server, entry) = self.session()?;
        self.build_play_payload_on(http, cfg, &server, &entry, body)
            .await
    }

    /// Play payload bound to a named stored server instead
    /// of the active one (new-episode toast click: the
    /// episode lives on the server playback came from,
    /// which another tab may since have switched away).
    async fn build_play_payload_on(
        &self,
        http: &HttpClient,
        cfg: &LocalCfg,
        server: &str,
        entry: &Value,
        body: &Value,
    ) -> LResult<Value> {
        let server = server.to_owned();
        let entry = entry.clone();
        let uid = str_field(&entry, "user_id").to_owned();
        let item_id = valid_id(body.get("item_id"))?;
        let mut media_source_id = parse_media_source_id(body)?;
        // The detail page marks a version it preselected
        // from cache and the user never touched; only that
        // pin may be upgraded to the current preferred
        // version below. Anything else is a hand pick (or
        // no pin at all) and stands.
        let source_is_default = body
            .get("media_source_is_default")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // Hand-pick signal, three-state: `true` is an explicit
        // pick the pin cannot express (a duplicate episode
        // row/tile in the legacy multi-item shape, whose detail
        // page shows a single disabled source whose pin reads
        // as an untouched preselection); `false` is an explicit
        // default start (series NextUp: the server chose the
        // episode, so later episodes re-apply version_prefer);
        // absent/null means the entry point cannot tell (home/
        // continue/search cards, poster-entered detail), and
        // the backend decides from the season roster below —
        // a legacy duplicate-group item is a version choice by
        // identity. No extra request either way.
        let explicit_hand_picked =
            body.get("version_hand_picked").and_then(Value::as_bool);
        // Synthetic indexes (<= -1000) are explicit picks of
        // DeliveryUrl-only tracks, resolved to the exact
        // stream after the PlaybackInfo fetch below; other
        // values below -2 keep the old clamp to -2 (none).
        // Parsed here, before the fetch, because whether the
        // pick needs the pre-fetch detail cache (below) is
        // decided from it and the DeliveryUrl identity.
        let requested_subtitle = parse_subtitle_choice(clamp_int(
            body.get("subtitle_stream_index"),
            i64::MIN / 2,
            999,
            -1,
        ));
        let delivery_url_choice = subtitle_delivery_url_choice(body);
        // Captured before the fetch so an invalidation
        // landing mid-flight (refresh, logout) also stops
        // the cache write-back below, same as cached_get,
        // and so the write-back cannot regress a detail
        // cache a later-started fetch already refreshed.
        let generation = self.attempt_generation();
        let fetch_started = now_epoch();
        let params = p(&[("Fields", DETAIL_FIELDS)]);
        // The detail payload as the page saw it, captured
        // before the fetch and its cache write-back replace
        // it — but only when the pick actually resolves by
        // position against it (a synthetic index from a page
        // that sent no DeliveryUrl identity): that index is
        // a stream position in the payload the page saw, and
        // resolving it against the fresh item below could
        // name a different track if the server reordered
        // streams since. Every other play skips the cache
        // read and its JSON parse entirely.
        // The fetch asks for user data explicitly: the resume
        // position below is read from UserData, and a response
        // without it would restart playback from zero. The
        // single-item endpoint does not document this
        // parameter (its BaseItemDto carries UserData either
        // way on current servers), so this is belt-and-braces
        // against a server default change, not a proven
        // requirement. The cache file further down still keys
        // on the detail page's params, so the write-back
        // lands where detail reads.
        let mut fetch_params = params.clone();
        fetch_params.push(("EnableUserData".into(), "true".into()));
        let item_path = format!("Users/{uid}/Items/{item_id}");
        let detail_cache_file =
            self.cache_file(&server, &entry, "item", &item_path, &params);
        let cached_detail = needs_detail_cache_for_synthetic(
            requested_subtitle,
            &delivery_url_choice,
        )
        .then(|| self.read_cache(&detail_cache_file).map(|(_, data)| data))
        .flatten();
        let main = self
            .get(http, &server, &entry, &item_path, &fetch_params, 15)
            .await?;
        if !main.is_object() || main.get("Id").is_none() {
            return Err(LocalError::new("条目不存在", 404));
        }
        // This fetch is the same request the detail page
        // caches, already paid for: write it back so the
        // next detail open shows the current version list
        // instead of the pre-play cache for the rest of
        // the meta TTL. No extra server request; skipped
        // when caching is disabled, like fetch_and_cache,
        // and when the response carries no source list:
        // some servers omit MediaSources on this GET, and
        // writing that back would clobber a good cached
        // version list for the whole TTL.
        let has_sources = main
            .get("MediaSources")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        if has_sources && Self::tier_ttl(cfg, "meta") > 0.0 {
            self.write_cache(
                &detail_cache_file,
                &main,
                generation,
                fetch_started,
            );
        }
        // The pin came from the detail page, whose version
        // list may be cached; main was just fetched, so
        // resolve against it at no extra request. A pin the
        // current source list proves stale is dropped
        // (default version plays) rather than failing the
        // whole play; with no usable source list there is
        // no such proof, so the pin stands. A pin that is
        // only the cached preselection also gives way when
        // the current list prefers another version (a
        // newer release landed since the detail cache was
        // written); the track indexes picked on the old
        // preselection reset with it, like a dropped pin.
        let pin_dropped = match &media_source_id {
            Some(msid) => match resolve_pinned_source(&main, msid) {
                PinResolution::Resolved(id) => {
                    let upgrade = source_is_default
                        .then(|| default_pin_upgrade(cfg, &main, &id))
                        .flatten();
                    match upgrade {
                        Some(replacement) => {
                            tracing::info!(
                                "default-preselected media source \
                                 {id} superseded by current \
                                 preferred version {} for item \
                                 {item_id}",
                                replacement.as_deref().unwrap_or("(unpinned)")
                            );
                            media_source_id = replacement;
                            true
                        }
                        None => {
                            media_source_id = Some(id);
                            false
                        }
                    }
                }
                PinResolution::Unknown => false,
                PinResolution::Stale => {
                    tracing::warn!(
                        "pinned media source {msid} not uniquely in \
                         current source list for item {item_id}; \
                         playing default version"
                    );
                    media_source_id = None;
                    true
                }
            },
            None => false,
        };
        let start_ticks = match body.get("start_ticks") {
            None | Some(Value::Null) => main
                .get("UserData")
                .and_then(|u| u.get("PlaybackPositionTicks"))
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .clamp(0, 1_000_000_000_000_000),
            v => clamp_int(v, 0, 1_000_000_000_000_000, 0),
        };
        // Track indexes were picked on the pinned source;
        // when the pin dropped they would land on whatever
        // tracks the default source happens to number the
        // same, so fall back to auto. An explicit "no
        // subtitles" (-2) stays meaningful on any source.
        let audio = if pin_dropped {
            -1
        } else {
            clamp_int(body.get("audio_stream_index"), -1, 999, -1)
        };
        let mut subtitle = if pin_dropped && requested_subtitle != -2 {
            -1
        } else {
            requested_subtitle
        };
        let mut params = p(&[
            ("UserId", &uid),
            ("StartTimeTicks", &start_ticks.to_string()),
            ("IsPlayback", "true"),
        ]);
        if let Some(msid) = &media_source_id {
            params.push(("MediaSourceId".into(), msid.clone()));
        }
        if audio >= 0 {
            params.push(("AudioStreamIndex".into(), audio.to_string()));
        }
        params
            .push(("SubtitleStreamIndex".into(), subtitle.max(-1).to_string()));
        let mut playback = self
            .get(
                http,
                &server,
                &entry,
                &format!("Items/{item_id}/PlaybackInfo"),
                &params,
                20,
            )
            .await?;
        if !playback.is_object()
            || playback
                .get("MediaSources")
                .and_then(Value::as_array)
                .is_none_or(|a| a.is_empty())
        {
            return Err(LocalError::new("服务器没有返回可播放的媒体源", 502));
        }
        // Resolve an explicit synthetic pick to its exact
        // track by DeliveryUrl identity, then stamp the
        // synthetic index onto the matching stream in the
        // source playback will use, so the pipeline selects
        // that track, not the priority winner. The page
        // sends the picked track's DeliveryUrl, which is
        // immune to stream reordering since the detail
        // payload was minted; an older page without it
        // resolves the position against the detail cache
        // captured above (the payload the page saw), and
        // only with no cache against the fresh item. The
        // PlaybackInfo request above already sent -1
        // (synthetic indexes never reach the server). A pick
        // that no longer resolves falls back to auto.
        if is_synthetic_subtitle_index(subtitle) {
            let delivery_url = match delivery_url_choice {
                Some(choice) => choice,
                None => {
                    let minting = cached_detail.as_ref().unwrap_or(&main);
                    resolve_playing_source(
                        cfg,
                        minting,
                        media_source_id.as_deref(),
                    )
                    .and_then(|source| {
                        synthetic_subtitle_delivery_url(source, subtitle)
                    })
                }
            };
            let resolved = delivery_url.is_some_and(|url| {
                stamp_synthetic_subtitle(
                    cfg,
                    &mut playback,
                    subtitle,
                    &url,
                    media_source_id.as_deref(),
                )
            });
            if !resolved {
                tracing::warn!(
                    "synthetic subtitle index {subtitle} did not \
                     resolve for item {item_id}; playing auto"
                );
                subtitle = -1;
            }
        }
        // episodes_info (episodes-tier cached; one forced
        // refresh if the playing source is absent or this
        // is the cached tail)
        let mut episodes_info = json!([]);
        let id_str = |key: &str| match main.get(key) {
            Some(Value::String(v)) => v.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        };
        let series_id = id_str("SeriesId");
        let season_id = id_str("SeasonId");
        if !series_id.is_empty() && !season_id.is_empty() {
            let ep_params = p(&[
                ("UserId", &uid),
                ("Fields", EPISODE_FIELDS),
                ("SeasonId", &season_id),
            ]);
            let file = self.cache_file(
                &server,
                &entry,
                &episodes_cache_kind(&series_id),
                &format!("Shows/{series_id}/Episodes"),
                &ep_params,
            );
            let cache_age = self.read_cache(&file).and_then(|(fetched, _)| {
                let age = now_epoch() - fetched;
                (age >= 0.0 && age < Self::tier_ttl(cfg, "episodes"))
                    .then_some(age)
            });
            let was_cached = cache_age.is_some();
            if let Ok(v) = self
                .episodes_for(EpisodesRequest {
                    http,
                    cfg,
                    server: &server,
                    entry: &entry,
                    series: Some(&series_id),
                    season: Some(&season_id),
                    force: false,
                })
                .await
            {
                episodes_info =
                    v.get("items").cloned().unwrap_or_else(|| json!([]));
                if was_cached {
                    // One forced refresh at most, for either
                    // reason: the playing source is absent
                    // from the cached roster (a newer version
                    // landed since), or this is the cached
                    // tail and a new episode may have landed
                    // after it. A roster fetched fresh above
                    // (was_cached false) needs neither. The
                    // tail reason additionally waits out the
                    // 1-hour age gate so tail replays inside
                    // the hour cost no request; source-absent
                    // always refreshes (correctness, not
                    // freshness).
                    let tail = cache_age.is_some_and(tail_force_due)
                        && episodes_info
                            .as_array()
                            .is_some_and(|eps| episode_is_tail(eps, &item_id));
                    let source_absent = resolve_playing_source(
                        cfg,
                        &main,
                        media_source_id.as_deref(),
                    )
                    .is_some_and(|chosen| {
                        let chosen_key =
                            chosen.get("Id").map(id_key).unwrap_or_default();
                        !chosen_key.is_empty()
                            && !episodes_info.as_array().is_some_and(|eps| {
                                eps.iter().any(|ep| {
                                    let ep_match =
                                        ep.get("Id").is_some_and(|id| {
                                            id_key(id)
                                                == id_key(&Value::String(
                                                    item_id.clone(),
                                                ))
                                        });
                                    ep.get("MediaSources")
                                        .and_then(Value::as_array)
                                        .is_some_and(|sources| {
                                            sources.iter().any(|src| {
                                                let item_match = src
                                                    .get("ItemId")
                                                    .is_some_and(|id| {
                                                        id_key(id)
                                                            == id_key(
                                                                &Value::String(
                                                                    item_id
                                                                        .clone(
                                                                        ),
                                                                ),
                                                            )
                                                    });
                                                (ep_match || item_match)
                                                    && src
                                                        .get("Id")
                                                        .is_some_and(|id| {
                                                            id_key(id)
                                                                == chosen_key
                                                        })
                                            })
                                        })
                                })
                            })
                    });
                    if (tail || source_absent)
                        && let Ok(v) = self
                            .episodes_for(EpisodesRequest {
                                http,
                                cfg,
                                server: &server,
                                entry: &entry,
                                series: Some(&series_id),
                                season: Some(&season_id),
                                force: true,
                            })
                            .await
                    {
                        episodes_info = v
                            .get("items")
                            .cloned()
                            .unwrap_or_else(|| json!([]));
                    }
                }
            }
        }
        // Before the trim below can drain duplicate siblings:
        // is this item one version of a legacy duplicate group?
        let duplicate_group =
            legacy_duplicate_group(&episodes_info, &main, &item_id);
        if let Some(msid) = &media_source_id {
            // Manually chosen alternate version carries its own
            // ItemId. Align the selected episode's Id to it so the
            // downstream completeness check passes (otherwise it
            // refetches the season and falls back to episode one),
            // then trim earlier episodes so playback starts here.
            let source_item_id = playback
                .get("MediaSources")
                .and_then(|v| v.as_array())
                .and_then(|a| {
                    a.iter().find(|src| {
                        src.get("Id").is_some_and(|id| {
                            id_key(id) == id_key(&Value::String(msid.clone()))
                        })
                    })
                })
                .and_then(|src| src.get("ItemId").cloned());
            if let Some(eps) = episodes_info.as_array_mut()
                && let Some(pos) = eps.iter().position(|e| {
                    e.get("MediaSources")
                        .and_then(|v| v.as_array())
                        .is_some_and(|a| {
                            a.iter().any(|src| {
                                src.get("Id").is_some_and(|id| {
                                    id_key(id)
                                        == id_key(&Value::String(msid.clone()))
                                })
                            })
                        })
                })
            {
                // The position predicate matched
                // `ep.get("MediaSources")`, which only
                // succeeds for objects, so `ep` is
                // necessarily an object here.
                if let Some(sid) = source_item_id
                    && let Some(ep) = eps.get_mut(pos)
                    && let Some(obj) = ep.as_object_mut()
                {
                    obj.insert("Id".into(), sid);
                }
                eps.drain(..pos);
            }
        }
        // Re-read the entry for a token refreshed by a
        // relogin during the fetches above — but only
        // adopt it when it is still the same account.
        // An account switch mid-build must not pair the
        // validated uid with the new account's token;
        // the validated entry stands in that case.
        let entry =
            playback_entry_after_refetch(self.store.entry(&server), entry);
        let mut query: Vec<(String, String)> = vec![
            (
                "X-Emby-Device-Id".into(),
                wire_device_id(&self.store.device_id()),
            ),
            ("StartTimeTicks".into(), start_ticks.to_string()),
            ("X-Emby-Token".into(), str_field(&entry, "token").to_owned()),
            ("UserId".into(), uid.clone()),
            ("IsPlayback".into(), "true".into()),
        ];
        if let Some(msid) = &media_source_id {
            query.push(("MediaSourceId".into(), msid.clone()));
        }
        if audio >= 0 {
            query.push(("AudioStreamIndex".into(), audio.to_string()));
        }
        query.push(("SubtitleStreamIndex".into(), subtitle.to_string()));
        let qs = query
            .iter()
            .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let version = env!("CARGO_PKG_VERSION");
        Ok(json!({
            "ApiClient": {
                "_serverAddress": server,
                "_serverVersion": str_field(&entry, "server_version"),
            },
            "playbackData": playback,
            "playbackUrl": format!("{server}/emby/Items/{item_id}/PlaybackInfo?{qs}"),
            "request": {"headers": {}},
            "mountDiskEnable": "false",
            "extraData": {
                "mainEpInfo": main,
                "episodesInfo": episodes_info,
                "playlistInfo": [],
                "gmInfo": {"script": {"version": version},
                           "scriptHandler": "localBrowser", "version": version},
                // Hand pick: later episodes follow it.
                // Default/no pin (incl. a dropped pin):
                // every later episode re-applies
                // version_prefer. A dropped/upgraded pin
                // also cancels an explicit hand pick: the
                // version that actually plays is then the
                // default, not the one picked.
                // Explicit false is absolute (NextUp / new-
                // episode toast: server chose the episode);
                // only an absent signal lets duplicate-group
                // detection or a non-default pin imply a pick.
                "versionHandPicked": !pin_dropped
                    && match explicit_hand_picked {
                        Some(picked) => picked,
                        None => {
                            duplicate_group
                                || (media_source_id.is_some()
                                    && !source_is_default)
                        }
                    },
                "userAgent": etlp_core::UA_KISEKI,
            },
        }))
    }
}

// ── HTTP handlers ────────────────────────────────────────────────────────────

fn hostname_of(value: &str) -> String {
    let v = value.trim();
    let v = v.split("://").last().unwrap_or(v);
    let v = v.split('/').next().unwrap_or(v);
    let v = v.rsplit('@').next().unwrap_or(v);
    if let Some(rest) = v.strip_prefix('[') {
        return rest.split(']').next().unwrap_or("").to_lowercase();
    }
    v.split(':').next().unwrap_or("").to_lowercase()
}
fn is_loopback_host(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}
fn guard(
    headers: &HeaderMap,
    addr: Option<std::net::SocketAddr>,
) -> LResult<()> {
    match addr {
        Some(addr) if addr.ip().is_loopback() => {}
        _ => {
            return Err(LocalError::new("本地选片页只允许本机访问", 403));
        }
    }
    let get = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    match get("host") {
        Some(host) if is_loopback_host(&hostname_of(&host)) => {}
        _ => {
            return Err(LocalError::new("本地选片页只允许本机访问", 403));
        }
    }
    for name in ["origin", "referer"] {
        if let Some(v) = get(name)
            && !is_loopback_host(&hostname_of(&v))
        {
            return Err(LocalError::new("本地选片页只允许本机访问", 403));
        }
    }
    if let Some(site) = get("sec-fetch-site") {
        let site = site.to_lowercase();
        if site != "same-origin" && site != "none" {
            return Err(LocalError::new("本地选片页只允许本机访问", 403));
        }
    }
    Ok(())
}
fn query_map(uri: &Uri) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(q) = uri.query() {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && !v.is_empty()
            {
                map.insert(
                    percent_decode(k),
                    percent_decode(&v.replace('+', " ")),
                );
            }
        }
    }
    map
}
/// Only the exact `force=1` the page sends bypasses a cache
/// (resume row, continue-watching next-up); anything else
/// (absent, `force=0`, `force=true`) keeps the cached path,
/// so a stray parameter cannot turn every background redraw
/// into a server request.
fn force_param(q: &HashMap<String, String>) -> bool {
    q.get("force").is_some_and(|v| v == "1")
}
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes.get(i) == Some(&b'%')
            && i + 2 < bytes.len()
            && let Ok(n) =
                u8::from_str_radix(s.get(i + 1..i + 3).unwrap_or(""), 16)
        {
            out.push(n);
            i += 3;
            continue;
        }
        out.push(bytes.get(i).copied().unwrap_or_default());
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
fn json_response(status: u16, data: &Value) -> Response {
    let body = serde_json::to_string(data).unwrap_or_default();
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
        [
            ("Content-Type", "application/json; charset=utf-8"),
            ("Cache-Control", "no-store"),
            ("X-Content-Type-Options", "nosniff"),
        ],
        body,
    )
        .into_response()
}
fn error_response(e: &LocalError) -> Response {
    json_response(e.status, &json!({"error": e.message}))
}
fn state_with_cache(client: &LocalClient, state: Option<Value>) -> Value {
    let mut state = state.unwrap_or_else(|| client.store.public_state());
    if let Some(obj) = state.as_object_mut() {
        obj.insert("cache".into(), client.cache_stats());
        obj.insert(
            "resume_version".into(),
            json!(client.resume_version.load(Ordering::Acquire)),
        );
        obj.insert(
            "played_version".into(),
            json!(client.played_version.load(Ordering::Acquire)),
        );
    }
    state
}

pub async fn local_page(
    State(state): State<SharedState>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let _ = &state;
    if let Err(e) = guard(&headers, Some(addr)) {
        return error_response(&e);
    }
    (
        StatusCode::OK,
        [
            ("Content-Type", "text/html; charset=utf-8"),
            ("Cache-Control", "no-store"),
            ("X-Content-Type-Options", "nosniff"),
            (
                "Content-Security-Policy",
                "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'none'",
            ),
        ],
        PAGE_HTML,
    )
        .into_response()
}

pub async fn local_img(
    State(state): State<SharedState>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if let Err(e) = guard(&headers, Some(addr)) {
        return error_response(&e);
    }
    let cfg = LocalCfg::from_state(&state);
    match state
        .local
        .image(&state.http_client(), &cfg, &query_map(&uri))
        .await
    {
        Ok((bytes, ctype)) => (
            StatusCode::OK,
            [
                ("Content-Type", ctype.as_str()),
                ("Cache-Control", "private, max-age=86400"),
                ("X-Content-Type-Options", "nosniff"),
            ],
            bytes,
        )
            .into_response(),
        Err(e) => error_response(&e),
    }
}

pub async fn local_api(
    State(state): State<SharedState>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    AxumPath(action): AxumPath<String>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    if let Err(e) = guard(&headers, Some(addr)) {
        return error_response(&e);
    }
    if headers.get("x-etlp-local").and_then(|v| v.to_str().ok()) != Some("1") {
        return error_response(&LocalError::new("missing local header", 403));
    }
    // Hot-reload config (cache settings) like the Python handler, but
    // through the shared helper, never a bare `cfg.reload()`: this runs
    // on every selector request including the 3 s `version` poll, so a
    // hand-edited Bangumi token/subject_map would otherwise land in
    // memory here and the play path's snapshot compare would miss the
    // change (no read-cache swap, no unmatched clear). See
    // `AppState::reload_config_from_disk`. A bad hand-edit keeps the old
    // config and does not fail this request.
    let _ = state.reload_config_from_disk();
    let cfg = LocalCfg::from_state(&state);
    let http = state.http_client();
    let client = &state.local;
    let q = query_map(&uri);
    let result: LResult<Value> = if method == Method::GET {
        match action.as_str() {
            "state" => Ok(state_with_cache(client, None)),
            // The page already polls this every 3 s while
            // visible; carrying the search history here syncs
            // it across tabs with no extra request.
            "version" => {
                let (history, rev) = client.store.search_history();
                Ok(json!({"resume_version":
                    client.resume_version.load(Ordering::Acquire),
                    "played_version":
                    client.played_version.load(Ordering::Acquire),
                    "search_history": history,
                    "search_history_rev": rev,
                    "search_history_epoch": client.store.epoch}))
            }
            "views" => {
                client
                    .views(&http, &cfg, q.get("server").map(String::as_str))
                    .await
            }
            "resume" => {
                // force=1 (foreground home render: page open or
                // returning home) bypasses the resume cache TTL
                // with one server request, coalesced with any
                // fetch from the last RESUME_COALESCE_SEC (see
                // ResumeFetch::Home); a network/5xx failure
                // still falls back to the cached payload inside
                // cached_get_sourced, so home never blanks just
                // because the server is unreachable. Background
                // redraws omit force and read the local cache.
                let force = force_param(&q);
                let mode = if force {
                    ResumeFetch::Home
                } else {
                    ResumeFetch::Cached
                };
                let version_before =
                    client.resume_version.load(Ordering::Acquire);
                match client
                    .resume(
                        &http,
                        &cfg,
                        q.get("limit").map(String::as_str),
                        mode,
                        0.0,
                        q.get("server").map(String::as_str),
                    )
                    .await
                {
                    Ok((mut v, source)) => {
                        // Bump only for a real network refresh,
                        // forced or cache-miss: a coalesced cache
                        // hit, a shared coalesced payload, or a
                        // stale fallback changed nothing,
                        // and waking other home tabs to redraw
                        // the same cache is churn (the fetch that
                        // filled the cache bumped, or a background
                        // refresh is about to). attempted_network
                        // lets the page's stale-while-revalidate
                        // render skip its second phase when the
                        // first phase already tried the network,
                        // whether it got fresh data or fell back
                        // to stale cache after a failure.
                        if let Some(obj) = v.as_object_mut() {
                            obj.insert(
                                "from_network".into(),
                                json!(source.is_from_network()),
                            );
                            obj.insert(
                                "attempted_network".into(),
                                json!(source.attempted_network()),
                            );
                            let (active, _) = client.store.active();
                            if resume_bumps_version(
                                source,
                                obj.get("server").and_then(Value::as_str),
                                active.as_deref(),
                            ) {
                                // Sync other home tabs to the
                                // refreshed cache; the returned
                                // version lets the requesting tab
                                // adopt it as its poll baseline
                                // instead of redrawing itself.
                                // Withheld when another bump
                                // landed during the fetch (see
                                // bump_resume_version).
                                if let Some(version) = bump_resume_version(
                                    &client.resume_version,
                                    version_before,
                                ) {
                                    obj.insert(
                                        "resume_version".into(),
                                        json!(version),
                                    );
                                }
                            }
                        }
                        Ok(v)
                    }
                    Err(e) => Err(e),
                }
            }
            "latest" => {
                client
                    .latest(
                        &http,
                        &cfg,
                        q.get("parent_id").map(String::as_str),
                        q.get("limit").map(String::as_str),
                        q.get("server").map(String::as_str),
                    )
                    .await
            }
            "items" => client.items(&http, &cfg, &q).await,
            "item" => {
                client
                    .item(
                        &http,
                        &cfg,
                        q.get("id").map(String::as_str),
                        q.get("server").map(String::as_str),
                    )
                    .await
            }
            "seasons" => {
                client
                    .seasons(
                        &http,
                        &cfg,
                        q.get("id").map(String::as_str),
                        force_param(&q),
                        q.get("server").map(String::as_str),
                    )
                    .await
            }
            "episodes" => {
                client
                    .episodes(
                        &http,
                        &cfg,
                        q.get("series_id").map(String::as_str),
                        q.get("season_id").map(String::as_str),
                        force_param(&q),
                        q.get("server").map(String::as_str),
                    )
                    .await
            }
            "nextup" => {
                client
                    .next_up(
                        &http,
                        &cfg,
                        q.get("series_id").map(String::as_str),
                        force_param(&q),
                    )
                    .await
            }
            "aggregate_search" => {
                client
                    .aggregate_search(
                        &http,
                        &cfg,
                        q.get("term").map(String::as_str),
                    )
                    .await
            }
            "favorites" => {
                client
                    .favorites(&http, &cfg, q.get("server").map(String::as_str))
                    .await
            }
            "aggregate_favorites" => {
                Ok(client.aggregate_favorites(&http, &cfg).await)
            }
            _ => Err(LocalError::new("not found", 404)),
        }
    } else if method == Method::POST {
        let raw = body.get(..body.len().min(65536)).unwrap_or(&[]);
        let parsed: Result<Value, _> = if raw.is_empty() {
            Ok(json!({}))
        } else {
            serde_json::from_slice(raw)
        };
        match parsed {
            Err(_) => Err(LocalError::bad("请求不是 JSON")),
            Ok(body) if !body.is_object() => {
                Err(LocalError::bad("请求格式不对"))
            }
            Ok(body) => match action.as_str() {
                "login" => client
                    .login(&http, &body)
                    .await
                    .map(|s| state_with_cache(client, Some(s))),
                "logout" => {
                    let server = body
                        .get("server")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| client.store.active().0);
                    if let Some(server) = &server {
                        let _ = client.clear_cache("all", Some(server));
                    }
                    client.store.remove(server.as_deref());
                    Ok(state_with_cache(client, None))
                }
                "cache_clear" => client.clear_cache(
                    if body.get("scope").and_then(Value::as_str) == Some("all")
                    {
                        "all"
                    } else {
                        "api"
                    },
                    None,
                ),
                "switch" => {
                    let server = body
                        .get("server")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    match client.store.switch(server) {
                        Ok(()) => {
                            let me = client.clone();
                            let st = state.clone();
                            let not_before = now_epoch();
                            tokio::spawn(async move {
                                let cfg = LocalCfg::from_state(&st);
                                me.refresh_resume(
                                    &st.http_client(),
                                    &cfg,
                                    not_before,
                                )
                                .await;
                            });
                            Ok(state_with_cache(client, None))
                        }
                        Err(e) => Err(e),
                    }
                }
                "reorder" => client
                    .store
                    .reorder(body.get("order").unwrap_or(&Value::Null))
                    .map(|()| state_with_cache(client, None)),
                "edit" => client
                    .edit_server(&http, &body)
                    .await
                    .map(|s| state_with_cache(client, Some(s))),
                "rename" => {
                    let server = body
                        .get("server")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| client.store.active().0)
                        .unwrap_or_default();
                    client
                        .store
                        .rename(
                            &server,
                            body.get("name").unwrap_or(&Value::Null),
                        )
                        .map(|()| state_with_cache(client, None))
                }
                "aggregate_select" => client
                    .store
                    .set_aggregate(body.get("servers").unwrap_or(&Value::Null))
                    .map(|()| state_with_cache(client, None)),
                // Local-only write (no Emby request). Returns
                // just the authoritative list, not full state:
                // the page updates its history variable without
                // rebuilding the server list under the user.
                "search_history" => client
                    .store
                    .save_search_history(
                        body.get("client").and_then(Value::as_str),
                        body.get("seq").and_then(Value::as_u64),
                        body.get("ts").and_then(Value::as_u64),
                        body.get("clear").and_then(Value::as_bool)
                            == Some(true),
                        body.get("term").and_then(Value::as_str).unwrap_or(""),
                    )
                    .map(|(h, rev)| {
                        json!({"search_history": h,
                               "search_history_rev": rev,
                               "search_history_epoch":
                                   client.store.epoch})
                    }),
                "mark_played" => match client.mark_played(&http, &body).await {
                    Ok(v) => {
                        let (active, _) = client.store.active();
                        if mark_refreshes_resume(&body, active.as_deref()) {
                            let me = client.clone();
                            let st = state.clone();
                            // Only a fetch starting after the mark
                            // landed may substitute for this refresh.
                            let not_before = now_epoch();
                            tokio::spawn(async move {
                                let cfg = LocalCfg::from_state(&st);
                                me.refresh_resume(
                                    &st.http_client(),
                                    &cfg,
                                    not_before,
                                )
                                .await;
                            });
                        }
                        Ok(v)
                    }
                    Err(e) => Err(e),
                },
                "mark_favorite" => client.mark_favorite(&http, &body).await,
                // No resume refresh spawn here (unlike mark_played):
                // the cache was scrubbed locally, so redrawing home
                // costs no server request.
                "hide_resume" => client.hide_from_resume(&http, &body).await,
                "play" => {
                    // Reserve the single-play gate atomically
                    // before building the payload: a
                    // double-click's second request is 409
                    // here, before it issues any server
                    // request of its own.
                    // RAII: dropping the guard releases the
                    // reservation, so this handler future
                    // being dropped mid-await (tab closed,
                    // request cancelled) cannot wedge the
                    // gate. Disarmed only once the playback
                    // chain has spawned and owns the count.
                    match state.try_reserve_play_guard() {
                        None => Err(LocalError::new(
                            "播放器正在运行，先关闭当前播放再点播",
                            409,
                        )),
                        Some(mut guard) => {
                            match client
                                .build_play_payload(&http, &cfg, &body)
                                .await
                            {
                                Ok(payload) => {
                                    let _ = client.invalidate_after_play();
                                    match crate::routes::play::play_local_payload_reserved(
                                        &state, payload,
                                    ) {
                                        Ok(()) => {
                                            guard.disarm();
                                            Ok(json!({"ok": true}))
                                        }
                                        Err((status, message)) => Err(
                                            LocalError::new(
                                                message, status,
                                            ),
                                        ),
                                    }
                                }
                                Err(e) => Err(e),
                            }
                        }
                    }
                }
                _ => Err(LocalError::new("not found", 404)),
            },
        }
    } else {
        Err(LocalError::new("method not allowed", 405))
    };
    match result {
        Ok(v) => json_response(200, &v),
        Err(e) => error_response(&e),
    }
}

/// Delay after playback progress has been written back to the media
/// server before refreshing continue-watching.
const RESUME_REFRESH_DELAY_SECS: u64 = 5;

/// Play the episode a new-episode toast click named, on
/// the stored server and account it came from, through
/// the same payload builder and 409 single-play gate as
/// a selector click. The gate is reserved atomically
/// before the payload fetch, so clicking while the tail
/// episode is still playing — or double-clicking the
/// toast — costs zero server requests and cannot start
/// a second player. Errors are (status, message) for
/// the host to toast; every failure path releases the
/// reservation.
pub async fn play_new_episode(
    state: &SharedState,
    target: &crate::sync_notify::NewEpisodePlayTarget,
) -> Result<(), (u16, String)> {
    with_play_reservation(state, || play_new_episode_reserved(state, target))
        .await
}

/// Reserve the single-play gate as an RAII guard, run
/// `run`, and disarm only on success (the spawned
/// playback chain then owns the count). Any failure —
/// or this future being dropped mid-await — releases
/// the reservation exactly once via the guard's drop;
/// `play_local_payload_reserved` deliberately does not
/// release on its own error, so nothing double-frees.
async fn with_play_reservation<F, Fut>(
    state: &SharedState,
    run: F,
) -> Result<(), (u16, String)>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<(), (u16, String)>>,
{
    let Some(mut guard) = state.try_reserve_play_guard() else {
        return Err((409, "播放器正在运行，先关闭当前播放再点播".to_owned()));
    };
    let result = run().await;
    if result.is_ok() {
        guard.disarm();
    }
    result
}

async fn play_new_episode_reserved(
    state: &SharedState,
    target: &crate::sync_notify::NewEpisodePlayTarget,
) -> Result<(), (u16, String)> {
    let client = &state.local;
    let entry = client.store.entry(&target.server).ok_or_else(|| {
        (404, "该服务器已不在选片页中，无法播放新一集".to_owned())
    })?;
    // The toast may have waited in Notification Center
    // across an account switch on this server: playing
    // would use the new account's token and write its
    // progress/sync for an episode found under the old
    // one. Refuse instead (the failure toast's retry
    // keeps failing until the account matches again).
    let entry_uid = str_field(&entry, "user_id");
    let entry_key = id_key(&Value::String(entry_uid.to_owned()));
    let target_key = id_key(&Value::String(target.user_id.clone()));
    // Empty on both sides must not pass as a match:
    // detection only arms with a real user id, so an
    // empty target id is never legitimate here.
    if target_key.is_empty() || entry_key != target_key {
        return Err((403, "该服务器账号已变更，无法播放新一集".to_owned()));
    }
    let _ = state.reload_config_from_disk();
    let cfg = LocalCfg::from_state(state);
    let http = state.http_client();
    // Server/notification chose this episode, like NextUp:
    // explicit default start, so later episodes re-apply
    // version_prefer instead of following this version.
    let body = json!({ "item_id": target.episode_id,
                       "version_hand_picked": false });
    let payload = client
        .build_play_payload_on(&http, &cfg, &target.server, &entry, &body)
        .await
        .map_err(|e| (e.status, e.message))?;
    client.invalidate_after_play_on(&target.server, &entry);
    crate::routes::play::play_local_payload_reserved(state, payload)
}

/// Called once playback progress has been written back to the media
/// server: refresh continue-watching for the active server after a short
/// delay so the server has settled the new resume point.
pub fn notify_playback_finished(state: &SharedState) {
    state
        .local
        .schedule_resume_refresh(state.clone(), RESUME_REFRESH_DELAY_SECS);
}

/// Called after playback write-back with the settlement
/// entries: mirror confirmed played marks into the local
/// selector's cached detail payloads (see
/// LocalClient::apply_played_marks). Local file work only;
/// no server requests.
pub fn apply_played_marks(state: &SharedState, entries: &[SyncEntry<'_>]) {
    state.local.apply_played_marks(entries);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `value[key]` without indexing, but stricter:
    /// panics with the key named when absent, where
    /// serde_json indexing would yield `Null`.
    fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
        value
            .get(key)
            .unwrap_or_else(|| panic!("missing field {key} in {value}"))
    }

    /// `value[index]` for a JSON array, without
    /// indexing, but stricter: panics when absent,
    /// where serde_json indexing would yield `Null`.
    fn elem(value: &Value, index: usize) -> &Value {
        value
            .as_array()
            .and_then(|items| items.get(index))
            .unwrap_or_else(|| panic!("missing element {index} in {value}"))
    }

    /// `items[index]` for a slice, without indexing.
    fn at<T>(items: &[T], index: usize) -> &T {
        items
            .get(index)
            .unwrap_or_else(|| panic!("missing element {index}"))
    }

    /// `value[key] = assigned` for a JSON object.
    /// Callers pass constructed objects; panics on a
    /// non-object instead of silently replacing it.
    fn set_field(value: &mut Value, key: &str, assigned: Value) {
        assert!(value.is_object(), "set_field {key} on non-object {value}");
        let obj = value.as_object_mut().expect("checked object above");
        obj.insert(key.into(), assigned);
    }

    #[test]
    fn normalize_urls() {
        assert_eq!(
            normalize_server_url("example.com").unwrap(),
            "https://example.com"
        );
        assert_eq!(
            normalize_server_url("192.168.1.2:8096").unwrap(),
            "http://192.168.1.2:8096"
        );
        assert_eq!(
            normalize_server_url("host:8920").unwrap(),
            "https://host:8920"
        );
        assert_eq!(
            normalize_server_url("https://h:8096/emby/web/index.html#!/home")
                .unwrap(),
            "https://h:8096"
        );
        assert!(normalize_server_url("https://u:p@h").is_err());
        assert_eq!(
            normalize_server_url("HTTP://Host:08096?x=1").unwrap(),
            "http://host:8096"
        );
        assert!(normalize_server_url("https://:8096").is_err());
        assert!(normalize_server_url("https://[::1").is_err());
        assert!(normalize_server_url("https://h/base/%2e%2e/x").is_err());
    }

    #[test]
    fn guards() {
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(!is_loopback_host("evil.com"));
        assert_eq!(hostname_of("http://127.0.0.1:58000/local"), "127.0.0.1");
    }

    #[test]
    fn guard_requires_loopback_addr_and_host() {
        let mut h = HeaderMap::new();
        h.insert("host", "127.0.0.1:58000".parse().unwrap());
        let local: std::net::SocketAddr = "127.0.0.1:1234".parse().unwrap();
        let remote: std::net::SocketAddr = "192.168.1.9:1234".parse().unwrap();
        assert!(guard(&h, Some(local)).is_ok());
        assert!(guard(&h, Some(remote)).is_err());
        assert!(guard(&h, None).is_err());
        assert!(guard(&HeaderMap::new(), Some(local)).is_err());
    }

    /// One selector `version` poll (the page sends this every 3 s).
    async fn poll_version(state: &SharedState) -> StatusCode {
        let mut headers = HeaderMap::new();
        headers.insert("host", "127.0.0.1:58000".parse().unwrap());
        headers.insert("x-etlp-local", "1".parse().unwrap());
        let addr: std::net::SocketAddr = "127.0.0.1:1234".parse().unwrap();
        local_api(
            State(state.clone()),
            ConnectInfo(addr),
            AxumPath("version".to_owned()),
            Method::GET,
            headers,
            Uri::from_static("/local/api/version"),
            Bytes::new(),
        )
        .await
        .status()
    }

    #[tokio::test]
    async fn local_api_version_poll_applies_hand_edited_bangumi_auth_before_play()
    -> Result<(), Box<dyn std::error::Error>> {
        let (state, dir) = crate::state::test_helpers::test_state();
        let config_path = dir.path().join("config.toml");
        let original = std::fs::read_to_string(&config_path)?;
        let key = "bangumi:series:h:1";
        let cache_before = state.bgm_read_cache();
        cache_before
            .insert(Arc::from("subject:1"), json!({"id": 1}))
            .await;
        state.mark_bangumi_unmatched(key);

        // Hand-edit token + subject_map while the selector is open. The
        // poll itself must swap the read cache and clear the negative
        // cache; before the shared-helper fix the bare reload here loaded
        // the new config silently and the play path then saw no change.
        std::fs::write(
            &config_path,
            format!(
                "{original}\n[bangumi]\nusername = \"new-user\"\n\
                 access_token = \"new-token\"\n\
                 subject_map = [\"tmdb:1|type:tv -> bgm:2\"]\n"
            ),
        )?;
        assert_eq!(poll_version(&state).await, StatusCode::OK);

        {
            let cfg = state.config.read().expect("config lock");
            assert_eq!(cfg.bangumi.username, "new-user");
            assert_eq!(cfg.bangumi.access_token, "new-token");
            assert_eq!(cfg.bangumi.subject_map.len(), 1);
        }
        let cache_after_poll = state.bgm_read_cache();
        assert!(
            !Arc::ptr_eq(&cache_before, &cache_after_poll),
            "selector poll must swap the read cache on auth change"
        );
        assert_eq!(
            cache_after_poll.get(&Arc::<str>::from("subject:1")).await,
            None,
            "new credentials must not pair with the old account's cache"
        );
        assert!(
            !state.is_bangumi_unmatched(key),
            "selector poll must clear the negative cache"
        );

        // Play-path reload (same helper the play routes call) now sees an
        // unchanged config: no second swap, no spurious clear.
        state.mark_bangumi_unmatched(key);
        cache_after_poll
            .insert(Arc::from("subject:1"), json!({"id": 1}))
            .await;
        let play_outcome = state.reload_config_from_disk();
        assert!(play_outcome.reloaded);
        assert!(!play_outcome.bangumi_auth_changed);
        assert!(!play_outcome.bangumi_or_tmdb_changed);
        assert!(Arc::ptr_eq(&cache_after_poll, &state.bgm_read_cache()));
        assert!(state.is_bangumi_unmatched(key));

        // Unchanged polls likewise preserve identity and contents.
        assert_eq!(poll_version(&state).await, StatusCode::OK);
        assert!(Arc::ptr_eq(&cache_after_poll, &state.bgm_read_cache()));
        assert!(state.is_bangumi_unmatched(key));
        assert!(
            cache_after_poll
                .get(&Arc::<str>::from("subject:1"))
                .await
                .is_some()
        );

        // A bad hand-edit must not break the local API or drop the old
        // config/caches.
        std::fs::write(&config_path, "[bangumi\naccess_token = ")?;
        assert_eq!(poll_version(&state).await, StatusCode::OK);
        {
            let cfg = state.config.read().expect("config lock");
            assert_eq!(cfg.bangumi.access_token, "new-token");
        }
        assert!(Arc::ptr_eq(&cache_after_poll, &state.bgm_read_cache()));
        assert!(state.is_bangumi_unmatched(key));
        Ok(())
    }

    #[test]
    fn server_order_preserved() {
        let v: Value = serde_json::from_str(r#"{"b":1,"a":2,"c":3}"#).unwrap();
        let keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["b", "a", "c"]);
    }

    #[test]
    fn defaults_pick_forced_and_external() {
        let cfg = LocalCfg {
            subtitle_priority: vec!["简体".into()],
            ..Default::default()
        };
        let source = json!({"MediaStreams": [
            {"Type": "Audio", "Index": 1, "IsDefault": true},
            {"Type": "Subtitle", "Index": 2, "IsForced": true},
            {"Type": "Subtitle", "Index": 3, "IsExternal": true, "Title": "简体中文"},
        ]});
        let d = source_defaults(&cfg, &source);
        assert_eq!(field(&d, "audio").as_i64(), Some(1));
        assert_eq!(field(&d, "subtitle").as_i64(), Some(3));
    }

    #[test]
    fn defaults_break_priority_ties_like_backend() {
        // Same first-rule hit (keyword case differs); only the
        // simplified track also hits the second rule, so the
        // detail default matches the backend -1/-3 choice
        // instead of falling back to stream index order.
        let cfg = LocalCfg {
            subtitle_priority: vec!["SweetSub".into(), "简".into()],
            ..Default::default()
        };
        let source = json!({"MediaStreams": [
            {"Type": "Subtitle", "Index": 2, "IsExternal": true,
             "Title": "[繁日]SweetSub"},
            {"Type": "Subtitle", "Index": 3, "IsExternal": true,
             "Title": "[简日]SweetSub"},
        ]});
        let d = source_defaults(&cfg, &source);
        assert_eq!(field(&d, "subtitle").as_i64(), Some(3));
    }

    #[test]
    fn defaults_exact_tie_keeps_array_position_like_backend() {
        // Identical priority matches but Index order reversed
        // against array order: the backend min_by keeps the
        // first stream in array order, so the detail default
        // must too, not the smaller stream Index.
        let cfg = LocalCfg {
            subtitle_priority: vec!["简".into()],
            ..Default::default()
        };
        let source = json!({"MediaStreams": [
            {"Type": "Subtitle", "Index": 5, "IsExternal": true,
             "Title": "简体中文"},
            {"Type": "Subtitle", "Index": 3, "IsExternal": true,
             "Title": "简体中文"},
        ]});
        let d = source_defaults(&cfg, &source);
        assert_eq!(field(&d, "subtitle").as_i64(), Some(5));
    }

    #[test]
    fn defaults_embedded_fallback_only_without_external_like_backend() {
        // Backend `-1`: embedded tracks are picked by priority
        // only when no external subtitle exists. An external
        // track that matches no rule must not let the detail
        // default fall back to a matching embedded track.
        let cfg = LocalCfg {
            subtitle_priority: vec!["简体".into()],
            ..Default::default()
        };
        let source = json!({"MediaStreams": [
            {"Type": "Subtitle", "Index": 2, "IsExternal": true,
             "Title": "English"},
            {"Type": "Subtitle", "Index": 3, "Title": "简体中文"},
        ]});
        let d = source_defaults(&cfg, &source);
        assert_eq!(field(&d, "subtitle").as_i64(), Some(-1));
        // With no external track at all, the embedded match is
        // still preselected, exactly like the backend.
        let source = json!({"MediaStreams": [
            {"Type": "Subtitle", "Index": 3, "Title": "简体中文"},
        ]});
        let d = source_defaults(&cfg, &source);
        assert_eq!(field(&d, "subtitle").as_i64(), Some(3));
    }

    #[test]
    fn defaults_unaddressable_external_counts_as_no_external_like_backend() {
        // The backend external pool excludes tracks with no
        // non-negative Index and no usable DeliveryUrl, so an
        // embedded priority match still applies. The detail
        // default must use the same pool definition, not just
        // IsExternal.
        let cfg = LocalCfg {
            subtitle_priority: vec!["简体".into()],
            ..Default::default()
        };
        // No Index, no DeliveryUrl: unaddressable even though
        // its title matches; the embedded match is preselected.
        let source = json!({"MediaStreams": [
            {"Type": "Subtitle", "IsExternal": true,
             "Title": "简体外挂"},
            {"Type": "Subtitle", "Index": 3, "Title": "简体中文"},
        ]});
        let d = source_defaults(&cfg, &source);
        assert_eq!(field(&d, "subtitle").as_i64(), Some(3));
        // A sup bitmap track with only a DeliveryUrl is likewise
        // unaddressable (usable_delivery_url excludes sup).
        let source = json!({"MediaStreams": [
            {"Type": "Subtitle", "IsExternal": true,
             "Codec": "sup", "Title": "简体外挂",
             "DeliveryUrl": "/Videos/1/abc/Subtitles/2/Stream.sup"},
            {"Type": "Subtitle", "Index": 3, "Title": "简体中文"},
        ]});
        let d = source_defaults(&cfg, &source);
        assert_eq!(field(&d, "subtitle").as_i64(), Some(3));
        // A usable DeliveryUrl alone makes the external track
        // addressable: the pool is non-empty, no rule matches
        // it, and the embedded pool is not consulted.
        let source = json!({"MediaStreams": [
            {"Type": "Subtitle", "IsExternal": true,
             "Codec": "ass", "Title": "English",
             "DeliveryUrl": "/Videos/1/abc/Subtitles/2/Stream.ass"},
            {"Type": "Subtitle", "Index": 3, "Title": "简体中文"},
        ]});
        let d = source_defaults(&cfg, &source);
        assert_eq!(field(&d, "subtitle").as_i64(), Some(-1));
    }

    #[test]
    fn defaults_addressability_shapes_match_backend_pool() {
        let cfg = LocalCfg {
            subtitle_priority: vec!["简体".into()],
            ..Default::default()
        };
        // Protocol-relative DeliveryUrl is not usable: the
        // external track does not count, embedded match applies.
        let source = json!({"MediaStreams": [
            {"Type": "Subtitle", "IsExternal": true,
             "Codec": "ass", "Title": "简体外挂",
             "DeliveryUrl": "//evil.example/Subtitles/2/Stream.ass"},
            {"Type": "Subtitle", "Index": 3, "Title": "简体中文"},
        ]});
        let d = source_defaults(&cfg, &source);
        assert_eq!(field(&d, "subtitle").as_i64(), Some(3));
        // A sup track WITH a real Index is addressable via the
        // Index URL: pool non-empty, no priority match, so the
        // embedded pool is not consulted.
        let source = json!({"MediaStreams": [
            {"Type": "Subtitle", "Index": 2, "IsExternal": true,
             "Codec": "sup", "Title": "English",
             "DeliveryUrl": "/Videos/1/abc/Subtitles/2/Stream.sup"},
            {"Type": "Subtitle", "Index": 3, "Title": "简体中文"},
        ]});
        let d = source_defaults(&cfg, &source);
        assert_eq!(field(&d, "subtitle").as_i64(), Some(-1));
        // Negative Index sentinel plus usable DeliveryUrl:
        // addressable, and the priority winner is preselected
        // via its synthetic display index after normalization.
        let mut item = json!({"MediaSources": [{"Id": "s1",
            "MediaStreams": [
            {"Type": "Subtitle", "Index": -1, "IsExternal": true,
             "Codec": "ass", "Title": "简体外挂",
             "DeliveryUrl": "/Videos/1/abc/Subtitles/2/Stream.ass"},
            {"Type": "Subtitle", "Index": 3, "Title": "简体中文"},
        ]}]});
        normalize_detail_subtitle_indexes(&mut item);
        let Some(source) = item.pointer("/MediaSources/0") else {
            panic!("normalized item lost its source");
        };
        assert_eq!(
            source
                .pointer("/MediaStreams/0/Index")
                .and_then(Value::as_i64),
            Some(synthetic_subtitle_index(0))
        );
        let d = source_defaults(&cfg, source);
        assert_eq!(
            field(&d, "subtitle").as_i64(),
            Some(synthetic_subtitle_index(0))
        );
    }

    #[test]
    fn subtitle_choice_and_synthetic_resolution() {
        // Real/auto/none/synthetic pass through; other values
        // below -2 keep the old clamp to none, not auto.
        for (raw, want) in [
            (2, 2),
            (0, 0),
            (-1, -1),
            (-2, -2),
            (-3, -2),
            (-999, -2),
            (-1000, -1000),
            (-1002, -1002),
        ] {
            assert_eq!(parse_subtitle_choice(raw), want, "raw={raw}");
        }
        // Synthetic index resolves by position in the minting
        // source to the track's DeliveryUrl identity.
        let source = json!({"MediaStreams": [
            {"Type": "Video", "Index": 0},
            {"Type": "Subtitle", "Index": 1, "IsExternal": true,
             "Codec": "ass", "Title": "简体",
             "DeliveryUrl": "/Videos/1/abc/Subtitles/1/Stream.ass"},
            {"Type": "Subtitle", "IsExternal": true,
             "Codec": "ass", "Title": "English",
             "DeliveryUrl": "/Videos/1/abc/Subtitles/9/Stream.ass"},
        ]});
        assert_eq!(
            synthetic_subtitle_delivery_url(
                &source,
                synthetic_subtitle_index(2)
            )
            .as_deref(),
            Some("/Videos/1/abc/Subtitles/9/Stream.ass")
        );
        // Wrong position / real-index track does not resolve.
        assert_eq!(
            synthetic_subtitle_delivery_url(
                &source,
                synthetic_subtitle_index(1)
            ),
            None
        );
        assert_eq!(
            synthetic_subtitle_delivery_url(
                &source,
                synthetic_subtitle_index(9)
            ),
            None
        );
        // Stamping matches by DeliveryUrl regardless of the
        // PlaybackInfo stream order, but only in the source
        // playback will use: the same DeliveryUrl in another
        // version is neither stamped nor counted as success.
        let cfg = LocalCfg::default();
        let english = json!({"Type": "Subtitle", "IsExternal": true,
             "Codec": "ass", "Title": "English",
             "DeliveryUrl": "/Videos/1/abc/Subtitles/9/Stream.ass"});
        let mut playback = json!({"MediaSources": [
            {"Id": "s1", "MediaStreams": [english.clone(),
             {"Type": "Video", "Index": 0}]},
            {"Id": "s2", "MediaStreams": [english.clone()]},
        ]});
        assert!(stamp_synthetic_subtitle(
            &cfg,
            &mut playback,
            synthetic_subtitle_index(2),
            "/Videos/1/abc/Subtitles/9/Stream.ass",
            Some("s1")
        ));
        assert_eq!(
            playback
                .pointer("/MediaSources/0/MediaStreams/0/Index")
                .and_then(Value::as_i64),
            Some(synthetic_subtitle_index(2))
        );
        assert_eq!(
            playback.pointer("/MediaSources/1/MediaStreams/0/Index"),
            None
        );
        assert!(!stamp_synthetic_subtitle(
            &cfg,
            &mut playback,
            synthetic_subtitle_index(2),
            "/Videos/1/abc/Subtitles/404/Stream.ass",
            Some("s1")
        ));
        // Match only in the other version: not a success, and
        // that version stays unstamped.
        let mut playback = json!({"MediaSources": [
            {"Id": "s1", "MediaStreams": [{"Type": "Video", "Index": 0}]},
            {"Id": "s2", "MediaStreams": [english]},
        ]});
        assert!(!stamp_synthetic_subtitle(
            &cfg,
            &mut playback,
            synthetic_subtitle_index(2),
            "/Videos/1/abc/Subtitles/9/Stream.ass",
            Some("s1")
        ));
        assert_eq!(
            playback.pointer("/MediaSources/1/MediaStreams/0/Index"),
            None
        );
        // A matched stream that cannot load by its
        // DeliveryUrl must not stamp: a `sup` track carrying
        // the same URL would otherwise be selected and build
        // an invalid synthetic-index subtitle request. The
        // scan continues past it to a usable duplicate, and
        // a usable stream that gained a real Index in
        // PlaybackInfo still stamps (same track, loaded by
        // DeliveryUrl).
        let sup = json!({"Type": "Subtitle", "IsExternal": true,
             "Codec": "sup", "Title": "English sup",
             "DeliveryUrl": "/Videos/1/abc/Subtitles/9/Stream.ass"});
        let mut playback = json!({"MediaSources": [
            {"Id": "s1", "MediaStreams": [sup.clone()]},
        ]});
        assert!(!stamp_synthetic_subtitle(
            &cfg,
            &mut playback,
            synthetic_subtitle_index(2),
            "/Videos/1/abc/Subtitles/9/Stream.ass",
            Some("s1")
        ));
        assert_eq!(
            playback.pointer("/MediaSources/0/MediaStreams/0/Index"),
            None
        );
        let ass = json!({"Type": "Subtitle", "IsExternal": true,
             "Codec": "ass", "Title": "English", "Index": 7,
             "DeliveryUrl": "/Videos/1/abc/Subtitles/9/Stream.ass"});
        let mut playback = json!({"MediaSources": [
            {"Id": "s1", "MediaStreams": [sup, ass]},
        ]});
        assert!(stamp_synthetic_subtitle(
            &cfg,
            &mut playback,
            synthetic_subtitle_index(2),
            "/Videos/1/abc/Subtitles/9/Stream.ass",
            Some("s1")
        ));
        assert_eq!(
            playback.pointer("/MediaSources/0/MediaStreams/0/Index"),
            None
        );
        assert_eq!(
            playback
                .pointer("/MediaSources/0/MediaStreams/1/Index")
                .and_then(Value::as_i64),
            Some(synthetic_subtitle_index(2))
        );
        // Page-sent DeliveryUrl identity: only an absent
        // field means resolve by position (older page);
        // `null` and anything else unusable is
        // present-but-unusable and degrades to auto.
        assert_eq!(subtitle_delivery_url_choice(&json!({})), None);
        assert_eq!(
            subtitle_delivery_url_choice(
                &json!({"subtitle_delivery_url": null})
            ),
            Some(None)
        );
        assert_eq!(
            subtitle_delivery_url_choice(&json!({
                "subtitle_delivery_url":
                    " /Videos/1/abc/Subtitles/9/Stream.ass "
            })),
            Some(Some("/Videos/1/abc/Subtitles/9/Stream.ass".to_owned()))
        );
        for bad in ["https://evil.example/x", "//evil.example/x", "/a b"] {
            assert_eq!(
                subtitle_delivery_url_choice(
                    &json!({"subtitle_delivery_url": bad})
                ),
                Some(None),
                "bad={bad}"
            );
        }
        for bad in [json!(7), json!(true), json!(["/x"]), json!({"u": "/x"})] {
            assert_eq!(
                subtitle_delivery_url_choice(
                    &json!({"subtitle_delivery_url": bad})
                ),
                Some(None),
                "bad={bad}"
            );
        }
        // The pre-fetch detail cache is read only for a
        // synthetic pick with no identity field at all;
        // ordinary plays and identity-carrying (or
        // explicitly identity-less) synthetic picks skip it.
        let synthetic = synthetic_subtitle_index(2);
        assert!(needs_detail_cache_for_synthetic(synthetic, &None));
        assert!(!needs_detail_cache_for_synthetic(synthetic, &Some(None)));
        assert!(!needs_detail_cache_for_synthetic(
            synthetic,
            &Some(Some("/Videos/1/abc/Subtitles/9/Stream.ass".to_owned()))
        ));
        for ordinary in [7, -1, -2] {
            assert!(!needs_detail_cache_for_synthetic(ordinary, &None));
        }
    }

    #[test]
    fn defaults_unreachable_forced_does_not_block_default() {
        let cfg = LocalCfg {
            subtitle_priority: vec!["简体".into()],
            ..Default::default()
        };
        // Forced external with neither Index nor DeliveryUrl is
        // unreachable; the default track is preselected instead.
        let source = json!({"MediaStreams": [
            {"Type": "Subtitle", "IsExternal": true,
             "IsForced": true, "Title": "English forced"},
            {"Type": "Subtitle", "Index": 3,
             "IsDefault": true, "Title": "English"},
        ]});
        let d = source_defaults(&cfg, &source);
        assert_eq!(field(&d, "subtitle").as_i64(), Some(3));
        // DeliveryUrl-only forced (synthetic index after
        // normalization) likewise does not preselect when
        // priority missed it: auto playback would not load it.
        let mut item = json!({"MediaSources": [{"Id": "s1",
            "MediaStreams": [
            {"Type": "Subtitle", "IsExternal": true,
             "IsForced": true, "Codec": "ass",
             "Title": "English forced",
             "DeliveryUrl": "/Videos/1/abc/Subtitles/2/Stream.ass"},
            {"Type": "Subtitle", "Index": 3,
             "IsDefault": true, "Title": "English"},
        ]}]});
        normalize_detail_subtitle_indexes(&mut item);
        let Some(source) = item.pointer("/MediaSources/0") else {
            panic!("normalized item lost its source");
        };
        let d = source_defaults(&cfg, source);
        assert_eq!(field(&d, "subtitle").as_i64(), Some(3));
    }

    #[test]
    fn hide_from_resume_request_matches_tsukimi() {
        let (path, params) = hide_from_resume_request("user1", "item2");
        assert_eq!(path, "Users/user1/Items/item2/HideFromResume");
        assert_eq!(params, vec![("Hide".to_string(), "true".to_string())]);
        // Injection-shaped ids never reach the path.
        assert!(valid_id(Some(&json!("../PlayedItems"))).is_err());
        assert!(valid_id(Some(&json!("a/b"))).is_err());
        assert!(valid_id(Some(&json!(""))).is_err());
    }

    #[test]
    fn media_source_id_accepts_emby_prefixed_id() {
        // Detail-page play pins the version select's value,
        // which on Emby is "mediasource_<item id>"; rejecting
        // the underscore made every detail play fail while
        // context-menu play (no pin) worked.
        assert_eq!(
            parse_media_source_id(
                &json!({"media_source_id": "mediasource_285908"})
            )
            .unwrap()
            .as_deref(),
            Some("mediasource_285908")
        );
        // No pin keeps its old meaning.
        for body in [
            json!({}),
            json!({"media_source_id": null}),
            json!({"media_source_id": ""}),
        ] {
            assert_eq!(parse_media_source_id(&body).unwrap(), None);
        }
        // A numeric pin is accepted like item_id; other
        // non-string shapes are rejected instead of silently
        // playing the default version.
        assert_eq!(
            parse_media_source_id(&json!({"media_source_id": 285908}))
                .unwrap()
                .as_deref(),
            Some("285908")
        );
        for body in [
            json!({"media_source_id": true}),
            json!({"media_source_id": {}}),
            json!({"media_source_id": []}),
        ] {
            assert!(parse_media_source_id(&body).is_err());
        }
        // Injection shapes still rejected, named for what
        // they are instead of blaming the item id.
        let err = parse_media_source_id(&json!({"media_source_id": "a/b"}))
            .unwrap_err();
        assert_eq!(err.message, "媒体源 id 不对");
        assert_eq!(err.status, 400);
        // A pin resolves against the item's current sources,
        // in source-id or item-id form; a pin naming a source
        // that is gone is stale (dropped). No usable source
        // list is not evidence of staleness: the pin stands
        // and PlaybackInfo judges.
        let main = json!({"MediaSources": [
            {"Id": "mediasource_285908", "ItemId": "285908"},
        ]});
        assert_eq!(
            resolve_pinned_source(&main, "mediasource_285908"),
            PinResolution::Resolved("mediasource_285908".into())
        );
        assert_eq!(
            resolve_pinned_source(&main, "285908"),
            PinResolution::Resolved("mediasource_285908".into())
        );
        assert_eq!(
            resolve_pinned_source(&main, "mediasource_111"),
            PinResolution::Stale
        );
        for main in [
            json!({}),
            json!({"MediaSources": null}),
            json!({"MediaSources": []}),
            json!({"MediaSources": [{"ItemId": "285908"}]}),
        ] {
            assert_eq!(
                resolve_pinned_source(&main, "mediasource_285908"),
                PinResolution::Unknown
            );
        }
        // Ambiguous duplicates are stale on either field,
        // mirroring resolve_playing_source: the pin drops
        // instead of picking the first listed source.
        let dup_item = json!({"MediaSources": [
            {"Id": "mediasource_1", "ItemId": "9"},
            {"Id": "mediasource_2", "ItemId": "9"},
        ]});
        assert_eq!(resolve_pinned_source(&dup_item, "9"), PinResolution::Stale);
        assert_eq!(
            resolve_pinned_source(&dup_item, "mediasource_2"),
            PinResolution::Resolved("mediasource_2".into())
        );
        let dup_id = json!({"MediaSources": [
            {"Id": "mediasource_9", "ItemId": "1"},
            {"Id": "mediasource_9", "ItemId": "2"},
        ]});
        assert_eq!(
            resolve_pinned_source(&dup_id, "mediasource_9"),
            PinResolution::Stale
        );
    }

    #[test]
    fn default_pin_upgrade_follows_current_preference() {
        let cfg = LocalCfg {
            version_prefer: vec!["LoliHouse".into()],
            ..LocalCfg::default()
        };
        // The chase-new case: the detail cache preselected
        // the web-dl, the preferred encode landed later.
        // The untouched preselection gives way to it.
        let main = json!({"MediaSources": [
            {"Id": "mediasource_1", "ItemId": "1",
             "Path": "/a/[WebDL] ep11.mkv"},
            {"Id": "mediasource_2", "ItemId": "2",
             "Path": "/a/[LoliHouse] ep11.mkv"},
        ]});
        assert_eq!(
            default_pin_upgrade(&cfg, &main, "mediasource_1"),
            Some(Some("mediasource_2".into()))
        );
        // Already the preferred version: keep the pin (and
        // with it the preselected track indexes).
        assert_eq!(default_pin_upgrade(&cfg, &main, "mediasource_2"), None);
        // No preference configured: the first current
        // source is the default, same as an unpinned play,
        // so a preselection naming a later source gives
        // way to it — and the first source itself stands.
        let plain = LocalCfg::default();
        assert_eq!(
            default_pin_upgrade(&plain, &main, "mediasource_2"),
            Some(Some("mediasource_1".into()))
        );
        assert_eq!(default_pin_upgrade(&plain, &main, "mediasource_1"), None);
        // Preferred source without a unique Id to pin:
        // drop the pin and let the downstream preference
        // pick, instead of guessing between duplicates.
        let no_id = json!({"MediaSources": [
            {"Id": "mediasource_1", "Path": "/a/[WebDL] ep11.mkv"},
            {"Path": "/a/[LoliHouse] ep11.mkv"},
        ]});
        assert_eq!(
            default_pin_upgrade(&cfg, &no_id, "mediasource_1"),
            Some(None)
        );
        let dup_id = json!({"MediaSources": [
            {"Id": "mediasource_1", "Path": "/a/[WebDL] ep11.mkv"},
            {"Id": "mediasource_9", "Path": "/a/[LoliHouse] ep11.mkv"},
            {"Id": "mediasource_9", "Path": "/b/[LoliHouse] ep11.mkv"},
        ]});
        assert_eq!(
            default_pin_upgrade(&cfg, &dup_id, "mediasource_1"),
            Some(None)
        );
        // No usable source list: nothing to judge by, the
        // preselection stands (resolve_pinned_source calls
        // this Unknown and never reaches the upgrade).
        for main in [
            json!({}),
            json!({"MediaSources": null}),
            json!({"MediaSources": []}),
        ] {
            assert_eq!(default_pin_upgrade(&cfg, &main, "mediasource_1"), None);
        }
    }

    #[test]
    fn scrub_resume_data_removes_only_the_item() {
        let mut data = json!({"Items": [
            {"Id": "a"}, {"Id": "b"}, {"Id": "c"}], "TotalRecordCount": 3});
        assert!(scrub_resume_data(&mut data, "b"));
        assert_eq!(field(&data, "Items"), &json!([{"Id": "a"}, {"Id": "c"}]));
        assert_eq!(field(&data, "TotalRecordCount").as_i64(), Some(2));
        // Already gone: no change, caller leaves the file alone.
        assert!(!scrub_resume_data(&mut data, "b"));
        let mut bare = json!([{"Id": "x"}, {"Id": "y"}]);
        assert!(scrub_resume_data(&mut bare, "x"));
        assert_eq!(bare, json!([{"Id": "y"}]));
        let mut other = json!({"nope": true});
        assert!(!scrub_resume_data(&mut other, "x"));
    }

    #[test]
    fn status_error_distinguishes_403_from_401() {
        assert!(status_error(200).is_none());
        assert!(status_error(204).is_none());
        assert_eq!(status_error(401).unwrap().status, 401);
        // 403 must not become 401: no relogin retry, no login
        // panel on the page.
        assert_eq!(status_error(403).unwrap().status, 403);
        assert_eq!(status_error(500).unwrap().status, 502);
    }

    #[test]
    fn force_param_only_exact_one() {
        let q = |v: Option<&str>| {
            let mut m = HashMap::new();
            if let Some(v) = v {
                m.insert("force".to_string(), v.to_string());
            }
            m
        };
        assert!(force_param(&q(Some("1"))));
        assert!(!force_param(&q(None)));
        assert!(!force_param(&q(Some("0"))));
        assert!(!force_param(&q(Some("true"))));
        assert!(!force_param(&q(Some(""))));
    }

    #[test]
    fn resume_serve_cache_modes() {
        use ResumeFetch::*;
        let ttl = 7.0 * 86400.0;
        // Cached: TTL window only.
        assert!(resume_serve_cache(Cached, Some(3600.0), ttl, None, 0.0));
        assert!(!resume_serve_cache(Cached, Some(ttl), ttl, None, 0.0));
        assert!(!resume_serve_cache(Cached, None, ttl, None, 0.0));
        assert!(!resume_serve_cache(Cached, Some(-1.0), ttl, None, 0.0));
        // Home: only the coalesce window, however fresh the TTL.
        assert!(resume_serve_cache(Home, Some(9.0), ttl, None, 0.0));
        assert!(!resume_serve_cache(Home, Some(10.0), ttl, None, 0.0));
        assert!(!resume_serve_cache(Home, Some(3600.0), ttl, None, 0.0));
        // Background: coalesce window AND the last fetch must
        // have started at/after the triggering event; a fetch
        // already in flight before it may carry pre-event data.
        assert!(resume_serve_cache(
            Background,
            Some(1.0),
            ttl,
            Some(100.0),
            100.0
        ));
        assert!(!resume_serve_cache(
            Background,
            Some(1.0),
            ttl,
            Some(99.0),
            100.0
        ));
        assert!(!resume_serve_cache(Background, Some(1.0), ttl, None, 0.0));
        assert!(!resume_serve_cache(
            Background,
            Some(60.0),
            ttl,
            Some(100.0),
            100.0
        ));
        // Caching disabled: never serve, any mode.
        for mode in [Cached, Home, Background] {
            assert!(!resume_serve_cache(mode, Some(0.0), 0.0, Some(1.0), 0.0));
        }
    }

    #[test]
    fn bump_resume_version_withholds_on_intermediate_bump() {
        // No intermediate bump: adoptable new version.
        let v = AtomicU64::new(41);
        assert_eq!(bump_resume_version(&v, 41), Some(42));
        assert_eq!(v.load(Ordering::Acquire), 42);
        // A hide/background bump landed during the fetch: still
        // bump for other tabs, but withhold the value so the
        // requesting tab's baseline stays behind and its poll
        // redraws instead of swallowing that change.
        let v = AtomicU64::new(43);
        assert_eq!(bump_resume_version(&v, 41), None);
        assert_eq!(v.load(Ordering::Acquire), 44);
    }

    #[test]
    fn payload_source_states() {
        assert!(!PayloadSource::Cache.is_from_network());
        assert!(!PayloadSource::Cache.authoritative());
        assert!(!PayloadSource::Cache.attempted_network());
        assert!(PayloadSource::Network.is_from_network());
        assert!(PayloadSource::Network.authoritative());
        assert!(PayloadSource::Network.attempted_network());
        // Coalesced: authoritative fresh data shared from a
        // concurrent attempt, but this caller did not fetch
        // it, so no resume_version bump; the page still skips
        // its second phase.
        assert!(!PayloadSource::Coalesced.is_from_network());
        assert!(PayloadSource::Coalesced.authoritative());
        assert!(PayloadSource::Coalesced.attempted_network());
        // Stale fallback attempted the network but must not be
        // treated as authoritative fresh data.
        assert!(!PayloadSource::StaleFallback.is_from_network());
        assert!(!PayloadSource::StaleFallback.authoritative());
        assert!(PayloadSource::StaleFallback.attempted_network());
    }

    #[test]
    fn resume_attempt_reusable_modes_and_window() {
        use ResumeFetch::*;
        let file = PathBuf::from("/cache/a_resume_x.json");
        let other = PathBuf::from("/cache/b_resume_x.json");
        let attempt = |outcome| ResumeAttempt {
            file: file.clone(),
            started: 100.0,
            finished: 130.0,
            outcome,
        };
        // All three outcomes coalesce for Home/Cached inside
        // the window measured from finish (a slow fetch still
        // merges the requests that piled up behind it).
        for outcome in [
            ResumeOutcome::Fresh(json!({"Items": []})),
            ResumeOutcome::Stale(json!({"Items": []})),
            ResumeOutcome::Failed {
                status: 502,
                message: "down".into(),
            },
        ] {
            let a = attempt(outcome);
            for mode in [Home, Cached] {
                assert!(resume_attempt_reusable(&a, &file, mode, 0.0, 130.0));
                assert!(resume_attempt_reusable(&a, &file, mode, 0.0, 139.9));
                // Window boundary: exactly 10 s after finish
                // is out, as is a finish in the future (clock
                // skew must not extend the negative cache).
                assert!(!resume_attempt_reusable(&a, &file, mode, 0.0, 140.0));
                assert!(!resume_attempt_reusable(&a, &file, mode, 0.0, 129.0));
            }
            // Different cache file (server/user/limit): never
            // covers, however fresh.
            assert!(!resume_attempt_reusable(&a, &other, Home, 0.0, 131.0));
            // Background: only an attempt that started at or
            // after the triggering event may substitute,
            // whatever its outcome; a pre-event attempt must
            // not satisfy the post-event refresh.
            assert!(resume_attempt_reusable(
                &a, &file, Background, 100.0, 131.0
            ));
            assert!(resume_attempt_reusable(
                &a, &file, Background, 99.0, 131.0
            ));
            assert!(!resume_attempt_reusable(
                &a, &file, Background, 100.1, 131.0
            ));
        }
        // api_days=0 equivalence: the disk cache can never
        // serve (ttl 0), so the attempt record is the only
        // coalescing there is — and it still applies.
        assert!(!resume_serve_cache(Home, Some(0.0), 0.0, Some(100.0), 0.0));
        let a = attempt(ResumeOutcome::Fresh(json!({"Items": []})));
        assert!(resume_attempt_reusable(&a, &file, Home, 0.0, 131.0));
    }

    #[test]
    fn search_history_keeps_latest_ten_shared() {
        let (client, dir) = test_client("search-history");
        // Newest first, trimmed, one shared list.
        client.store.record_search("  JOJO ").unwrap();
        client.store.record_search("冰之城墙").unwrap();
        assert_eq!(client.store.search_history().0, ["冰之城墙", "JOJO"]);
        // Re-searching moves the entry to the front instead
        // of duplicating it; case variants are one entry and
        // the newest casing wins.
        client.store.record_search("jojo").unwrap();
        assert_eq!(client.store.search_history().0, ["jojo", "冰之城墙"]);
        // Empty and overlong terms search fine but record
        // nothing (never a truncated entry).
        client.store.record_search("   ").unwrap();
        client
            .store
            .record_search(&"长".repeat(SEARCH_HISTORY_TERM_MAX_CHARS + 1))
            .unwrap();
        assert_eq!(client.store.search_history().0, ["jojo", "冰之城墙"]);
        // Only the latest ten survive.
        for i in 0..12 {
            client.store.record_search(&format!("term{i}")).unwrap();
        }
        let (history, rev) = client.store.search_history();
        assert_eq!(history.len(), SEARCH_HISTORY_LIMIT);
        assert_eq!(at(&history, 0), "term11");
        assert_eq!(at(&history, 9), "term2");
        // Persisted with the session, not per browser: a
        // fresh store over the same directory reads it back,
        // and public_state carries it to the page.
        let reopened = SessionStore::new(&dir);
        assert_eq!(reopened.search_history(), (history.clone(), rev));
        assert_eq!(
            field(&reopened.public_state(), "search_history"),
            &json!(history)
        );
        assert_eq!(
            field(&reopened.public_state(), "search_history_rev"),
            &json!(rev)
        );
        // Revision only moves forward: record and clear both
        // bump it, a no-op record does not.
        let (_, rev2) = reopened.record_search("新词").unwrap();
        assert_eq!(rev2, rev + 1);
        let (_, rev3) = reopened.record_search("  ").unwrap();
        assert_eq!(rev3, rev2);
        // A hand-edited file is normalised on read: blanks,
        // non-strings, duplicates and overflow never surface.
        reopened.with(|d| {
            d.as_object_mut().unwrap().insert(
                "search_history".into(),
                json!([" A ", "", 3, "a", "B"]),
            );
        });
        assert_eq!(reopened.search_history().0, ["A", "B"]);
        // Clear empties it for both search boxes at once,
        // and the revision keeps climbing past the clear.
        let (cleared, rev4) = reopened.clear_search_history().unwrap();
        assert!(cleared.is_empty());
        assert_eq!(rev4, rev3 + 1);
        assert_eq!(
            SessionStore::new(&dir).search_history(),
            (Vec::<String>::new(), rev4)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_history_save_seq_rejects_late_arrival() {
        let (client, dir) = test_client("search-history-seq");
        let store = &client.store;
        store
            .save_search_history(
                Some("tab1"),
                Some(2),
                Some(100),
                false,
                "newer",
            )
            .unwrap();
        // A timed-out earlier save landing late is dropped,
        // not applied over its successor.
        let (history, _) = store
            .save_search_history(
                Some("tab1"),
                Some(1),
                Some(50),
                false,
                "older",
            )
            .unwrap();
        assert_eq!(history, ["newer"]);
        // Another page load has its own sequence.
        store
            .save_search_history(
                Some("tab2"),
                Some(1),
                Some(150),
                false,
                "other",
            )
            .unwrap();
        // An unsequenced save (no shipped page sends one)
        // is dropped, not applied around the gates.
        let (history, _) = store
            .save_search_history(None, None, None, true, "")
            .unwrap();
        assert_eq!(history, ["other", "newer"]);
        store
            .save_search_history(Some("tab2"), Some(2), Some(160), true, "")
            .unwrap();
        assert!(store.search_history().0.is_empty());
        // Cross-tab order: tab B clears at ts 2000, then
        // tab A's delayed save from ts 1000 must not
        // resurrect the cleared history, however fresh
        // A's per-tab sequence is.
        store
            .save_search_history(Some("tabB"), Some(1), Some(2000), true, "")
            .unwrap();
        let (history, _) = store
            .save_search_history(
                Some("tabA"),
                Some(9),
                Some(1000),
                false,
                "stale",
            )
            .unwrap();
        assert!(history.is_empty());
        // A genuinely later operation still applies.
        let (history, _) = store
            .save_search_history(
                Some("tabA"),
                Some(10),
                Some(3000),
                false,
                "fresh",
            )
            .unwrap();
        assert_eq!(history, ["fresh"]);
        // A far-future timestamp cannot poison the gate:
        // the save is dropped, later normal saves land.
        let (history, _) = store
            .save_search_history(
                Some("tabC"),
                Some(1),
                Some(u64::MAX),
                false,
                "future",
            )
            .unwrap();
        assert_eq!(history, ["fresh"]);
        // A sequenced save without ts (page from before ts
        // existed, still open across the upgrade) must not
        // bypass cross-tab ordering either.
        let (history, _) = store
            .save_search_history(Some("tabOld"), Some(9), None, false, "no-ts")
            .unwrap();
        assert_eq!(history, ["fresh"]);
        // Half a protocol (client without seq or the
        // reverse) is dropped, not applied unsequenced.
        for (client, seq) in [(Some("tabHalf"), None), (None, Some(1))] {
            let (history, _) = store
                .save_search_history(client, seq, Some(3500), false, "half")
                .unwrap();
            assert_eq!(history, ["fresh"]);
        }
        let (history, _) = store
            .save_search_history(
                Some("tabA"),
                Some(11),
                Some(4000),
                false,
                "after",
            )
            .unwrap();
        assert_eq!(history, ["after", "fresh"]);
        // Eviction drops only the least recently used tab:
        // after 129 more tabs the first is forgotten, the
        // recent ones stay gated.
        for i in 0..129 {
            store
                .save_search_history(
                    Some(&format!("tab{i}")),
                    Some(5),
                    Some(5000),
                    false,
                    "x",
                )
                .unwrap();
        }
        let (history, _) = store
            .save_search_history(
                Some("tab128"),
                Some(1),
                Some(6000),
                false,
                "late",
            )
            .unwrap();
        assert!(!history.contains(&"late".to_owned()));
        let (history, _) = store
            .save_search_history(
                Some("tab0"),
                Some(1),
                Some(7000),
                false,
                "evicted",
            )
            .unwrap();
        assert_eq!(at(&history, 0), "evicted");
        // A reopened store is a new epoch, so open tabs reset
        // their revision gate instead of discarding replies.
        assert_ne!(SessionStore::new(&dir).epoch, store.epoch);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_save_failure_rolls_back_memory() {
        // Disk write failure must not leave memory claiming
        // a change state/version would serve until restart.
        let (client, dir) = test_client("save-rollback");
        client.store.record_search("JOJO").unwrap();
        let before = client.store.search_history();
        // Make the rename target a directory: save_locked's
        // tmp+rename now fails.
        let session = dir.join(SESSION_FILENAME);
        std::fs::remove_file(&session).unwrap();
        std::fs::create_dir(&session).unwrap();
        assert!(client.store.record_search("冰之城墙").is_err());
        assert_eq!(client.store.search_history(), before);
        assert!(client.store.clear_search_history().is_err());
        assert_eq!(client.store.search_history(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Non-regular-file closure: a FIFO session file starts
    /// empty promptly instead of wedging startup in a blocking
    /// open. Thread + timeout so a regression fails instead of
    /// hanging the suite.
    #[cfg(unix)]
    #[test]
    fn session_store_fifo_file_starts_empty_without_blocking() {
        let dir = std::env::temp_dir().join(format!(
            "pplayer-local-test-session-fifo-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let session = dir.join(SESSION_FILENAME);
        let status = std::process::Command::new("mkfifo")
            .arg(&session)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo {}", session.display());
        let thread_dir = dir.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(SessionStore::new(&thread_dir));
        });
        let store = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("SessionStore::new blocked on FIFO (regression?)");
        let state = store.public_state();
        assert_eq!(field(&state, "servers"), &json!([]));
        assert_eq!(field(&state, "server"), &Value::Null);
        assert!(!store.device_id().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn page_search_history_wired_to_both_boxes() {
        // One shared list for both boxes: same limit/cap as
        // the backend, both boxes attached, and recording
        // only from the two dispatch paths (definition plus
        // exactly two call sites -- Back/Forward replay and
        // the no-server-picked aggregate path must not
        // record).
        assert!(PAGE_HTML.contains(&format!(
            "const SEARCH_HISTORY_LIMIT = {SEARCH_HISTORY_LIMIT};"
        )));
        assert!(PAGE_HTML.contains(&format!(
            "const SEARCH_HISTORY_TERM_MAX_CHARS = \
             {SEARCH_HISTORY_TERM_MAX_CHARS};"
        )));
        assert!(PAGE_HTML.contains(
            "attachSearchHistory($(\"aggregateInput\"), \
             doAggregateSearch);"
        ));
        assert!(
            PAGE_HTML
                .contains("attachSearchHistory($(\"searchInput\"), doSearch);")
        );
        assert_eq!(PAGE_HTML.matches("recordSearch(term)").count(), 3);
        // Markup wiring: aria-controls must name the static
        // listbox ids, or the dropdown silently never opens.
        for needle in [
            "aria-controls=\"aggregateHistoryList\"",
            "aria-controls=\"searchHistoryList\"",
            "id=\"aggregateHistoryList\" role=\"listbox\"",
            "id=\"searchHistoryList\" role=\"listbox\"",
        ] {
            assert!(PAGE_HTML.contains(needle), "{needle}");
        }
        assert!(PAGE_HTML.contains("最近搜索"));
        // Detail subtitle preselect must accept synthetic
        // DeliveryUrl-only indexes, or the priority winner
        // shows as 自动 despite the backend label.
        assert!(PAGE_HTML.contains("def.subtitle <= -1000"));
        // The picked synthetic track's DeliveryUrl rides
        // along as its stable identity.
        assert!(PAGE_HTML.contains("data-delivery-url"));
        assert!(PAGE_HTML.contains("subtitle_delivery_url"));
        assert!(PAGE_HTML.contains("全部清除"));
        assert!(PAGE_HTML.contains("autocomplete=\"off\""));
    }

    #[test]
    fn page_list_page_limit_is_36() {
        // Category pages and single-server search load 36
        // posters per page (home library rows render 24 of
        // the same first page, so the limit must stay >= 24).
        // Pin the value so a merge cannot silently restore
        // the old 60.
        assert!(PAGE_HTML.contains("const LIST_PAGE_LIMIT = 36;"));
        assert!(PAGE_HTML.contains("limit: LIST_PAGE_LIMIT"));
    }

    #[test]
    fn page_zoom_scales_from_90_percent_baseline() {
        // The page bakes in the 90% size at 1920x1080 instead
        // of relying on a per-site browser zoom, and scales
        // that zoom up on larger viewports so the layout
        // density (column count) stays at the 1080p design
        // while posters/text grow to fill. Viewport units
        // and the context menu's fixed offsets do not scale
        // with zoom, so they divide by --page-zoom; pin the
        // formula, its pre-stylesheet first application, the
        // resize re-application and both compensation halves
        // so none is dropped alone.
        assert!(PAGE_HTML.contains("--page-zoom:.9;"));
        assert!(PAGE_HTML.contains("html { zoom:var(--page-zoom); }"));
        assert!(PAGE_HTML.contains("calc(100dvh/var(--page-zoom))"));
        assert!(PAGE_HTML.contains("menu.offsetWidth * PAGE_ZOOM"));
        assert!(PAGE_HTML.contains("function applyPageZoom()"));
        // Whitespace-insensitive pins for the multi-token
        // wiring, so reformatting page.html does not break
        // this test while dropping a piece still does.
        // Also drop "window." so bare-global and window.*
        // spellings of the same wiring both match.
        let squashed: String = PAGE_HTML
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .replace("window.", "");
        let contains_code = |needle: &str| {
            squashed.contains(
                &needle
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect::<String>(),
            )
        };
        assert!(contains_code(
            "Math.min(innerWidth / 1920, innerHeight / 1080)"
        ));
        assert!(contains_code("CSS.supports(\"zoom\", \".9\")"));
        // The resize handler must re-apply the zoom and only
        // take the formula value where CSS zoom is supported
        // (else PAGE_ZOOM desyncs from the unscaled layout).
        // It must coalesce resize events into one apply per
        // animation frame, not write --page-zoom per event.
        // Locate the handler by content, not by exact text.
        // Take chars, not bytes: a fixed byte window could
        // land inside a multi-byte character if a non-ASCII
        // comment is ever added near the handler, panicking
        // instead of failing the assertion.
        let handler = PAGE_HTML
            .match_indices("addEventListener(\"resize\"")
            .map(|(i, _)| PAGE_HTML[i..].chars().take(400).collect::<String>())
            .find(|w| w.contains("applyPageZoom()"))
            .expect("resize handler re-applying page zoom");
        let handler: String =
            handler.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(handler.contains("PAGE_ZOOM_SUPPORTED"));
        assert!(handler.contains("PAGE_ZOOM="));
        assert!(handler.contains("requestAnimationFrame("));
        // The zoom script must define and apply the zoom
        // before the stylesheet so the first paint is not
        // at the .9 fallback.
        let zoom_def = PAGE_HTML.find("function applyPageZoom()").unwrap();
        let zoom_call = PAGE_HTML.find("applyPageZoom();").unwrap();
        let style = PAGE_HTML.find("<style>").unwrap();
        assert!(zoom_def < zoom_call && zoom_call < style);
        // Media queries cannot use var() and compare against
        // the unzoomed window width, so the breakpoints
        // multiply by the literal .9. That stays exact while
        // the zoom is .9, and the zoom only exceeds .9 when
        // both dimensions exceed 1920x1080, where the layout
        // is at least 1920/.9 wide and no narrow breakpoint
        // can match; pin all four so changing the baseline
        // zoom without re-checking a breakpoint fails here.
        for bp in [1240, 1080, 1024, 760] {
            assert!(
                PAGE_HTML
                    .contains(&format!("@media (max-width:calc({bp}px*.9))")),
                "breakpoint {bp} missing zoom compensation"
            );
        }
        // Skeleton counts fill the measured content width
        // instead of a fixed 9/3/18/10 that stops short on
        // wide windows.
        assert!(PAGE_HTML.contains("rowSkeletonCount(177, 24)"));
        assert!(PAGE_HTML.contains("rowSkeletonCount(267, 24)"));
        assert!(PAGE_HTML.contains("gridSkeletonCount()"));
        assert!(!PAGE_HTML.contains("skeletonCards(9)"));
    }

    #[test]
    fn page_home_latest_decoupled_from_resume() {
        // The resume paint and the second phase must not wait
        // on latest: no joint Promise.all over the two, the
        // latest fill is fire-and-forget started before the
        // resume await, and the second phase skips requesting
        // latest again (skipLatest), reusing the section node
        // the first phase's fetch fills.
        assert!(!PAGE_HTML.contains("const [resume, latest]"));
        assert!(PAGE_HTML.contains("skipLatest: true"));
        assert!(PAGE_HTML.contains("opts.skipLatest ? null"));
        assert!(PAGE_HTML.contains("data-latest-row"));
        let fill = PAGE_HTML.find("finishLatest().catch").unwrap();
        let resume_await = PAGE_HTML.find("const resume = await api(").unwrap();
        assert!(fill < resume_await);
        // The second phase passes both skips at its call site
        // (not just somewhere in the file), library rows are
        // gated the same way, and the latest fill only runs
        // when a latest request was actually started.
        let phase2 = PAGE_HTML.find("const second = await renderHome").unwrap();
        let phase2_call = PAGE_HTML.get(phase2..phase2 + 200).unwrap();
        assert!(phase2_call.contains("skipLib: true"));
        assert!(phase2_call.contains("skipLatest: true"));
        assert!(PAGE_HTML.contains("opts.skipLib ? Promise.resolve([])"));
        assert!(PAGE_HTML.contains("if (latestRequest) finishLatest()"));
    }

    #[test]
    fn page_detail_marks_untouched_version_preselection() {
        // The detail play body distinguishes the cached
        // preselection from a hand-picked version, so the
        // backend may upgrade only the former to a newer
        // preferred release. The mark is set from the
        // picker's change event; the preselection itself
        // assigns .value, which fires no change.
        assert!(
            PAGE_HTML.contains("media_source_is_default: !!sourceIsDefault")
        );
        assert!(PAGE_HTML.contains("let versionTouched = false;"));
        assert!(PAGE_HTML.contains("versionTouched = true;"));
        assert!(PAGE_HTML.contains(
            "sourceDefault: !!$(\"versionSelect\") && !versionTouched"
        ));
        assert_eq!(PAGE_HTML.matches("c.sourceDefault").count(), 2);
    }

    #[test]
    fn page_series_play_uses_nextup_resume() {
        // Series context menu and the detail page play via
        // NextUp resume (Emby/Tsukimi semantics); no
        // first-episode resolution and no resume-row exception
        // remain. The detail 播放剧集 button is built before
        // 标记为已看.
        assert!(PAGE_HTML.contains("nextup?series_id="));
        // Bound to the next-up call, not any "&force=1" in
        // the page (the resume row sends one too).
        assert!(PAGE_HTML.contains("encodeURIComponent(id) + \"&force=1\""));
        assert!(PAGE_HTML.contains("playSeries(item.Id)"));
        assert!(!PAGE_HTML.contains("playSeriesFromStart"));
        assert!(!PAGE_HTML.contains("playSeriesResume"));
        // Season 0 (specials) still ranks after regular
        // seasons for the detail page's default season tab,
        // repeat clicks merge, a mid-resolution server switch
        // aborts, and the click toasts immediately (series
        // entry, revival re-click and play() all toast the
        // same text). The logic itself is exercised by
        // scripts/test-series-play.js.
        assert!(PAGE_HTML.contains("n === 0 ? [1, 0] : [0, n]"));
        assert!(PAGE_HTML.contains("beginSeriesPlay(id)"));
        // Revival only on the same server; after a switch a
        // re-click starts a fresh chain instead.
        assert!(PAGE_HTML.contains("running.server === server"));
        // No next-up while already on that series' detail
        // page stays put instead of reloading it.
        assert!(PAGE_HTML.contains("String(currentDetailId) === String(id)"));
        assert!(PAGE_HTML.contains("没有下一集，请选一集播放"));
        assert!(PAGE_HTML.contains("服务器已切换，请重试"));
        assert_eq!(PAGE_HTML.matches("toast(\"正在启动 mpv…\")").count(), 3);
        // 播放剧集 labels: context menu and detail button;
        // resume posters say 继续播放 in the menu instead.
        // No hover play button on posters: left-click opens
        // the detail page, direct play is context-menu only.
        assert_eq!(PAGE_HTML.matches("播放剧集").count(), 2);
        assert!(!PAGE_HTML.contains("play-overlay"));
        // Posters stay keyboard-reachable as links to detail.
        assert!(PAGE_HTML.contains("role=\"link\" tabindex=\"0\""));
        assert!(PAGE_HTML.contains("el.addEventListener(\"keydown\""));
        // Latest play intent wins: click-time registration
        // (playFromCard), series entry, revival and play()
        // each bump the counter exactly once.
        assert_eq!(PAGE_HTML.matches("++playIntent").count(), 4);
        let buttons = PAGE_HTML.find("const playButtons").unwrap();
        let tail = &PAGE_HTML[buttons..];
        let play_pos = tail.find("seriesPlayBtn").unwrap();
        let mark_pos = tail.find("${markBtn}").unwrap();
        assert!(play_pos < mark_pos && mark_pos < 500);
    }

    #[test]
    fn filter_hidden_resume_race_restored_and_stale() {
        let hidden = vec![("b".to_string(), 100.0, false)];
        // Hidden while the fetch was in flight: scrub even a
        // fresh network payload.
        let mut race = json!({"Items": [{"Id": "a"}, {"Id": "b"}],
            "TotalRecordCount": 2});
        let (scrubbed, restored) =
            filter_hidden_resume(&mut race, &hidden, 50.0, true);
        assert_eq!(scrubbed, ["b"]);
        assert!(restored.is_empty());
        assert_eq!(field(&race, "Items"), &json!([{"Id": "a"}]));
        assert_eq!(field(&race, "TotalRecordCount").as_i64(), Some(1));
        // Hidden before the fetch and a fresh server response
        // still lists it: resumed elsewhere, forget the hide.
        let mut back = json!({"Items": [{"Id": "b"}]});
        let (scrubbed, restored) =
            filter_hidden_resume(&mut back, &hidden, 200.0, true);
        assert!(scrubbed.is_empty());
        assert_eq!(restored, ["b"]);
        assert_eq!(field(&back, "Items"), &json!([{"Id": "b"}]));
        // Same timing but payload from disk cache: the cache
        // may predate the hide, so scrub and keep remembering.
        let mut stale = json!({"Items": [{"Id": "b"}]});
        let (scrubbed, restored) =
            filter_hidden_resume(&mut stale, &hidden, 200.0, false);
        assert_eq!(scrubbed, ["b"]);
        assert!(restored.is_empty());
        assert_eq!(field(&stale, "Items"), &json!([]));
    }

    fn test_client(tag: &str) -> (LocalClient, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "pplayer-local-test-{tag}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (LocalClient::new(&dir), dir)
    }

    #[test]
    fn nextup_drop_removes_only_target_series() {
        // Params pinned literally: the delete-side recomputation
        // must match what next_up() writes, Fields included.
        assert_eq!(
            nextup_params("u1", "s1"),
            vec![
                ("UserId".to_string(), "u1".to_string()),
                ("SeriesId".to_string(), "s1".to_string()),
                (
                    "Fields".to_string(),
                    "MediaSources,Path,ProviderIds,Overview,RunTimeTicks,AlternateMediaSources,Chapters"
                        .to_string()
                ),
                ("Limit".to_string(), "1".to_string()),
                ("LegacyNextUp".to_string(), "true".to_string()),
            ]
        );
        let (client, dir) = test_client("nextup");
        let entry = json!({"user_id": "u1"});
        let f1 = client.nextup_cache_file("https://a", &entry, "s1");
        let f2 = client.nextup_cache_file("https://a", &entry, "s2");
        assert_ne!(f1, f2);
        // The write side (next_up) computes the same file.
        assert_eq!(
            f1,
            client.cache_file(
                "https://a",
                &entry,
                "nextup",
                "Shows/NextUp",
                &nextup_params("u1", "s1")
            )
        );
        std::fs::create_dir_all(f1.parent().unwrap()).unwrap();
        std::fs::write(&f1, "{}").unwrap();
        std::fs::write(&f2, "{}").unwrap();
        client.drop_nextup_cache("https://a", &entry, "s1");
        assert!(!f1.exists());
        assert!(f2.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_write_target_uses_named_server() {
        let (client, dir) = test_client("resolve");
        client.store.put(
            "https://a",
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        client.store.put(
            "https://b",
            json!({"user_id": "ub", "token": "tb"}),
            false,
        );
        // Named server wins over the active one (multi-tab
        // switch cannot misdirect the write).
        let (server, entry) = client
            .resolve_write_target(&json!({"server": "https://b"}))
            .unwrap();
        assert_eq!(server, "https://b");
        assert_eq!(str_field(&entry, "user_id"), "ub");
        // No server named: active server.
        let (server, _) = client.resolve_write_target(&json!({})).unwrap();
        assert_eq!(server, "https://a");
        // Unknown server: rejected, never sent with some other
        // server's token. 404, not 401: the session is fine,
        // so the page must toast instead of dropping into the
        // login panel. No side effects either.
        let version = client.resume_version.load(Ordering::Acquire);
        let err = client
            .resolve_write_target(&json!({"server": "https://evil"}))
            .unwrap_err();
        assert_eq!(err.status, 404);
        assert_eq!(err.message, "该服务器已移除");
        assert_eq!(client.resume_version.load(Ordering::Acquire), version);
        assert!(client.hidden_resume.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn mark_writes_bind_named_server() {
        // mark_played/mark_favorite must execute on the
        // server the page named, not the active one: a switch
        // racing the click must not write a same-id item on
        // the other server. Two counting servers make the
        // destination observable.
        let (client, dir) = test_client("mark-bind");
        let (addr_a, count_a) = spawn_counting_server(200, "{}", 0);
        let (addr_b, count_b) = spawn_counting_server(200, "{}", 0);
        let server_a = format!("http://{addr_a}");
        let server_b = format!("http://{addr_b}");
        client.store.put(
            &server_a,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        client.store.put(
            &server_b,
            json!({"user_id": "ub", "token": "tb"}),
            false,
        );
        let http = HttpClient::new().expect("http client");
        client
            .mark_played(
                &http,
                &json!({"item_id": "x1", "played": true,
                        "server": server_b}),
            )
            .await
            .unwrap();
        client
            .mark_favorite(
                &http,
                &json!({"item_id": "x1", "favorite": true,
                        "server": server_b}),
            )
            .await
            .unwrap();
        assert_eq!(count_b.load(Ordering::Acquire), 2);
        assert_eq!(count_a.load(Ordering::Acquire), 0);
        // Unknown named server: rejected before any request,
        // never falls back to the active server.
        let err = client
            .mark_played(
                &http,
                &json!({"item_id": "x1", "played": true,
                        "server": "https://evil"}),
            )
            .await
            .unwrap_err();
        assert_eq!(err.status, 404);
        assert_eq!(count_a.load(Ordering::Acquire), 0);
        assert_eq!(count_b.load(Ordering::Acquire), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn detail_reads_bind_named_server() {
        // item/seasons/episodes must serve from the named
        // server, not the active one, and report it back:
        // the page records that identity and later marks
        // against it, so a cross-tab switch mid-flight must
        // not split content server from mark server.
        let (client, dir) = test_client("detail-bind");
        let (addr_a, count_a) = spawn_counting_server(200, "{}", 0);
        let (addr_b, count_b) = spawn_counting_server(200, "{}", 0);
        let server_a = format!("http://{addr_a}");
        let server_b = format!("http://{addr_b}");
        client.store.put(
            &server_a,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        client.store.put(
            &server_b,
            json!({"user_id": "ub", "token": "tb"}),
            false,
        );
        let http = HttpClient::new().expect("http client");
        // api_days=0: no disk cache to mask which server a
        // read actually hit.
        let cfg = LocalCfg {
            api_days: 0,
            ..Default::default()
        };
        let detail = client
            .item(&http, &cfg, Some("x1"), Some(&server_b))
            .await
            .unwrap();
        assert_eq!(str_field(&detail, "server"), server_b);
        let seasons = client
            .seasons(&http, &cfg, Some("x1"), false, Some(&server_b))
            .await
            .unwrap();
        assert_eq!(str_field(&seasons, "server"), server_b);
        let episodes = client
            .episodes(&http, &cfg, Some("x1"), None, false, Some(&server_b))
            .await
            .unwrap();
        assert_eq!(str_field(&episodes, "server"), server_b);
        assert_eq!(count_b.load(Ordering::Acquire), 3);
        assert_eq!(count_a.load(Ordering::Acquire), 0);
        // Unknown named server: rejected, never served by
        // the active server under the named identity.
        let err = client
            .item(&http, &cfg, Some("x1"), Some("https://evil"))
            .await
            .unwrap_err();
        assert_eq!(err.status, 404);
        assert_eq!(count_a.load(Ordering::Acquire), 0);
        assert_eq!(count_b.load(Ordering::Acquire), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn list_reads_bind_named_server() {
        // Plain lists carry no per-item _server, so the read
        // itself must bind the tab's named server and report
        // it back for poster stamping: another tab switching
        // the active server must not swap this tab's list
        // (or its later pages) to that server while posters
        // still claim the old identity.
        let (client, dir) = test_client("list-bind");
        let (addr_a, count_a) =
            spawn_counting_server(200, r#"{"Items":[{"Id":"e1"}]}"#, 0);
        let (addr_b, count_b) =
            spawn_counting_server(200, r#"{"Items":[{"Id":"e1"}]}"#, 0);
        let server_a = format!("http://{addr_a}");
        let server_b = format!("http://{addr_b}");
        client.store.put(
            &server_a,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        client.store.put(
            &server_b,
            json!({"user_id": "ub", "token": "tb"}),
            false,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 0,
            ..Default::default()
        };
        let views = client.views(&http, &cfg, Some(&server_b)).await.unwrap();
        assert_eq!(str_field(&views, "server"), server_b);
        let q: HashMap<String, String> =
            [("server".to_owned(), server_b.clone())]
                .into_iter()
                .collect();
        let items = client.items(&http, &cfg, &q).await.unwrap();
        assert_eq!(str_field(&items, "server"), server_b);
        let favorites = client
            .favorites(&http, &cfg, Some(&server_b))
            .await
            .unwrap();
        assert_eq!(str_field(&favorites, "server"), server_b);
        let latest = client
            .latest(&http, &cfg, None, None, Some(&server_b))
            .await
            .unwrap();
        assert_eq!(str_field(&latest, "server"), server_b);
        let (resume, _) = client
            .resume(&http, &cfg, None, ResumeFetch::Home, 0.0, Some(&server_b))
            .await
            .unwrap();
        assert_eq!(str_field(&resume, "server"), server_b);
        assert_eq!(resume.pointer("/items/0/_server"), Some(&json!(server_b)));
        assert_eq!(count_b.load(Ordering::Acquire), 5);
        assert_eq!(count_a.load(Ordering::Acquire), 0);
        let err = client
            .views(&http, &cfg, Some("https://evil"))
            .await
            .unwrap_err();
        assert_eq!(err.status, 404);
        assert_eq!(count_a.load(Ordering::Acquire), 0);
        assert_eq!(count_b.load(Ordering::Acquire), 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_version_gate_follows_active_server() {
        assert!(resume_bumps_version(
            PayloadSource::Network,
            Some("https://a"),
            Some("https://a")
        ));
        assert!(!resume_bumps_version(
            PayloadSource::Network,
            Some("https://b"),
            Some("https://a")
        ));
        assert!(!resume_bumps_version(
            PayloadSource::Network,
            Some("https://b"),
            None
        ));
        assert!(!resume_bumps_version(
            PayloadSource::Network,
            None,
            Some("https://a")
        ));
        for source in [
            PayloadSource::Cache,
            PayloadSource::Coalesced,
            PayloadSource::StaleFallback,
        ] {
            assert!(!resume_bumps_version(
                source,
                Some("https://a"),
                Some("https://a")
            ));
        }
    }

    #[test]
    fn mark_refresh_gate_follows_named_server() {
        // No server named (older page): historical behavior.
        assert!(mark_refreshes_resume(&json!({}), Some("https://a")));
        assert!(mark_refreshes_resume(
            &json!({"server": ""}),
            Some("https://a")
        ));
        // Named the active server: refresh its resume.
        assert!(mark_refreshes_resume(
            &json!({"server": "https://a"}),
            Some("https://a")
        ));
        // Named another server: its cache was already
        // dropped by the mark; do not spend a refresh
        // request on the active server.
        assert!(!mark_refreshes_resume(
            &json!({"server": "https://b"}),
            Some("https://a")
        ));
        assert!(!mark_refreshes_resume(
            &json!({"server": "https://b"}),
            None
        ));
    }

    #[test]
    fn finish_hide_bumps_resume_version() {
        let (client, dir) = test_client("finish-hide");
        let entry = json!({"user_id": "ua", "token": "ta"});
        // Seeded from the start epoch, not 0, so a tab left
        // open across a backend restart cannot see the counter
        // climb back to the value it already holds.
        let v0 = client.resume_version.load(Ordering::Acquire);
        assert!(v0 > 1_600_000_000 && v0 <= now_epoch() as u64);
        client.finish_hide("https://a", &entry, "item1", None);
        // Other tabs poll this version and redraw from the
        // scrubbed cache; without the bump they keep showing
        // the hidden card until a manual refresh.
        assert_eq!(client.resume_version.load(Ordering::Acquire), v0 + 1);
        client.finish_hide("https://a", &entry, "item2", Some("s1"));
        assert_eq!(client.resume_version.load(Ordering::Acquire), v0 + 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The exact cache file resume() computes for limit 24,
    /// so a preset attempt record keys to it.
    fn resume_attempt_file(
        client: &LocalClient,
        server: &str,
        entry: &Value,
    ) -> PathBuf {
        let uid = str_field(entry, "user_id");
        client.cache_file(
            server,
            entry,
            "resume",
            &format!("Users/{uid}/Items/Resume"),
            &p(&[
                ("Limit", "24"),
                ("Fields", ITEM_FIELDS),
                ("MediaTypes", "Video"),
                ("EnableImageTypes", "Primary,Backdrop,Thumb"),
            ]),
        )
    }

    fn preset_resume_attempt(
        client: &LocalClient,
        file: &Path,
        started: f64,
        outcome: ResumeOutcome,
    ) {
        client.fetch_attempts.lock().unwrap().resume = Some(ResumeAttempt {
            file: file.to_path_buf(),
            started,
            finished: now_epoch(),
            outcome,
        });
    }

    #[tokio::test]
    async fn resume_reuses_recorded_attempt_without_request() {
        // Unreachable server + api_days=0: any real fetch
        // fails 502 and there is no disk cache to serve, so
        // a successful/coalesced answer proves the recorded
        // attempt merged the request.
        let (client, dir) = test_client("attempt-reuse");
        let server = "http://127.0.0.1:9";
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put(server, entry.clone(), true);
        let file = resume_attempt_file(&client, server, &entry);
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 0,
            ..Default::default()
        };
        let ids = |v: &Value| -> Vec<String> {
            v.get("items")
                .and_then(Value::as_array)
                .unwrap()
                .iter()
                .map(|it| str_field(it, "Id").to_owned())
                .collect()
        };
        let payload = json!({"Items": [{"Id": "a"}, {"Id": "b"}],
                             "TotalRecordCount": 2});

        // Fresh outcome: shared as Coalesced (authoritative,
        // no bump gate), payload cloned per caller.
        preset_resume_attempt(
            &client,
            &file,
            now_epoch() - 5.0,
            ResumeOutcome::Fresh(payload.clone()),
        );
        let (v, source) = client
            .resume(&http, &cfg, None, ResumeFetch::Home, 0.0, None)
            .await
            .unwrap();
        assert_eq!(source, PayloadSource::Coalesced);
        assert_eq!(ids(&v), ["a", "b"]);

        // Hide landed after the attempt started: the shared
        // payload is scrubbed for this caller, and the
        // record itself is not polluted by the scrub.
        client.note_hidden_resume(server, &entry, "b");
        let (v, _) = client
            .resume(&http, &cfg, None, ResumeFetch::Home, 0.0, None)
            .await
            .unwrap();
        assert_eq!(ids(&v), ["a"]);
        {
            let attempts = client.fetch_attempts.lock().unwrap();
            match &attempts.resume.as_ref().unwrap().outcome {
                ResumeOutcome::Fresh(data) => {
                    assert_eq!(
                        data.get("Items").unwrap().as_array().unwrap().len(),
                        2
                    )
                }
                _ => panic!("record must stay Fresh"),
            }
        }
        // Hide predates a fresh attempt that still lists the
        // item: resumed elsewhere, hide forgotten.
        preset_resume_attempt(
            &client,
            &file,
            now_epoch(),
            ResumeOutcome::Fresh(payload.clone()),
        );
        let (v, _) = client
            .resume(&http, &cfg, None, ResumeFetch::Home, 0.0, None)
            .await
            .unwrap();
        assert_eq!(ids(&v), ["a", "b"]);
        let prefix = LocalClient::prefix(server, &entry);
        assert!(
            client
                .hidden_resume
                .lock()
                .unwrap()
                .get(&prefix)
                .unwrap()
                .is_empty()
        );

        // Stale outcome: shared as StaleFallback.
        preset_resume_attempt(
            &client,
            &file,
            now_epoch() - 5.0,
            ResumeOutcome::Stale(payload.clone()),
        );
        let (v, source) = client
            .resume(&http, &cfg, None, ResumeFetch::Cached, 0.0, None)
            .await
            .unwrap();
        assert_eq!(source, PayloadSource::StaleFallback);
        assert_eq!(ids(&v), ["a", "b"]);

        // Failed outcome: replayed verbatim (a real fetch
        // would be a 502 connect error, not this 403).
        preset_resume_attempt(
            &client,
            &file,
            now_epoch() - 5.0,
            ResumeOutcome::Failed {
                status: 403,
                message: "账号无权执行此操作".into(),
            },
        );
        let err = client
            .resume(&http, &cfg, None, ResumeFetch::Home, 0.0, None)
            .await
            .unwrap_err();
        assert_eq!(err.status, 403);
        assert_eq!(err.message, "账号无权执行此操作");

        // Background with an event after the attempt started
        // must not reuse it: it fetches (and fails here),
        // and that failure replaces the record.
        let err = client
            .resume(
                &http,
                &cfg,
                None,
                ResumeFetch::Background,
                now_epoch() + 60.0,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.status, 502);
        {
            let attempts = client.fetch_attempts.lock().unwrap();
            assert!(matches!(
                attempts.resume.as_ref().unwrap().outcome,
                ResumeOutcome::Failed { status: 502, .. }
            ));
        }

        // Cache clear drops the record: the next read
        // reaches the server instead of the coalesced
        // outcome.
        preset_resume_attempt(
            &client,
            &file,
            now_epoch(),
            ResumeOutcome::Fresh(payload),
        );
        client.clear_cache("api", None).unwrap();
        assert!(client.fetch_attempts.lock().unwrap().resume.is_none());
        let err = client
            .resume(&http, &cfg, None, ResumeFetch::Home, 0.0, None)
            .await
            .unwrap_err();
        assert_eq!(err.status, 502);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Counting HTTP server answering every request with the
    /// same status/body after a delay, so concurrent callers
    /// really overlap in flight. Returns (addr, request count).
    fn spawn_counting_server(
        status: u16,
        body: &'static str,
        delay_ms: u64,
    ) -> (std::net::SocketAddr, Arc<AtomicU64>) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(AtomicU64::new(0));
        let counter = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                counter.fetch_add(1, Ordering::AcqRel);
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) if line == "\r\n" => break,
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
                std::thread::sleep(Duration::from_millis(delay_ms));
                let mut stream = reader.into_inner();
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 {status} X\r\n\
                         Content-Type: application/json\r\n\
                         Content-Length: {}\r\n\
                         Connection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });
        (addr, requests)
    }

    #[test]
    fn attempt_generation_discards_inflight_record() {
        // A fetch that started before an explicit invalidation
        // must not record its outcome over the cleared state
        // when it lands — the stale-401-after-relogin race.
        let (client, dir) = test_client("attempt-generation");
        let file = dir.join("resume_x.json");
        let ok = Ok((json!({"Items": []}), PayloadSource::Network));
        let before = client.attempt_generation();
        client.clear_fetch_attempts();
        client.record_attempt(before, &file, now_epoch(), &ok, false);
        client.record_attempt(before, &file, now_epoch(), &ok, true);
        {
            let attempts = client.fetch_attempts.lock().unwrap();
            assert!(attempts.resume.is_none());
            assert!(attempts.shared.is_empty());
        }
        // A fetch from the current generation records normally,
        // and the next invalidation clears both stores.
        let current = client.attempt_generation();
        client.record_attempt(current, &file, now_epoch(), &ok, false);
        client.record_attempt(current, &file, now_epoch(), &ok, true);
        {
            let attempts = client.fetch_attempts.lock().unwrap();
            assert!(attempts.resume.is_some());
            assert_eq!(attempts.shared.len(), 1);
        }
        client.clear_fetch_attempts();
        let attempts = client.fetch_attempts.lock().unwrap();
        assert!(attempts.resume.is_none());
        assert!(attempts.shared.is_empty());
        drop(attempts);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Recording HTTP server: answers item fetches,
    /// PlaybackInfo and episode lists with different bodies
    /// and records every request line, so tests can assert
    /// what parameters actually reached the server.
    fn spawn_recording_server(
        item_body: &'static str,
        playback_body: &'static str,
        episodes_body: &'static str,
    ) -> (std::net::SocketAddr, Arc<Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let recorded = lines.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let mut reader = BufReader::new(stream);
                let mut first = String::new();
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) if line == "\r\n" => break,
                        Ok(_) => {
                            if first.is_empty() {
                                first = line.trim_end().to_owned();
                            }
                        }
                        Err(_) => break,
                    }
                }
                let body = if first.contains("/PlaybackInfo") {
                    playback_body
                } else if first.contains("/Episodes") {
                    episodes_body
                } else {
                    item_body
                };
                recorded
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(first);
                let mut stream = reader.into_inner();
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 X\r\n\
                         Content-Type: application/json\r\n\
                         Content-Length: {}\r\n\
                         Connection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });
        (addr, lines)
    }

    #[tokio::test]
    async fn detail_play_pin_wiring_and_stale_pin_drop() {
        let body = "{\"Id\":\"285908\",\
                    \"UserData\":{\"PlaybackPositionTicks\":12300000},\
                    \"MediaSources\":[{\"Id\":\
                    \"mediasource_285908\",\"ItemId\":\"285908\"}]}";
        let (addr, lines) = spawn_recording_server(body, body, body);
        let (client, dir) = test_client("detail-play-pin");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg::default();
        let playback_lines = |lines: &Arc<Mutex<Vec<String>>>| {
            lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .filter(|l| l.contains("/PlaybackInfo"))
                .cloned()
                .collect::<Vec<_>>()
        };
        // Malformed pin: rejected before any server request.
        let err = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "285908",
                        "media_source_id": "a/b"}),
            )
            .await
            .unwrap_err();
        assert_eq!(err.message, "媒体源 id 不对");
        assert!(lines.lock().unwrap().is_empty());
        // Valid pin reaches both the PlaybackInfo request
        // and the playback URL, track indexes intact. Two
        // requests: item + PlaybackInfo (no series, so no
        // episodes fetch).
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "285908",
                        "media_source_id": "mediasource_285908",
                        "audio_stream_index": 1,
                        "subtitle_stream_index": 2}),
            )
            .await
            .unwrap();
        let url = field(&payload, "playbackUrl").as_str().unwrap();
        assert!(url.contains("MediaSourceId=mediasource_285908"), "{url}");
        assert!(url.contains("AudioStreamIndex=1"), "{url}");
        assert!(url.contains("SubtitleStreamIndex=2"), "{url}");
        assert_eq!(lines.lock().unwrap().len(), 2);
        // The item fetch explicitly asks for user data: the
        // resume position is read from it below.
        let item_line = at(&lines.lock().unwrap(), 0).clone();
        assert!(item_line.contains("EnableUserData=true"), "{item_line}");
        let sent = playback_lines(&lines);
        assert_eq!(sent.len(), 1);
        assert!(
            at(&sent, 0).contains("MediaSourceId=mediasource_285908"),
            "{}",
            at(&sent, 0)
        );
        assert!(
            at(&sent, 0).contains("AudioStreamIndex=1"),
            "{}",
            at(&sent, 0)
        );
        assert!(
            at(&sent, 0).contains("SubtitleStreamIndex=2"),
            "{}",
            at(&sent, 0)
        );
        // Resume chain: UserData.PlaybackPositionTicks from
        // the item fetch reaches PlaybackInfo as
        // StartTimeTicks (no start_ticks in the request).
        assert!(
            at(&sent, 0).contains("StartTimeTicks=12300000"),
            "{}",
            at(&sent, 0)
        );
        // Stale pin (source replaced since the detail page
        // cached it): dropped from both the PlaybackInfo
        // request and the URL, track indexes back to auto,
        // still no extra request.
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "285908",
                        "media_source_id": "mediasource_111",
                        "audio_stream_index": 1,
                        "subtitle_stream_index": 2}),
            )
            .await
            .unwrap();
        let url = field(&payload, "playbackUrl").as_str().unwrap();
        assert!(!url.contains("MediaSourceId="), "{url}");
        assert!(!url.contains("AudioStreamIndex="), "{url}");
        assert!(url.contains("SubtitleStreamIndex=-1"), "{url}");
        assert_eq!(lines.lock().unwrap().len(), 4);
        let sent = playback_lines(&lines);
        assert_eq!(sent.len(), 2);
        assert!(!at(&sent, 1).contains("MediaSourceId="), "{}", at(&sent, 1));
        assert!(
            !at(&sent, 1).contains("AudioStreamIndex="),
            "{}",
            at(&sent, 1)
        );
        assert!(
            at(&sent, 1).contains("SubtitleStreamIndex=-1"),
            "{}",
            at(&sent, 1)
        );
        // Explicit "no subtitles" survives a dropped pin in
        // the playback URL; the PlaybackInfo request keeps
        // its pre-existing clamp to -1.
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "285908",
                        "media_source_id": "mediasource_111",
                        "subtitle_stream_index": -2}),
            )
            .await
            .unwrap();
        let url = field(&payload, "playbackUrl").as_str().unwrap();
        assert!(url.contains("SubtitleStreamIndex=-2"), "{url}");
        assert_eq!(lines.lock().unwrap().len(), 6);
        let sent = playback_lines(&lines);
        assert!(
            at(&sent, 2).contains("SubtitleStreamIndex=-1"),
            "{}",
            at(&sent, 2)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn detail_play_synthetic_subtitle_pick_resolves_exact_track() {
        // Streams: video(0), priority external(1), picked
        // DeliveryUrl-only external at position 2 (synthetic
        // -1002). PlaybackInfo returns them reordered; the
        // pick must still land on the exact track via its
        // DeliveryUrl, never degrade to auto priority.
        let streams = "[{\"Type\":\"Video\",\"Index\":0},\
            {\"Type\":\"Subtitle\",\"Index\":1,\
             \"IsExternal\":true,\"Codec\":\"ass\",\
             \"Title\":\"简体\",\
             \"DeliveryUrl\":\"/Videos/1/abc/Subtitles/1/Stream.ass\"},\
            {\"Type\":\"Subtitle\",\"IsExternal\":true,\
             \"Codec\":\"ass\",\"Title\":\"English\",\
             \"DeliveryUrl\":\"/Videos/1/abc/Subtitles/9/Stream.ass\"}]";
        let item = format!(
            "{{\"Id\":\"285908\",\"MediaSources\":[{{\
             \"Id\":\"mediasource_285908\",\"ItemId\":\"285908\",\
             \"MediaStreams\":{streams}}}]}}"
        );
        let playback_streams = "[{\"Type\":\"Subtitle\",\
            \"IsExternal\":true,\"Codec\":\"ass\",\
            \"Title\":\"English\",\
            \"DeliveryUrl\":\"/Videos/1/abc/Subtitles/9/Stream.ass\"},\
            {\"Type\":\"Video\",\"Index\":0}]";
        let playback = format!(
            "{{\"MediaSources\":[{{\"Id\":\"mediasource_285908\",\
             \"ItemId\":\"285908\",\
             \"MediaStreams\":{playback_streams}}}]}}"
        );
        let (addr, lines) = spawn_recording_server(
            Box::leak(item.into_boxed_str()),
            Box::leak(playback.into_boxed_str()),
            "{\"Id\":\"285908\"}",
        );
        let (client, dir) = test_client("detail-play-synthetic");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg::default();
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "285908",
                        "media_source_id": "mediasource_285908",
                        "subtitle_stream_index": -1002}),
            )
            .await
            .unwrap();
        let url = field(&payload, "playbackUrl").as_str().unwrap();
        assert!(url.contains("SubtitleStreamIndex=-1002"), "{url}");
        // The synthetic index is stamped onto the matching
        // PlaybackInfo stream for the pipeline to select.
        assert_eq!(
            payload
                .pointer("/playbackData/MediaSources/0/MediaStreams/0/Index")
                .and_then(Value::as_i64),
            Some(-1002)
        );
        // The server PlaybackInfo request never sees the
        // synthetic index (sent as -1).
        let sent: Vec<String> = lines
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.contains("/PlaybackInfo"))
            .cloned()
            .collect();
        assert_eq!(sent.len(), 1);
        assert!(
            at(&sent, 0).contains("SubtitleStreamIndex=-1"),
            "{}",
            at(&sent, 0)
        );
        // A stray -3 keeps the old clamp to none (-2), and
        // -2 itself stays none.
        for raw in [-3, -2] {
            let payload = client
                .build_play_payload(
                    &http,
                    &cfg,
                    &json!({"item_id": "285908",
                            "media_source_id": "mediasource_285908",
                            "subtitle_stream_index": raw}),
                )
                .await
                .unwrap();
            let url = field(&payload, "playbackUrl").as_str().unwrap();
            assert!(url.contains("SubtitleStreamIndex=-2"), "raw={raw} {url}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn detail_play_synthetic_pick_survives_stream_reorder() {
        // The detail page minted -1002 for the English track
        // at position 2 and sends its DeliveryUrl. By play
        // time the fresh item has French at position 2 and
        // English elsewhere; position resolution would stamp
        // French, identity resolution must stamp English —
        // and only in the pinned source, not the other
        // version carrying the same DeliveryUrl.
        let english = "{\"Type\":\"Subtitle\",\"IsExternal\":true,\
             \"Codec\":\"ass\",\"Title\":\"English\",\
             \"DeliveryUrl\":\"/Videos/1/abc/Subtitles/9/Stream.ass\"}";
        let french = "{\"Type\":\"Subtitle\",\"IsExternal\":true,\
             \"Codec\":\"ass\",\"Title\":\"French\",\
             \"DeliveryUrl\":\"/Videos/1/abc/Subtitles/10/Stream.ass\"}";
        let item = format!(
            "{{\"Id\":\"285908\",\"MediaSources\":[\
             {{\"Id\":\"mediasource_285908\",\"ItemId\":\"285908\",\
              \"MediaStreams\":[{{\"Type\":\"Video\",\"Index\":0}},\
              {english},{french}]}},\
             {{\"Id\":\"mediasource_other\",\"ItemId\":\"285909\",\
              \"MediaStreams\":[{{\"Type\":\"Video\",\"Index\":0}}]}}]}}"
        );
        let playback = format!(
            "{{\"MediaSources\":[\
             {{\"Id\":\"mediasource_285908\",\"ItemId\":\"285908\",\
              \"MediaStreams\":[{french},{english}]}},\
             {{\"Id\":\"mediasource_other\",\"ItemId\":\"285909\",\
              \"MediaStreams\":[{english}]}}]}}"
        );
        let (addr, _lines) = spawn_recording_server(
            Box::leak(item.into_boxed_str()),
            Box::leak(playback.into_boxed_str()),
            "{\"Id\":\"285908\"}",
        );
        let (client, dir) = test_client("detail-play-synthetic-reorder");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg::default();
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "285908",
                        "media_source_id": "mediasource_285908",
                        "subtitle_stream_index": -1002,
                        "subtitle_delivery_url":
                            "/Videos/1/abc/Subtitles/9/Stream.ass"}),
            )
            .await
            .unwrap();
        let url = field(&payload, "playbackUrl").as_str().unwrap();
        assert!(url.contains("SubtitleStreamIndex=-1002"), "{url}");
        // English (second stream of the pinned source) is
        // stamped; French and the other version are not.
        assert_eq!(
            payload
                .pointer("/playbackData/MediaSources/0/MediaStreams/1/Index")
                .and_then(Value::as_i64),
            Some(-1002)
        );
        assert_eq!(
            payload
                .pointer("/playbackData/MediaSources/0/MediaStreams/0/Index"),
            None
        );
        assert_eq!(
            payload
                .pointer("/playbackData/MediaSources/1/MediaStreams/0/Index"),
            None
        );
        // Identity only in the other version: no stamp, and
        // the pick falls back to auto instead of claiming
        // the cross-version match.
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "285908",
                        "media_source_id": "mediasource_other",
                        "subtitle_stream_index": -1002,
                        "subtitle_delivery_url":
                            "/Videos/1/abc/Subtitles/10/Stream.ass"}),
            )
            .await
            .unwrap();
        let url = field(&payload, "playbackUrl").as_str().unwrap();
        assert!(url.contains("SubtitleStreamIndex=-1"), "{url}");
        assert_eq!(
            payload
                .pointer("/playbackData/MediaSources/0/MediaStreams/0/Index"),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn detail_play_pin_kept_when_item_has_no_source_list() {
        // Some servers omit MediaSources on the item GET
        // while PlaybackInfo still honours the pin. No
        // source list is no evidence of staleness, so the
        // pin and its track indexes stand.
        let (addr, lines) = spawn_recording_server(
            "{\"Id\":\"285908\"}",
            "{\"MediaSources\":[{\"Id\":\"mediasource_285908\",\
             \"ItemId\":\"285908\"}]}",
            "{\"Id\":\"285908\"}",
        );
        let (client, dir) = test_client("detail-play-pin-unknown");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let payload = client
            .build_play_payload(
                &http,
                &LocalCfg::default(),
                &json!({"item_id": "285908",
                        "media_source_id": "mediasource_285908",
                        "audio_stream_index": 1,
                        "subtitle_stream_index": 2}),
            )
            .await
            .unwrap();
        let url = field(&payload, "playbackUrl").as_str().unwrap();
        assert!(url.contains("MediaSourceId=mediasource_285908"), "{url}");
        assert!(url.contains("AudioStreamIndex=1"), "{url}");
        let sent: Vec<String> = lines
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.contains("/PlaybackInfo"))
            .cloned()
            .collect();
        assert_eq!(sent.len(), 1);
        assert!(
            at(&sent, 0).contains("MediaSourceId=mediasource_285908"),
            "{}",
            at(&sent, 0)
        );
        assert!(
            at(&sent, 0).contains("AudioStreamIndex=1"),
            "{}",
            at(&sent, 0)
        );
        assert!(
            at(&sent, 0).contains("SubtitleStreamIndex=2"),
            "{}",
            at(&sent, 0)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn detail_play_default_pin_upgrades_to_newer_preferred() {
        // Chase-new: the detail cache was written when
        // only the web-dl existed, so it preselected it;
        // the preferred encode is on the server now. An
        // untouched preselection must not beat
        // version_prefer, a hand pick must, and the play's
        // already-paid item fetch refreshes the detail
        // cache — all within the usual two requests.
        let body = "{\"Id\":\"285908\",\"MediaSources\":[\
            {\"Id\":\"mediasource_1\",\"ItemId\":\"1\",\
             \"Path\":\"/a/[WebDL] ep11.mkv\"},\
            {\"Id\":\"mediasource_2\",\"ItemId\":\"2\",\
             \"Path\":\"/a/[LoliHouse] ep11.mkv\"}]}";
        let (addr, lines) = spawn_recording_server(body, body, body);
        let (client, dir) = test_client("detail-play-default-upgrade");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 180,
            version_prefer: vec!["LoliHouse".into()],
            ..LocalCfg::default()
        };
        let playback_lines = |lines: &Arc<Mutex<Vec<String>>>| {
            lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .filter(|l| l.contains("/PlaybackInfo"))
                .cloned()
                .collect::<Vec<_>>()
        };
        // Untouched preselection of the web-dl: upgraded
        // to the preferred encode, track indexes picked
        // on the web-dl reset to auto, still two requests.
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "285908",
                        "media_source_id": "mediasource_1",
                        "media_source_is_default": true,
                        "audio_stream_index": 1,
                        "subtitle_stream_index": 2}),
            )
            .await
            .unwrap();
        let url = field(&payload, "playbackUrl").as_str().unwrap();
        assert!(url.contains("MediaSourceId=mediasource_2"), "{url}");
        // Default start: later episodes re-apply version_prefer.
        assert_eq!(
            field(field(&payload, "extraData"), "versionHandPicked"),
            &json!(false)
        );
        assert!(!url.contains("AudioStreamIndex="), "{url}");
        assert!(url.contains("SubtitleStreamIndex=-1"), "{url}");
        assert_eq!(lines.lock().unwrap().len(), 2);
        let sent = playback_lines(&lines);
        assert_eq!(sent.len(), 1);
        assert!(
            at(&sent, 0).contains("MediaSourceId=mediasource_2"),
            "{}",
            at(&sent, 0)
        );
        // The item fetch wrote the detail cache back: the
        // next detail open is served locally, already
        // lists both versions and preselects the encode.
        let detail = client
            .item(&http, &cfg, Some("285908"), None)
            .await
            .unwrap();
        assert_eq!(lines.lock().unwrap().len(), 2);
        assert_eq!(
            field(field(&detail, "item"), "MediaSources")
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            field(&detail, "preferred_source_id").as_str(),
            Some("mediasource_2")
        );
        // Same pin picked by hand (no default mark): the
        // web-dl plays with its track indexes intact.
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "285908",
                        "media_source_id": "mediasource_1",
                        "audio_stream_index": 1,
                        "subtitle_stream_index": 2}),
            )
            .await
            .unwrap();
        let url = field(&payload, "playbackUrl").as_str().unwrap();
        assert!(url.contains("MediaSourceId=mediasource_1"), "{url}");
        // Hand pick: later episodes follow it.
        assert_eq!(
            field(field(&payload, "extraData"), "versionHandPicked"),
            &json!(true)
        );
        assert!(url.contains("AudioStreamIndex=1"), "{url}");
        assert!(url.contains("SubtitleStreamIndex=2"), "{url}");
        assert_eq!(lines.lock().unwrap().len(), 4);
        // Untouched preselection that already is the
        // preferred version: nothing changes, tracks stay.
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "285908",
                        "media_source_id": "mediasource_2",
                        "media_source_is_default": true,
                        "audio_stream_index": 1,
                        "subtitle_stream_index": 2}),
            )
            .await
            .unwrap();
        let url = field(&payload, "playbackUrl").as_str().unwrap();
        assert!(url.contains("MediaSourceId=mediasource_2"), "{url}");
        assert!(url.contains("AudioStreamIndex=1"), "{url}");
        assert!(url.contains("SubtitleStreamIndex=2"), "{url}");
        assert_eq!(lines.lock().unwrap().len(), 6);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn legacy_duplicate_row_hand_pick_reaches_payload() {
        // Legacy multi-item shape: episode 1 exists as
        // separate A/B items; the B item's detail page has
        // one disabled source, so its pin reads as an
        // untouched preselection. The page marks the
        // duplicate-row choice explicitly, and that mark
        // alone must make later episodes follow B. Without
        // it the same play is a default start. Two
        // requests per play either way: no extra fetch.
        let body = "{\"Id\":\"b1\",\"MediaSources\":[\
            {\"Id\":\"mediasource_b\",\"ItemId\":\"b1\",\
             \"Path\":\"/a/[B] ep1.mkv\"}]}";
        let (addr, lines) = spawn_recording_server(body, body, body);
        let (client, dir) = test_client("legacy-duplicate-hand-pick");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 180,
            version_prefer: vec!["A".into(), "B".into()],
            ..LocalCfg::default()
        };
        let hand_picked = |payload: &Value| {
            field(field(payload, "extraData"), "versionHandPicked").clone()
        };
        // Duplicate row -> detail -> play: default-looking
        // pin plus the explicit mark.
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "b1",
                        "media_source_id": "mediasource_b",
                        "media_source_is_default": true,
                        "version_hand_picked": true}),
            )
            .await
            .unwrap();
        assert_eq!(hand_picked(&payload), json!(true));
        assert_eq!(lines.lock().unwrap().len(), 2);
        // Right-click play on the duplicate row: no pin,
        // explicit mark only.
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "b1",
                        "version_hand_picked": true}),
            )
            .await
            .unwrap();
        assert_eq!(hand_picked(&payload), json!(true));
        assert_eq!(lines.lock().unwrap().len(), 4);
        // Same plays without the mark stay default starts:
        // later episodes re-apply version_prefer.
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "b1",
                        "media_source_id": "mediasource_b",
                        "media_source_is_default": true}),
            )
            .await
            .unwrap();
        assert_eq!(hand_picked(&payload), json!(false));
        let payload = client
            .build_play_payload(&http, &cfg, &json!({"item_id": "b1"}))
            .await
            .unwrap();
        assert_eq!(hand_picked(&payload), json!(false));
        assert_eq!(lines.lock().unwrap().len(), 8);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_duplicate_group_detection() {
        let main = json!({"Id": "b1", "ParentIndexNumber": 1,
                          "IndexNumber": 1});
        let roster = json!([
            {"Id": "a1", "ParentIndexNumber": 1, "IndexNumber": 1},
            {"Id": "b1", "ParentIndexNumber": 1, "IndexNumber": 1},
            {"Id": "a2", "ParentIndexNumber": 1, "IndexNumber": 2},
        ]);
        assert!(legacy_duplicate_group(&roster, &main, "b1"));
        // Single-version episode: no sibling, no hand pick.
        let main2 = json!({"Id": "a2", "ParentIndexNumber": 1,
                           "IndexNumber": 2});
        assert!(!legacy_duplicate_group(&roster, &main2, "a2"));
        // Collapsed alternate shape: one row per episode.
        let collapsed = json!([
            {"Id": "ep1", "ParentIndexNumber": 1, "IndexNumber": 1},
            {"Id": "ep2", "ParentIndexNumber": 1, "IndexNumber": 2},
        ]);
        let main3 = json!({"Id": "ep1", "ParentIndexNumber": 1,
                           "IndexNumber": 1});
        assert!(!legacy_duplicate_group(&collapsed, &main3, "ep1"));
        // Missing/virtual sibling does not count; other season
        // does not count; unknown item does not count.
        let virtual_roster = json!([
            {"Id": "a1", "ParentIndexNumber": 1, "IndexNumber": 1,
             "LocationType": "Virtual"},
            {"Id": "b1", "ParentIndexNumber": 1, "IndexNumber": 1},
            {"Id": "c1", "ParentIndexNumber": 2, "IndexNumber": 1},
        ]);
        assert!(!legacy_duplicate_group(&virtual_roster, &main, "b1"));
        assert!(!legacy_duplicate_group(&roster, &main, "zz"));
        // Parent missing on main: another season's same-numbered
        // row must not count (self row season resolves it), and
        // with no season anywhere a multi-season roster is
        // ambiguous, while a single-season no-parent roster is a
        // legitimate duplicate group.
        let main_no_parent = json!({"Id": "b1", "IndexNumber": 1});
        let cross_season = json!([
            {"Id": "b1", "ParentIndexNumber": 1, "IndexNumber": 1},
            {"Id": "c1", "ParentIndexNumber": 2, "IndexNumber": 1},
        ]);
        assert!(!legacy_duplicate_group(
            &cross_season,
            &main_no_parent,
            "b1"
        ));
        let ambiguous = json!([
            {"Id": "b1", "IndexNumber": 1},
            {"Id": "a1", "ParentIndexNumber": 1, "IndexNumber": 1},
            {"Id": "c1", "ParentIndexNumber": 2, "IndexNumber": 1},
        ]);
        assert!(!legacy_duplicate_group(&ambiguous, &main_no_parent, "b1"));
        let no_parent = json!([
            {"Id": "a1", "IndexNumber": 1},
            {"Id": "b1", "IndexNumber": 1},
        ]);
        assert!(legacy_duplicate_group(&no_parent, &main_no_parent, "b1"));
        let one_season = json!([
            {"Id": "a1", "ParentIndexNumber": 1, "IndexNumber": 1},
            {"Id": "b1", "IndexNumber": 1},
        ]);
        assert!(legacy_duplicate_group(&one_season, &main_no_parent, "b1"));
    }

    #[tokio::test]
    async fn backend_duplicate_group_marks_card_entry_hand_picked() {
        // Legacy shape, entry points that cannot mark a hand
        // pick: a card play (no pin, no mark) and a
        // poster-entered detail play (default-looking pin, no
        // mark) both play the B item, whose identity is the
        // version choice — later episodes follow B. An explicit
        // false (series NextUp) stays a default start. The
        // roster is the one already fetched for episodesInfo:
        // first play 3 requests, cached roster after that.
        let item = "{\"Id\":\"b1\",\"SeriesId\":\"s1\",\
            \"SeasonId\":\"se1\",\"ParentIndexNumber\":1,\
            \"IndexNumber\":1,\"MediaSources\":[{\
            \"Id\":\"mediasource_b\",\"ItemId\":\"b1\",\
            \"Path\":\"/a/[B] ep1.mkv\"}]}";
        let episodes = "{\"Items\":[\
            {\"Id\":\"a1\",\"ParentIndexNumber\":1,\"IndexNumber\":1,\
             \"MediaSources\":[{\"Id\":\"mediasource_a\",\
             \"ItemId\":\"a1\",\"Path\":\"/a/[A] ep1.mkv\"}]},\
            {\"Id\":\"b1\",\"ParentIndexNumber\":1,\"IndexNumber\":1,\
             \"MediaSources\":[{\"Id\":\"mediasource_b\",\
             \"ItemId\":\"b1\",\"Path\":\"/a/[B] ep1.mkv\"}]},\
            {\"Id\":\"a2\",\"ParentIndexNumber\":1,\"IndexNumber\":2,\
             \"MediaSources\":[{\"Id\":\"mediasource_a2\",\
             \"ItemId\":\"a2\",\"Path\":\"/a/[A] ep2.mkv\"}]},\
            {\"Id\":\"b2\",\"ParentIndexNumber\":1,\"IndexNumber\":2,\
             \"MediaSources\":[{\"Id\":\"mediasource_b2\",\
             \"ItemId\":\"b2\",\"Path\":\"/a/[B] ep2.mkv\"}]}]}";
        let (addr, lines) = spawn_recording_server(item, item, episodes);
        let (client, dir) = test_client("backend-duplicate-hand-pick");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 180,
            version_prefer: vec!["A".into(), "B".into()],
            ..LocalCfg::default()
        };
        let hand_picked = |payload: &Value| {
            field(field(payload, "extraData"), "versionHandPicked").clone()
        };
        // Card right-click play: no pin, no mark.
        let payload = client
            .build_play_payload(&http, &cfg, &json!({"item_id": "b1"}))
            .await
            .unwrap();
        assert_eq!(hand_picked(&payload), json!(true));
        assert_eq!(lines.lock().unwrap().len(), 3);
        // Poster-entered detail: default-looking pin, no mark.
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "b1",
                        "media_source_id": "mediasource_b",
                        "media_source_is_default": true}),
            )
            .await
            .unwrap();
        assert_eq!(hand_picked(&payload), json!(true));
        // Series NextUp: explicit false wins over duplicate
        // detection; later episodes re-apply version_prefer.
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "b1",
                        "version_hand_picked": false}),
            )
            .await
            .unwrap();
        assert_eq!(hand_picked(&payload), json!(false));
        // Explicit false is absolute: even with a non-default
        // pin it stays a default start.
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "b1",
                        "media_source_id": "mediasource_b",
                        "media_source_is_default": false,
                        "version_hand_picked": false}),
            )
            .await
            .unwrap();
        assert_eq!(hand_picked(&payload), json!(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn detail_play_default_upgrade_with_cache_disabled() {
        // api_days=0: the upgrade still applies (it rides
        // the play's own item fetch), but no detail cache
        // file is written, so a later detail open fetches.
        let body = "{\"Id\":\"285908\",\"MediaSources\":[\
            {\"Id\":\"mediasource_1\",\"ItemId\":\"1\",\
             \"Path\":\"/a/[WebDL] ep11.mkv\"},\
            {\"Id\":\"mediasource_2\",\"ItemId\":\"2\",\
             \"Path\":\"/a/[LoliHouse] ep11.mkv\"}]}";
        let (addr, lines) = spawn_recording_server(body, body, body);
        let (client, dir) = test_client("detail-play-default-nocache");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 0,
            version_prefer: vec!["LoliHouse".into()],
            ..LocalCfg::default()
        };
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "285908",
                        "media_source_id": "mediasource_1",
                        "media_source_is_default": true}),
            )
            .await
            .unwrap();
        let url = field(&payload, "playbackUrl").as_str().unwrap();
        assert!(url.contains("MediaSourceId=mediasource_2"), "{url}");
        assert_eq!(lines.lock().unwrap().len(), 2);
        let _ = client
            .item(&http, &cfg, Some("285908"), None)
            .await
            .unwrap();
        assert_eq!(lines.lock().unwrap().len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn detail_play_writeback_keeps_cache_without_sources() {
        // Some servers omit MediaSources on the item GET.
        // Writing that response back would clobber a good
        // cached version list for the whole meta TTL, so
        // the write-back requires a non-empty source list.
        let (addr, lines) = spawn_recording_server(
            "{\"Id\":\"285908\"}",
            "{\"MediaSources\":[{\"Id\":\"mediasource_1\",\
             \"ItemId\":\"1\"}]}",
            "{\"Id\":\"285908\"}",
        );
        let (client, dir) = test_client("detail-play-writeback-guard");
        let server = format!("http://{addr}");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put(&server, entry.clone(), true);
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 180,
            ..LocalCfg::default()
        };
        // Seed the detail cache as an earlier detail open
        // with a full version list would have left it.
        let file = client.cache_file(
            &server,
            &entry,
            "item",
            "Users/ua/Items/285908",
            &p(&[("Fields", DETAIL_FIELDS)]),
        );
        client.write_cache(
            &file,
            &json!({"Id": "285908", "MediaSources": [
                {"Id": "mediasource_1", "ItemId": "1"}]}),
            client.attempt_generation(),
            now_epoch(),
        );
        let payload = client
            .build_play_payload(
                &http,
                &cfg,
                &json!({"item_id": "285908",
                        "media_source_id": "mediasource_1",
                        "media_source_is_default": true}),
            )
            .await
            .unwrap();
        let url = field(&payload, "playbackUrl").as_str().unwrap();
        assert!(url.contains("MediaSourceId=mediasource_1"), "{url}");
        assert_eq!(lines.lock().unwrap().len(), 2);
        // Detail still serves the seeded version list
        // locally; the source-less play fetch did not
        // overwrite it.
        let detail = client
            .item(&http, &cfg, Some("285908"), None)
            .await
            .unwrap();
        assert_eq!(lines.lock().unwrap().len(), 2);
        assert_eq!(
            field(field(&detail, "item"), "MediaSources")
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_cache_never_regresses_to_earlier_fetch() {
        // Overlapping fetches of one file (a detail read
        // in flight while a play writes the same item
        // back) order by fetch start, not by who finishes
        // first: the later-started snapshot is fresher
        // whichever write lands last.
        let (client, dir) = test_client("write-cache-no-regress");
        let file = dir.join("api").join("x.json");
        let generation = client.attempt_generation();
        let t0 = now_epoch() - 2.0;
        // A starts at t0 and finishes first, writing the
        // older snapshot; B started at t0+1 (still before
        // A's write landed) and finishes after. B wins:
        // comparing against A's completion time instead
        // of its start would wrongly block B here.
        client.write_cache(&file, &json!({"v": 1}), generation, t0);
        client.write_cache(&file, &json!({"v": 2}), generation, t0 + 1.0);
        assert_eq!(client.read_cache(&file).unwrap().1, json!({"v": 2}));
        // The mirror order: A started at t0 but finishes
        // after B's write. A is skipped, B's data stands.
        client.write_cache(&file, &json!({"v": 1}), generation, t0);
        assert_eq!(client.read_cache(&file).unwrap().1, json!({"v": 2}));
        // A fetch started after both writes normally.
        client.write_cache(&file, &json!({"v": 3}), generation, now_epoch());
        assert_eq!(client.read_cache(&file).unwrap().1, json!({"v": 3}));
        // A legacy file without started_at falls back to
        // its fetched_at and does not block a fetch that
        // started after it was written.
        write_cache_payload(
            &file,
            &json!({"fetched_at": now_epoch() - 60.0,
                    "data": {"v": 8}}),
        )
        .unwrap();
        client.write_cache(&file, &json!({"v": 4}), generation, now_epoch());
        assert_eq!(client.read_cache(&file).unwrap().1, json!({"v": 4}));
        // A future-dated stored payload (clock skew) is
        // never served as fresh and must not block writes
        // until the clock catches up.
        write_cache_payload(
            &file,
            &json!({"fetched_at": now_epoch() + 3600.0,
                    "started_at": now_epoch() + 3500.0,
                    "data": {"v": 9}}),
        )
        .unwrap();
        client.write_cache(&file, &json!({"v": 5}), generation, now_epoch());
        assert_eq!(client.read_cache(&file).unwrap().1, json!({"v": 5}));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn record_attempt_never_regresses_to_earlier_fetch() {
        // Same no-regress invariant as the disk cache, for
        // the coalescing record: an earlier-started fetch
        // finishing last must not overwrite the record a
        // later-started fetch left for the same file, in
        // either the shared map or the resume slot.
        let (client, dir) = test_client("record-attempt-no-regress");
        let file = dir.join("api").join("x.json");
        let generation = client.attempt_generation();
        let now = now_epoch();
        let fresh = |v: i64| -> LResult<(Value, PayloadSource)> {
            Ok((json!({"v": v}), PayloadSource::Network))
        };
        for shared in [true, false] {
            client.record_attempt(generation, &file, now, &fresh(2), shared);
            client.record_attempt(
                generation,
                &file,
                now - 5.0,
                &fresh(1),
                shared,
            );
            let reused = if shared {
                client.reuse_shared_attempt(&file).unwrap().unwrap().0
            } else {
                client
                    .reuse_resume_attempt(&file, ResumeFetch::Home, 0.0)
                    .unwrap()
                    .unwrap()
                    .0
            };
            assert_eq!(reused, json!({"v": 2}), "shared={shared}");
            // A fetch started after the recorded one still
            // replaces it.
            client.record_attempt(
                generation,
                &file,
                now + 5.0,
                &fresh(3),
                shared,
            );
            let reused = if shared {
                client.reuse_shared_attempt(&file).unwrap().unwrap().0
            } else {
                client
                    .reuse_resume_attempt(&file, ResumeFetch::Home, 0.0)
                    .unwrap()
                    .unwrap()
                    .0
            };
            assert_eq!(reused, json!({"v": 3}), "shared={shared}");
        }
        // An existing record past the coalesce window no
        // longer blocks a new record, even one whose fetch
        // started earlier: it could not be reused anyway.
        {
            let mut attempts = client
                .fetch_attempts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            attempts.shared.insert(
                file.clone(),
                ResumeAttempt {
                    file: file.clone(),
                    started: now,
                    finished: now - RESUME_COALESCE_SEC - 1.0,
                    outcome: ResumeOutcome::Fresh(json!({"v": 2})),
                },
            );
        }
        client.record_attempt(generation, &file, now - 5.0, &fresh(1), true);
        let reused = client.reuse_shared_attempt(&file).unwrap().unwrap().0;
        assert_eq!(reused, json!({"v": 1}));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn detail_play_episode_upgrade_refreshes_season_once() {
        // The accepted request-count trade-off, pinned:
        // an episode play whose default preselection
        // upgrades to a version the cached season list
        // predates pays one forced season refresh (item +
        // PlaybackInfo + episodes = 3), so the playlist
        // carries the new version. This fixture's single
        // episode is also the cached tail, so the tail
        // refresh and the source-absent refresh must merge
        // into that same one request. The next play inside
        // the 1-hour tail gate pays no tail refresh (item +
        // PlaybackInfo = 2): the roster was just fetched.
        let body = "{\"Id\":\"285908\",\"SeriesId\":\"100\",\
            \"SeasonId\":\"200\",\"MediaSources\":[\
            {\"Id\":\"mediasource_1\",\"ItemId\":\"1\",\
             \"Path\":\"/a/[WebDL] ep11.mkv\"},\
            {\"Id\":\"mediasource_2\",\"ItemId\":\"2\",\
             \"Path\":\"/a/[LoliHouse] ep11.mkv\"}],\
            \"Items\":[{\"Id\":\"285908\",\"MediaSources\":[\
            {\"Id\":\"mediasource_1\",\"ItemId\":\"1\"},\
            {\"Id\":\"mediasource_2\",\"ItemId\":\"2\"}]}]}";
        let (addr, lines) = spawn_recording_server(body, body, body);
        let (client, dir) = test_client("detail-play-episode-upgrade");
        let server = format!("http://{addr}");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put(&server, entry.clone(), true);
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 180,
            version_prefer: vec!["LoliHouse".into()],
            ..LocalCfg::default()
        };
        // Season cache from before the encode landed:
        // fresh, but only the web-dl in it.
        let file = client.cache_file(
            &server,
            &entry,
            &episodes_cache_kind("100"),
            "Shows/100/Episodes",
            &p(&[
                ("UserId", "ua"),
                ("Fields", EPISODE_FIELDS),
                ("SeasonId", "200"),
            ]),
        );
        client.write_cache(
            &file,
            &json!({"Items": [{"Id": "285908", "MediaSources": [
                {"Id": "mediasource_1", "ItemId": "1"}]}]}),
            client.attempt_generation(),
            now_epoch(),
        );
        let play_body = json!({"item_id": "285908",
                "media_source_id": "mediasource_1",
                "media_source_is_default": true});
        let payload = client
            .build_play_payload(&http, &cfg, &play_body)
            .await
            .unwrap();
        let url = field(&payload, "playbackUrl").as_str().unwrap();
        assert!(url.contains("MediaSourceId=mediasource_2"), "{url}");
        assert_eq!(lines.lock().unwrap().len(), 3);
        let eps = field(field(&payload, "extraData"), "episodesInfo");
        assert_eq!(
            field(elem(eps, 0), "MediaSources")
                .as_array()
                .unwrap()
                .len(),
            2,
            "{eps}"
        );
        // The playlist entry itself carries the upgraded
        // source, aligned to that version's item id.
        assert!(
            field(elem(eps, 0), "MediaSources")
                .as_array()
                .unwrap()
                .iter()
                .any(|s| field(s, "Id").as_str() == Some("mediasource_2")),
            "{eps}"
        );
        assert_eq!(field(elem(eps, 0), "Id").as_str(), Some("2"), "{eps}");
        // Second play: season cache already carries the
        // encode and is younger than the 1-hour tail gate,
        // so item + PlaybackInfo only, no tail refresh.
        let _ = client
            .build_play_payload(&http, &cfg, &play_body)
            .await
            .unwrap();
        assert_eq!(lines.lock().unwrap().len(), 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn resume_concurrent_success_merges_and_reuses_fresh() {
        // The headline P2 claim with a counting server: a
        // successful fetch records Fresh, so concurrent
        // waiters and later reads inside the window share it
        // even with api_days=0 (no disk cache to merge them).
        let (addr, requests) = spawn_counting_server(
            200,
            "{\"Items\":[{\"Id\":\"a\"}],\"TotalRecordCount\":1}",
            300,
        );
        let (client, dir) = test_client("attempt-success");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 0,
            ..Default::default()
        };
        let (a, b) = tokio::join!(
            client.resume(&http, &cfg, None, ResumeFetch::Home, 0.0, None),
            client.resume(&http, &cfg, None, ResumeFetch::Home, 0.0, None),
        );
        let (a, a_source) = a.unwrap();
        let (b, b_source) = b.unwrap();
        assert_eq!(a.pointer("/items/0/Id"), Some(&json!("a")));
        assert_eq!(b.pointer("/items/0/Id"), Some(&json!("a")));
        // One caller fetched, the other shared as Coalesced.
        assert!(
            matches!(
                (a_source, b_source),
                (PayloadSource::Network, PayloadSource::Coalesced)
                    | (PayloadSource::Coalesced, PayloadSource::Network)
            ),
            "sources: {a_source:?} {b_source:?}"
        );
        assert_eq!(requests.load(Ordering::Acquire), 1);
        // Sequential read inside the window: still no request.
        let (_, source) = client
            .resume(&http, &cfg, None, ResumeFetch::Home, 0.0, None)
            .await
            .unwrap();
        assert_eq!(source, PayloadSource::Coalesced);
        assert_eq!(requests.load(Ordering::Acquire), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn latest_concurrent_and_repeat_reads_merge() {
        // Latest with api_days=0: concurrent tabs merge into
        // one request, repeat reads inside the window reuse
        // it, a different parent is a different payload, and
        // an explicit cache clear forces a real fetch again.
        let (addr, requests) =
            spawn_counting_server(200, "[{\"Id\":\"a\"}]", 300);
        let (client, dir) = test_client("latest-merge");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 0,
            ..Default::default()
        };
        let (a, b) = tokio::join!(
            client.latest(&http, &cfg, None, None, None),
            client.latest(&http, &cfg, None, None, None),
        );
        assert_eq!(a.unwrap().pointer("/items/0/Id"), Some(&json!("a")));
        assert_eq!(b.unwrap().pointer("/items/0/Id"), Some(&json!("a")));
        assert_eq!(requests.load(Ordering::Acquire), 1);
        client.latest(&http, &cfg, None, None, None).await.unwrap();
        assert_eq!(requests.load(Ordering::Acquire), 1);
        // Different parent: different cache file, real fetch.
        client
            .latest(&http, &cfg, Some("lib1"), None, None)
            .await
            .unwrap();
        assert_eq!(requests.load(Ordering::Acquire), 2);
        // Explicit invalidation drops the record.
        client.clear_cache("api", None).unwrap();
        client.latest(&http, &cfg, None, None, None).await.unwrap();
        assert_eq!(requests.load(Ordering::Acquire), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn items_failure_merges_and_replays() {
        // Library-row items against a dead server, api_days=0:
        // concurrent reads merge into one failed request and
        // the failure replays inside the window instead of
        // each tab retrying the dead server.
        let (addr, requests) = spawn_counting_server(500, "{}", 300);
        let (client, dir) = test_client("items-failure-merge");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 0,
            ..Default::default()
        };
        let q: HashMap<String, String> = [
            ("parent_id".to_string(), "lib1".to_string()),
            ("sort".to_string(), "added".to_string()),
        ]
        .into_iter()
        .collect();
        let (a, b) = tokio::join!(
            client.items(&http, &cfg, &q),
            client.items(&http, &cfg, &q),
        );
        assert_eq!(a.unwrap_err().status, 502);
        assert_eq!(b.unwrap_err().status, 502);
        assert_eq!(requests.load(Ordering::Acquire), 1);
        let err = client.items(&http, &cfg, &q).await.unwrap_err();
        assert_eq!(err.status, 502);
        assert_eq!(requests.load(Ordering::Acquire), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn latest_stale_fallback_recorded_and_shared() {
        // Expired cache + dead server: the first read falls
        // back to stale and records it, so the next read
        // inside the window serves the same stale payload
        // without another failed request.
        let (addr, requests) = spawn_counting_server(500, "{}", 0);
        let (client, dir) = test_client("latest-stale-merge");
        let server = format!("http://{addr}");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put(&server, entry.clone(), true);
        let file = client.cache_file(
            &server,
            &entry,
            "latest",
            "Users/ua/Items/Latest",
            &p(&[
                ("Limit", "24"),
                ("Fields", ITEM_FIELDS),
                ("EnableImageTypes", "Primary,Backdrop,Thumb"),
            ]),
        );
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            json!({
                "fetched_at": now_epoch() - 40.0 * 86400.0,
                "data": [{"Id": "old"}],
            })
            .to_string(),
        )
        .unwrap();
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 30,
            ..Default::default()
        };
        let v = client.latest(&http, &cfg, None, None, None).await.unwrap();
        assert_eq!(v.pointer("/items/0/Id"), Some(&json!("old")));
        assert_eq!(requests.load(Ordering::Acquire), 1);
        let v = client.latest(&http, &cfg, None, None, None).await.unwrap();
        assert_eq!(v.pointer("/items/0/Id"), Some(&json!("old")));
        assert_eq!(requests.load(Ordering::Acquire), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn clear_midflight_discards_writeback_and_record() {
        // Refresh-data during a slow latest fetch: the fetch
        // still answers its own caller, but its payload must
        // not be written back to the cache file the clear
        // deleted (fresh timestamp, list TTL) nor recorded
        // as a coalesced attempt — the next read fetches for
        // real instead of serving pre-refresh data.
        let (addr, requests) =
            spawn_counting_server(200, "[{\"Id\":\"a\"}]", 300);
        let (client, dir) = test_client("clear-midflight");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 30,
            ..Default::default()
        };
        let (first, _) =
            tokio::join!(client.latest(&http, &cfg, None, None, None), async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                client.clear_cache("api", None).unwrap();
            },);
        assert_eq!(first.unwrap().pointer("/items/0/Id"), Some(&json!("a")));
        assert_eq!(requests.load(Ordering::Acquire), 1);
        // No write-back, no record: this read reaches the
        // server again rather than hitting a fresh-stamped
        // pre-clear cache file.
        client.latest(&http, &cfg, None, None, None).await.unwrap();
        assert_eq!(requests.load(Ordering::Acquire), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn clear_while_queued_discards_waiter_outcome() {
        // Two concurrent latest reads, clear lands while the
        // second queues on the stripe lock. Both captured
        // the old generation at entry, so neither outcome is
        // recorded or written back into the new generation:
        // the waiter fetches for itself (2 requests), and a
        // third read still fetches (3) instead of reusing a
        // pre-clear payload or failure.
        let (addr, requests) =
            spawn_counting_server(200, "[{\"Id\":\"a\"}]", 300);
        let (client, dir) = test_client("clear-queued");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 30,
            ..Default::default()
        };
        let (a, b, _) = tokio::join!(
            client.latest(&http, &cfg, None, None, None),
            client.latest(&http, &cfg, None, None, None),
            async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                client.clear_cache("api", None).unwrap();
            },
        );
        a.unwrap();
        b.unwrap();
        assert_eq!(requests.load(Ordering::Acquire), 2);
        client.latest(&http, &cfg, None, None, None).await.unwrap();
        assert_eq!(requests.load(Ordering::Acquire), 3);
        // And that third, post-clear fetch records normally:
        // a fourth read inside the window is served locally.
        client.latest(&http, &cfg, None, None, None).await.unwrap();
        assert_eq!(requests.load(Ordering::Acquire), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn detail_kinds_merge_concurrent_and_repeat_reads() {
        // Item detail and search join the coalescing: with
        // api_days=0 (no disk cache), concurrent opens of the
        // same detail merge into one request, repeat reads
        // inside the window reuse it, and a different search
        // term is a different payload.
        let (addr, requests) = spawn_counting_server(
            200,
            "{\"Id\":\"a\",\"Items\":[{\"Id\":\"a\"}]}",
            300,
        );
        let (client, dir) = test_client("detail-merge");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 0,
            ..Default::default()
        };
        let (a, b) = tokio::join!(
            client.item(&http, &cfg, Some("a"), None),
            client.item(&http, &cfg, Some("a"), None),
        );
        a.unwrap();
        b.unwrap();
        assert_eq!(requests.load(Ordering::Acquire), 1);
        client.item(&http, &cfg, Some("a"), None).await.unwrap();
        assert_eq!(requests.load(Ordering::Acquire), 1);
        let q = |term: &str| -> HashMap<String, String> {
            [("search".to_string(), term.to_string())]
                .into_iter()
                .collect()
        };
        client.items(&http, &cfg, &q("x")).await.unwrap();
        client.items(&http, &cfg, &q("x")).await.unwrap();
        assert_eq!(requests.load(Ordering::Acquire), 2);
        client.items(&http, &cfg, &q("y")).await.unwrap();
        assert_eq!(requests.load(Ordering::Acquire), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn episodes_force_bypasses_merge_but_records() {
        // Force is an explicit user refresh: each forced read
        // really fetches, but its outcome is recorded so a
        // following plain read inside the window reuses it.
        let (addr, requests) =
            spawn_counting_server(200, "{\"Items\":[{\"Id\":\"e1\"}]}", 0);
        let (client, dir) = test_client("episodes-force");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 0,
            ..Default::default()
        };
        client
            .episodes(&http, &cfg, Some("s1"), None, true, None)
            .await
            .unwrap();
        client
            .episodes(&http, &cfg, Some("s1"), None, true, None)
            .await
            .unwrap();
        assert_eq!(requests.load(Ordering::Acquire), 2);
        client
            .episodes(&http, &cfg, Some("s1"), None, false, None)
            .await
            .unwrap();
        assert_eq!(requests.load(Ordering::Acquire), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn episodes_tier_ttl_is_one_day_others_stay_long() {
        // Only the season/episode roster ages in a day so
        // a new episode surfaces; item meta, lists and
        // resume keep their long tiers, and a smaller
        // configured api_days still caps every tier.
        let cfg = LocalCfg {
            api_days: 180,
            ..Default::default()
        };
        assert_eq!(LocalClient::tier_ttl(&cfg, "episodes"), 86400.0);
        assert_eq!(LocalClient::tier_ttl(&cfg, "meta"), 180.0 * 86400.0);
        assert_eq!(LocalClient::tier_ttl(&cfg, "list"), 30.0 * 86400.0);
        assert_eq!(LocalClient::tier_ttl(&cfg, "resume"), 7.0 * 86400.0);
        let cfg = LocalCfg {
            api_days: 0,
            ..Default::default()
        };
        assert_eq!(LocalClient::tier_ttl(&cfg, "episodes"), 0.0);
    }

    #[test]
    fn episode_is_tail_matches_last_by_id_or_source_item() {
        let eps = vec![
            json!({"Id": "e1"}),
            json!({"Id": "e2", "MediaSources": [{"ItemId": "alt2"}]}),
        ];
        assert!(episode_is_tail(&eps, "e2"));
        assert!(episode_is_tail(&eps, "alt2"));
        assert!(!episode_is_tail(&eps, "e1"));
        assert!(!episode_is_tail(&eps, "missing"));
        assert!(!episode_is_tail(&[], "e1"));
        assert!(!episode_is_tail(&eps, ""));
    }

    #[test]
    fn episode_is_tail_multi_version_rows_share_max_index() {
        // The final episode listed as two version rows:
        // both are the tail, so playing the non-last row
        // still force-refreshes for a just-landed next
        // episode.
        let eps = vec![
            json!({"Id": "e11", "IndexNumber": 11}),
            json!({"Id": "e12a", "IndexNumber": 12}),
            json!({"Id": "e12b", "IndexNumber": 12}),
        ];
        assert!(episode_is_tail(&eps, "e12a"));
        assert!(episode_is_tail(&eps, "e12b"));
        assert!(!episode_is_tail(&eps, "e11"));
        // Any row missing IndexNumber makes the maximum
        // untrustworthy, so the whole roster
        // conservatively falls back to last-row position
        // judgment.
        let eps =
            vec![json!({"Id": "e1", "IndexNumber": 1}), json!({"Id": "e2"})];
        assert!(episode_is_tail(&eps, "e2"));
        assert!(!episode_is_tail(&eps, "e1"));
    }

    #[test]
    fn tail_force_due_waits_one_hour() {
        assert!(!tail_force_due(-1.0));
        assert!(!tail_force_due(0.0));
        assert!(!tail_force_due(3599.0));
        assert!(tail_force_due(3600.0));
        assert!(tail_force_due(86400.0));
    }

    #[test]
    fn next_episode_beyond_picks_smallest_new_index() {
        let eps = vec![
            json!({"Id": "e12", "IndexNumber": 12}),
            json!({"Id": "e14", "IndexNumber": 14}),
            json!({"Id": "e13b", "IndexNumber": 13}),
            json!({"Id": "e13a", "IndexNumber": 13}),
            json!({"IndexNumber": 15}),
            json!({"Id": "e16"}),
        ];
        let (id, index) = next_episode_beyond(&eps, 12, Some(1)).unwrap();
        assert_eq!(index, 13);
        assert!(id == "e13a" || id == "e13b");
        assert_eq!(next_episode_beyond(&eps, 14, Some(1)), None);
        // Missing/virtual placeholders for an unaired
        // episode are not "newly released", and neither
        // is a row from another season.
        let placeholders = vec![
            json!({"Id": "e13m", "IndexNumber": 13,
                   "ParentIndexNumber": 1, "IsMissing": true}),
            json!({"Id": "e13v", "IndexNumber": 13,
                   "ParentIndexNumber": 1,
                   "LocationType": "Virtual"}),
            json!({"Id": "e13x", "IndexNumber": 13,
                   "ParentIndexNumber": 1, "IsVirtualItem": true}),
            json!({"Id": "s2e1", "IndexNumber": 13,
                   "ParentIndexNumber": 2}),
        ];
        assert_eq!(next_episode_beyond(&placeholders, 12, Some(1)), None);
        // The real E13 landing beside its placeholder wins.
        let mut landed = placeholders.clone();
        landed.push(json!({"Id": "e13", "IndexNumber": 13,
                           "ParentIndexNumber": 1}));
        assert_eq!(
            next_episode_beyond(&landed, 12, Some(1)),
            Some(("e13".to_owned(), 13))
        );
    }

    #[tokio::test]
    async fn tail_check_cache_first_then_one_forced_request() {
        // Roster on the server already has E13.
        let (addr, requests) = spawn_counting_server(
            200,
            "{\"Items\":[{\"Id\":\"e12\",\"IndexNumber\":12},\
             {\"Id\":\"e13\",\"IndexNumber\":13}]}",
            0,
        );
        let (client, dir) = test_client("tail-check");
        let server = format!("http://{addr}");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put(&server, entry.clone(), true);
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 180,
            ..LocalCfg::default()
        };
        let file = client.cache_file(
            &server,
            &entry,
            &episodes_cache_kind("100"),
            "Shows/100/Episodes",
            &p(&[
                ("UserId", "ua"),
                ("Fields", EPISODE_FIELDS),
                ("SeasonId", "200"),
            ]),
        );
        let stale_roster = json!({"Items": [{"Id": "e12", "IndexNumber": 12}]});
        async fn check(
            client: &LocalClient,
            http: &HttpClient,
            cfg: &LocalCfg,
            netloc: &str,
        ) -> Option<(String, String, String, i64)> {
            client
                .check_tail_new_episode(
                    http,
                    cfg,
                    "http",
                    netloc,
                    "ua",
                    "100",
                    "200",
                    Some(1),
                    12,
                )
                .await
        }
        let netloc = addr.to_string();
        // Fresh cache (<1h) without E13: gate holds, 0 requests.
        client.write_cache(
            &file,
            &stale_roster,
            client.attempt_generation(),
            now_epoch(),
        );
        assert_eq!(check(&client, &http, &cfg, &netloc).await, None);
        assert_eq!(requests.load(Ordering::Acquire), 0);
        // Cache aged past the gate: one forced request finds
        // E13. Age the file directly — write_cache stamps
        // fetched_at as now by design.
        let aged = now_epoch() - 7200.0;
        std::fs::write(
            &file,
            json!({"fetched_at": aged, "started_at": aged,
                   "data": stale_roster})
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            check(&client, &http, &cfg, &netloc).await,
            Some((server.clone(), "ua".to_owned(), "e13".to_owned(), 13))
        );
        assert_eq!(requests.load(Ordering::Acquire), 1);
        // The forced fetch refreshed the cache, so a repeat
        // check answers from cache with no new request.
        assert_eq!(
            check(&client, &http, &cfg, &netloc).await,
            Some((server.clone(), "ua".to_owned(), "e13".to_owned(), 13))
        );
        assert_eq!(requests.load(Ordering::Acquire), 1);
        // Unknown server (userscript playback): no match, 0.
        assert_eq!(
            client
                .check_tail_new_episode(
                    &http,
                    &cfg,
                    "http",
                    "elsewhere:8096",
                    "ua",
                    "100",
                    "200",
                    Some(1),
                    12,
                )
                .await,
            None
        );
        assert_eq!(requests.load(Ordering::Acquire), 1);
        // Right host, user id matching no stored entry:
        // no fallback to the stored account, 0 requests.
        assert_eq!(
            client
                .check_tail_new_episode(
                    &http,
                    &cfg,
                    "http",
                    &netloc,
                    "ub",
                    "100",
                    "200",
                    Some(1),
                    12,
                )
                .await,
            None
        );
        assert_eq!(requests.load(Ordering::Acquire), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn play_new_episode_gate_and_unknown_server() {
        let (state, _dir) = crate::state::test_helpers::test_state();
        let target = crate::sync_notify::NewEpisodePlayTarget {
            server: "http://elsewhere:8096".to_owned(),
            user_id: "ua".to_owned(),
            episode_id: "e13".to_owned(),
        };
        // Server no longer stored: 404, no fetch attempted.
        let err = super::play_new_episode(&state, &target).await.unwrap_err();
        assert_eq!(err.0, 404);
        // Failure released the gate reservation.
        assert_eq!(state.active_players.load(Ordering::Acquire), 0);
        // Player running: 409 gate wins even before the
        // server lookup, so a click mid-playback costs
        // zero server requests.
        state.active_players.store(1, Ordering::Release);
        let err = super::play_new_episode(&state, &target).await.unwrap_err();
        assert_eq!(err.0, 409);
        // Account switched on the stored server while the
        // toast waited: refuse rather than play under the
        // new account, and release the reservation.
        state.active_players.store(0, Ordering::Release);
        state.local.store.put(
            &target.server,
            json!({"user_id": "ub", "token": "tb"}),
            true,
        );
        let err = super::play_new_episode(&state, &target).await.unwrap_err();
        assert_eq!(err.0, 403);
        assert_eq!(state.active_players.load(Ordering::Acquire), 0);
        // Empty target user id never passes, even against
        // an entry whose user id is also empty.
        state.local.store.put(
            &target.server,
            json!({"user_id": "", "token": "tb"}),
            true,
        );
        let empty_target = crate::sync_notify::NewEpisodePlayTarget {
            user_id: String::new(),
            ..target.clone()
        };
        let err = super::play_new_episode(&state, &empty_target)
            .await
            .unwrap_err();
        assert_eq!(err.0, 403);
        assert_eq!(state.active_players.load(Ordering::Acquire), 0);
    }

    #[test]
    fn playback_entry_after_refetch_keeps_validated_account() {
        let validated = json!({"user_id": "ua", "token": "old"});
        // Same account, refreshed token: adopt fresh.
        let fresh = json!({"user_id": "UA", "token": "new"});
        assert_eq!(
            super::str_field(
                &super::playback_entry_after_refetch(
                    Some(fresh),
                    validated.clone(),
                ),
                "token",
            ),
            "new"
        );
        // Account switched mid-build: validated entry
        // stands, never old uid + new token.
        let switched = json!({"user_id": "ub", "token": "tb"});
        assert_eq!(
            super::str_field(
                &super::playback_entry_after_refetch(
                    Some(switched),
                    validated.clone(),
                ),
                "token",
            ),
            "old"
        );
        // Entry deleted mid-build: validated stands.
        assert_eq!(
            super::str_field(
                &super::playback_entry_after_refetch(None, validated),
                "token",
            ),
            "old"
        );
    }

    #[tokio::test]
    async fn toast_payload_failure_releases_reservation_exactly_once() {
        // The toast path's last step is
        // play_local_payload_reserved; a payload that
        // fails to deserialize must leave the count at
        // exactly 0 after the wrapper's single release
        // (previously both layers released, underflowing
        // the gate to permanent 409).
        let (state, _dir) = crate::state::test_helpers::test_state();
        let err = super::with_play_reservation(&state, || async {
            crate::routes::play::play_local_payload_reserved(&state, json!("x"))
        })
        .await
        .unwrap_err();
        assert_eq!(err.0, 500);
        assert_eq!(state.active_players.load(Ordering::Acquire), 0);
        // Gate is usable again, not wedged.
        assert!(state.try_reserve_play());
        state.release_play_reservation();
        assert_eq!(state.active_players.load(Ordering::Acquire), 0);
    }

    #[test]
    fn resolve_stored_server_never_falls_back_to_other_account() {
        // Same host, two accounts, plus a path-prefix
        // server: attribution must pick the exact
        // server+user or nothing — never the first
        // candidate on the host.
        let (client, dir) = test_client("resolve-strict");
        client.store.put(
            "https://host",
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        client.store.put(
            "https://host/jellyfin",
            json!({"user_id": "ub", "token": "tb"}),
            false,
        );
        let root = client.resolve_stored_server("https", "host", "ua").unwrap();
        assert_eq!(root.0, "https://host");
        // Default-port spelling of the same server+user.
        assert_eq!(
            client
                .resolve_stored_server("https", "host:443", "ua")
                .unwrap()
                .0,
            "https://host"
        );
        // Path prefix distinguishes the second server.
        assert_eq!(
            client
                .resolve_stored_server("https", "host/jellyfin", "ub")
                .unwrap()
                .0,
            "https://host/jellyfin"
        );
        // Right host, wrong user: no fallback to ua.
        assert!(
            client
                .resolve_stored_server("https", "host", "ub")
                .is_none()
        );
        assert!(
            client
                .resolve_stored_server("https", "host/jellyfin", "ua")
                .is_none()
        );
        // Unknown user and empty user resolve to nothing.
        assert!(
            client
                .resolve_stored_server("https", "host", "nobody")
                .is_none()
        );
        assert!(client.resolve_stored_server("https", "host", "").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn detail_roster_repeat_open_zero_button_two_requests() {
        // Within the episodes-tier TTL a repeat detail
        // open (seasons + episodes) costs no server
        // request; the detail refresh button forces
        // exactly those two, item meta and images
        // untouched.
        let (addr, requests) =
            spawn_counting_server(200, "{\"Items\":[{\"Id\":\"e1\"}]}", 0);
        let (client, dir) = test_client("detail-roster-refresh");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 180,
            ..Default::default()
        };
        for _ in 0..2 {
            client
                .seasons(&http, &cfg, Some("s1"), false, None)
                .await
                .unwrap();
            client
                .episodes(&http, &cfg, Some("s1"), Some("season1"), false, None)
                .await
                .unwrap();
        }
        assert_eq!(requests.load(Ordering::Acquire), 2);
        client
            .seasons(&http, &cfg, Some("s1"), true, None)
            .await
            .unwrap();
        client
            .episodes(&http, &cfg, Some("s1"), Some("season1"), true, None)
            .await
            .unwrap();
        assert_eq!(requests.load(Ordering::Acquire), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn nextup_force_bypasses_disk_cache() {
        // Continue-watching play force-fetches next-up: a
        // cached copy can survive a click that never played
        // while another client advances progress. With the
        // disk cache on, a plain read hits it, a forced read
        // really fetches (each time), and a plain read after
        // the forced ones adds no request. (The recording
        // server returns one payload, so this does not
        // distinguish refreshed cache content from the old
        // copy; the request counts are the claim. It also
        // pins what reached the wire: without LegacyNextUp
        // Emby returns an empty next-up for a series the
        // user has never started.)
        let body = "{\"Items\":[{\"Id\":\"e2\"}]}";
        let (addr, lines) = spawn_recording_server(body, body, body);
        let count = |lines: &Arc<Mutex<Vec<String>>>| {
            lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len()
        };
        let (client, dir) = test_client("nextup-force");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 30,
            ..Default::default()
        };
        client
            .next_up(&http, &cfg, Some("s1"), false)
            .await
            .unwrap();
        client
            .next_up(&http, &cfg, Some("s1"), false)
            .await
            .unwrap();
        assert_eq!(count(&lines), 1);
        client.next_up(&http, &cfg, Some("s1"), true).await.unwrap();
        assert_eq!(count(&lines), 2);
        client.next_up(&http, &cfg, Some("s1"), true).await.unwrap();
        assert_eq!(count(&lines), 3);
        client
            .next_up(&http, &cfg, Some("s1"), false)
            .await
            .unwrap();
        assert_eq!(count(&lines), 3);
        for line in lines.lock().unwrap().iter() {
            assert!(line.contains("/Shows/NextUp?"), "{line}");
            assert!(line.contains("SeriesId=s1"), "{line}");
            assert!(line.contains("LegacyNextUp=true"), "{line}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn has_usable_id_matches_page_and_play_api() {
        // Truthy on the page and valid downstream.
        assert!(has_usable_id(&json!({"Id": "285908"})));
        assert!(has_usable_id(&json!({"Id": 285908})));
        // Numeric 0 is falsy on the page (find(ep => ep.Id))
        // even though valid_id accepts it as "0".
        assert!(!has_usable_id(&json!({"Id": 0})));
        // Illegal strings fail the play API's own check.
        assert!(!has_usable_id(&json!({"Id": ""})));
        assert!(!has_usable_id(&json!({"Id": "a/b"})));
        assert!(!has_usable_id(&json!({"Id": "-1"})));
        assert!(!has_usable_id(&json!({})));
        assert!(!has_usable_id(&json!({"Id": null})));
    }

    #[test]
    fn first_unplayed_episode_picks_series_start() {
        let ep = |id: &str, season: i64, index: i64, played: bool| {
            json!({"Id": id, "Type": "Episode",
                   "Path": format!("/{id}.mkv"),
                   "ParentIndexNumber": season,
                   "IndexNumber": index,
                   "UserData": {"Played": played}})
        };
        let pick = |items: Vec<Value>| {
            first_unplayed_episode(&json!({"Items": items})).and_then(|ep| {
                ep.get("Id").and_then(Value::as_str).map(str::to_owned)
            })
        };
        // Never started, server order shuffled: S1E1 wins,
        // specials do not pre-empt the regular season.
        assert_eq!(
            pick(vec![
                ep("s0e1", 0, 1, false),
                ep("s1e2", 1, 2, false),
                ep("s1e1", 1, 1, false),
            ]),
            Some("s1e1".to_string())
        );
        // An E0 inside a regular season is the start.
        assert_eq!(
            pick(vec![ep("s1e1", 1, 1, false), ep("s1e0", 1, 0, false)]),
            Some("s1e0".to_string())
        );
        // Played and explicitly missing (Virtual) episodes
        // are skipped.
        let mut missing = ep("s1e2", 1, 2, false);
        set_field(&mut missing, "LocationType", json!("Virtual"));
        assert_eq!(
            pick(vec![
                ep("s1e1", 1, 1, true),
                missing,
                ep("s1e3", 1, 3, false),
            ]),
            Some("s1e3".to_string())
        );
        // The other explicit missing markers skip too.
        for key in ["IsMissing", "IsVirtualItem"] {
            let mut flagged = ep("s1e1", 1, 1, false);
            set_field(&mut flagged, key, json!(true));
            assert_eq!(
                pick(vec![flagged, ep("s1e2", 1, 2, false)]),
                Some("s1e2".to_string()),
                "{key}"
            );
        }
        // A missing Type stays compatible (only a present
        // non-Episode Type is skipped).
        let mut untyped = ep("s1e1", 1, 1, false);
        untyped.as_object_mut().unwrap().remove("Type");
        assert_eq!(
            pick(vec![untyped, ep("s1e2", 1, 2, false)]),
            Some("s1e1".to_string())
        );
        // No Path alone is not missing: a remote episode
        // PlaybackInfo can resolve stays a candidate.
        let mut remote = ep("s1e1", 1, 1, false);
        remote.as_object_mut().unwrap().remove("Path");
        set_field(&mut remote, "LocationType", json!("Remote"));
        assert_eq!(
            pick(vec![remote, ep("s1e2", 1, 2, false)]),
            Some("s1e1".to_string())
        );
        // Specials-only series still plays; finished series
        // stays empty so the page opens the detail view.
        assert_eq!(
            pick(vec![ep("s0e2", 0, 2, false), ep("s0e1", 0, 1, false)]),
            Some("s0e1".to_string())
        );
        assert_eq!(pick(vec![ep("s1e1", 1, 1, true)]), None);
        assert_eq!(pick(vec![]), None);
        // A season entry in a malformed list is not playable;
        // episodes without a Type are still accepted.
        let mut season = ep("season1", 1, 0, false);
        set_field(&mut season, "Type", json!("Season"));
        assert_eq!(
            pick(vec![season, ep("s1e1", 1, 1, false)]),
            Some("s1e1".to_string())
        );
    }

    #[tokio::test]
    async fn nextup_empty_falls_back_to_first_unplayed() {
        // Real Emby observed returning an empty next-up for a
        // never-started series even with LegacyNextUp: the
        // empty result resolves from the episode list (one
        // extra fresh request), while an all-played series
        // stays empty. Non-empty next-up pays nothing extra
        // (pinned by nextup_force_bypasses_disk_cache).
        let episodes = "{\"Items\":[\
            {\"Id\":\"e2\",\"Path\":\"/e2.mkv\",\
             \"ParentIndexNumber\":1,\"IndexNumber\":2,\
             \"UserData\":{\"Played\":false}},\
            {\"Id\":\"e1\",\"Path\":\"/e1.mkv\",\
             \"ParentIndexNumber\":1,\"IndexNumber\":1,\
             \"UserData\":{\"Played\":false}}]}";
        let (addr, lines) =
            spawn_recording_server("{\"Items\":[]}", "{}", episodes);
        let (client, dir) = test_client("nextup-fallback");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg::default();
        let data = client.next_up(&http, &cfg, Some("s1"), true).await.unwrap();
        assert_eq!(
            field(elem(field(&data, "items"), 0), "Id").as_str(),
            Some("e1")
        );
        let sent = lines.lock().unwrap().clone();
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert!(at(&sent, 0).contains("/Shows/NextUp?"), "{}", at(&sent, 0));
        assert!(
            at(&sent, 1).contains("/Shows/s1/Episodes?"),
            "{}",
            at(&sent, 1)
        );
        assert!(
            at(&sent, 1).contains("EnableUserData=true"),
            "{}",
            at(&sent, 1)
        );
        let _ = std::fs::remove_dir_all(&dir);

        // All played: still empty, detail view opens.
        let played = "{\"Items\":[{\"Id\":\"e1\",\
            \"Path\":\"/e1.mkv\",\"ParentIndexNumber\":1,\
            \"IndexNumber\":1,\
            \"UserData\":{\"Played\":true}}]}";
        let (addr, _lines) =
            spawn_recording_server("{\"Items\":[]}", "{}", played);
        let (client, dir) = test_client("nextup-fallback-played");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let data = client.next_up(&http, &cfg, Some("s1"), true).await.unwrap();
        assert_eq!(field(&data, "items").as_array().unwrap().len(), 0);
        let _ = std::fs::remove_dir_all(&dir);

        // A next-up entry without a usable Id plays nothing
        // on the page, so it falls back the same way.
        let (addr, lines) =
            spawn_recording_server("{\"Items\":[{}]}", "{}", episodes);
        let (client, dir) = test_client("nextup-fallback-noid");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let data = client.next_up(&http, &cfg, Some("s1"), true).await.unwrap();
        assert_eq!(
            field(elem(field(&data, "items"), 0), "Id").as_str(),
            Some("e1")
        );
        assert_eq!(lines.lock().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn hide_drops_nextup_attempt() {
        // Next-up coalesces like everything else, so hiding
        // must drop its recorded attempt (and gate in-flight
        // write-back via the generation bump) or the pre-hide
        // payload would replay inside the window.
        let (addr, requests) =
            spawn_counting_server(200, "{\"Items\":[{\"Id\":\"e2\"}]}", 0);
        let (client, dir) = test_client("hide-nextup-attempt");
        let server = format!("http://{addr}");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put(&server, entry.clone(), true);
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 0,
            ..Default::default()
        };
        client
            .next_up(&http, &cfg, Some("s1"), false)
            .await
            .unwrap();
        client
            .next_up(&http, &cfg, Some("s1"), false)
            .await
            .unwrap();
        assert_eq!(requests.load(Ordering::Acquire), 1);
        client.finish_hide(&server, &entry, "e1", Some("s1"));
        client
            .next_up(&http, &cfg, Some("s1"), false)
            .await
            .unwrap();
        assert_eq!(requests.load(Ordering::Acquire), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn resume_concurrent_failure_merges_into_one_request() {
        // Counting HTTP server that always 500s, slowly
        // enough for the second caller to queue on the fetch
        // lock. Old behavior: the waiter repeated the fetch
        // (2 requests). Merged: it replays the recorded
        // failure (1 request).
        let (addr, requests) = spawn_counting_server(500, "{}", 300);
        let (client, dir) = test_client("attempt-concurrent");
        let server = format!("http://{addr}");
        client.store.put(
            &server,
            json!({"user_id": "ua", "token": "ta"}),
            true,
        );
        let http = HttpClient::new().expect("http client");
        let cfg = LocalCfg {
            api_days: 0,
            ..Default::default()
        };
        let (a, b) = tokio::join!(
            client.resume(&http, &cfg, None, ResumeFetch::Home, 0.0, None),
            client.resume(&http, &cfg, None, ResumeFetch::Home, 0.0, None),
        );
        assert_eq!(a.unwrap_err().status, 502);
        assert_eq!(b.unwrap_err().status, 502);
        assert_eq!(requests.load(Ordering::Acquire), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write_resume_cache(
        client: &LocalClient,
        server: &str,
        entry: &Value,
    ) -> PathBuf {
        let file = client.cache_file(
            server,
            entry,
            "resume",
            "resume",
            &p(&[("Limit", "24")]),
        );
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let payload = json!({
            "fetched_at": now_epoch(),
            "data": {"Items": [{"Id": "a"}, {"Id": "b"}],
                     "TotalRecordCount": 2},
        });
        std::fs::write(&file, payload.to_string()).unwrap();
        file
    }

    fn failing_write(_: &Path, _: &Value) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::StorageFull,
            "injected",
        ))
    }

    fn failing_remove(_: &Path) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "injected",
        ))
    }

    #[test]
    fn scrub_write_failure_deletes_cache_file() {
        let (client, dir) = test_client("scrub-delete");
        let entry = json!({"user_id": "ua", "token": "ta"});
        let file = write_resume_cache(&client, "https://a", &entry);
        client.note_hidden_resume("https://a", &entry, "b");
        client.scrub_resume_cache_with(
            "https://a",
            &entry,
            "b",
            failing_write,
            |file| std::fs::remove_file(file),
        );
        // Deleted, so the next redraw refetches clean data
        // instead of resurrecting b from the stale file once
        // the hidden memory expires. No pin needed.
        assert!(!file.exists());
        let map = client.hidden_resume.lock().unwrap();
        let list = map.get(&LocalClient::prefix("https://a", &entry)).unwrap();
        assert_eq!(list.len(), 1);
        assert!(!list.first().unwrap().2);
        drop(map);
        // Success path unchanged: file rewritten in place,
        // item gone, fetched_at preserved.
        let file = write_resume_cache(&client, "https://a", &entry);
        let (fetched, _) = client.read_cache(&file).unwrap();
        client.scrub_resume_cache("https://a", &entry, "b");
        let (fetched2, data) = client.read_cache(&file).unwrap();
        assert_eq!(fetched, fetched2);
        assert_eq!(data.get("Items").unwrap(), &json!([{"Id": "a"}]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scrub_delete_failure_pins_hidden_past_ttl() {
        let (client, dir) = test_client("scrub-pin");
        let entry = json!({"user_id": "ua", "token": "ta"});
        let file = write_resume_cache(&client, "https://a", &entry);
        client.note_hidden_resume("https://a", &entry, "b");
        client.note_hidden_resume("https://a", &entry, "c");
        client.scrub_resume_cache_with(
            "https://a",
            &entry,
            "b",
            failing_write,
            failing_remove,
        );
        assert!(file.exists());
        let prefix = LocalClient::prefix("https://a", &entry);
        {
            let map = client.hidden_resume.lock().unwrap();
            let list = map.get(&prefix).unwrap();
            assert!(list.iter().any(|(id, _, pinned)| id == "b" && *pinned));
            assert!(list.iter().any(|(id, _, pinned)| id == "c" && !pinned));
        }
        // Age both entries far past the TTL: pinned b still
        // filters stale cache data, unpinned c is forgotten.
        {
            let mut map = client.hidden_resume.lock().unwrap();
            for e in map.get_mut(&prefix).unwrap() {
                e.1 = now_epoch() - 10_000.0;
            }
        }
        // Another server's prefix is unaffected by the pin.
        let other = LocalClient::prefix("https://other", &entry);
        let mut payload = json!({"Items": [{"Id": "b"}]});
        assert!(
            client
                .apply_hidden_resume(&other, &mut payload, now_epoch(), false)
                .is_empty()
        );
        assert_eq!(payload.get("Items").unwrap(), &json!([{"Id": "b"}]));
        let mut stale =
            json!({"Items": [{"Id": "b"}, {"Id": "c"}], "TotalRecordCount": 2});
        let scrubbed =
            client.apply_hidden_resume(&prefix, &mut stale, now_epoch(), false);
        assert_eq!(scrubbed, ["b"]);
        assert_eq!(stale.get("Items").unwrap(), &json!([{"Id": "c"}]));
        // A fresh server response still listing b means it was
        // resumed elsewhere: restored clears even the pin.
        let mut fresh = json!({"Items": [{"Id": "b"}]});
        let scrubbed =
            client.apply_hidden_resume(&prefix, &mut fresh, now_epoch(), true);
        assert!(scrubbed.is_empty());
        assert_eq!(fresh.get("Items").unwrap(), &json!([{"Id": "b"}]));
        let map = client.hidden_resume.lock().unwrap();
        assert!(map.get(&prefix).unwrap().is_empty());
        drop(map);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write_played_cache(
        client: &LocalClient,
        server: &str,
        entry: &Value,
        kind: &str,
        path: &str,
        data: Value,
    ) -> PathBuf {
        // Item files must land at the exact filename the
        // detail fetch writes (path + DETAIL_FIELDS), since
        // the scrub names them exactly instead of scanning.
        let params = if kind == "item" {
            p(&[("Fields", DETAIL_FIELDS)])
        } else {
            p(&[])
        };
        // Episodes fixtures land at the series-hashed name
        // episodes_for writes: Shows/{series}/Episodes.
        let kind_owned;
        let kind = if kind == "episodes" {
            let series = path
                .strip_prefix("Shows/")
                .and_then(|rest| rest.split('/').next())
                .unwrap_or_default();
            kind_owned = episodes_cache_kind(series);
            &kind_owned
        } else {
            kind
        };
        let file = client.cache_file(server, entry, kind, path, &params);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let payload = json!({
            "fetched_at": 1000.0,
            "started_at": 900.0,
            "data": data,
        });
        std::fs::write(&file, payload.to_string()).unwrap();
        file
    }

    fn played_playback(
        netloc: &str,
        user_id: &str,
        item_id: &str,
        index: i64,
    ) -> PlaybackData {
        PlaybackData {
            scheme: "https".into(),
            netloc: netloc.into(),
            user_id: user_id.into(),
            item_id: item_id.into(),
            item_type: "Episode".into(),
            series_id: "s1".into(),
            season_number: Some(1),
            index: Some(index),
            ..Default::default()
        }
    }

    fn played_entry<'a>(
        data: &'a PlaybackData,
        completed: bool,
        played_marked: bool,
    ) -> SyncEntry<'a> {
        SyncEntry {
            stop_sec: 1400,
            progress: 97.0,
            completed,
            played_marked,
            data,
        }
    }

    #[test]
    fn played_marks_patch_episodes_and_item_caches() {
        let (client, dir) = test_client("played-patch");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put("https://a", entry.clone(), true);
        let episodes = write_played_cache(
            &client,
            "https://a",
            &entry,
            "episodes",
            "Shows/s1/Episodes",
            json!({"Items": [
                {"Id": "ep7", "SeriesId": "s1",
                 "ParentIndexNumber": 1, "IndexNumber": 7,
                 "UserData": {"Played": false,
                              "PlaybackPositionTicks": 123}},
                {"Id": "ep8canon", "SeriesId": "s1",
                 "ParentIndexNumber": 1, "IndexNumber": 8,
                 "MediaSources": [{"Id": "src8", "ItemId": "ep8alt"}],
                 "UserData": {"Played": false,
                              "PlaybackPositionTicks": 5}},
                {"Id": "ep9", "SeriesId": "s1",
                 "ParentIndexNumber": 1, "IndexNumber": 9,
                 "UserData": {"Played": false,
                              "PlaybackPositionTicks": 9}},
            ], "TotalRecordCount": 3}),
        );
        let item = write_played_cache(
            &client,
            "https://a",
            &entry,
            "item",
            "Users/ua/Items/ep7",
            json!({"Id": "ep7",
                   "UserData": {"Played": false,
                                "PlaybackPositionTicks": 123}}),
        );
        // Ep7 played as itself; ep8 played as its alternate
        // version item, which the canonical row only carries
        // inside MediaSources.
        let ep7 = played_playback("a", "ua", "ep7", 7);
        let ep8 = played_playback("a", "ua", "ep8alt", 8);
        client.apply_played_marks(&[
            played_entry(&ep7, true, true),
            played_entry(&ep8, true, true),
        ]);
        let (fetched, data) = client.read_cache(&episodes).unwrap();
        assert_eq!(fetched, 1000.0);
        assert_eq!(client.read_cache_stamps(&episodes), Some((1000.0, 900.0)));
        let items = data.get("Items").unwrap().as_array().unwrap();
        let ud =
            |i: usize| items.get(i).unwrap().get("UserData").unwrap().clone();
        assert_eq!(ud(0), json!({"Played": true, "PlaybackPositionTicks": 0}));
        assert_eq!(ud(1), json!({"Played": true, "PlaybackPositionTicks": 0}));
        // The unwatched next episode is untouched.
        assert_eq!(ud(2), json!({"Played": false, "PlaybackPositionTicks": 9}));
        let (_, item_data) = client.read_cache(&item).unwrap();
        assert_eq!(
            item_data.get("UserData").unwrap(),
            &json!({"Played": true, "PlaybackPositionTicks": 0})
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn played_scrub_write_failure_deletes_cache_file() {
        let (client, dir) = test_client("played-write-fail");
        let entry = json!({"user_id": "ua", "token": "ta"});
        let file = write_played_cache(
            &client,
            "https://a",
            &entry,
            "episodes",
            "Shows/s1/Episodes",
            json!({"Items": [
                {"Id": "ep7", "SeriesId": "s1",
                 "ParentIndexNumber": 1, "IndexNumber": 7,
                 "UserData": {"Played": false,
                              "PlaybackPositionTicks": 123}},
            ]}),
        );
        let group = PlayedGroup {
            server: "https://a".into(),
            entry: entry.clone(),
            marked: [id_key(&Value::String("ep7".into()))].into(),
            marked_episodes: vec![(
                id_key(&Value::String("ep7".into())),
                id_key(&Value::String("s1".into())),
                Some(1),
                Some(7),
            )],
            marked_raw: vec!["ep7".into()],
            ..PlayedGroup::default()
        };
        client.process_played_group_with(&group, failing_write, |file| {
            std::fs::remove_file(file)
        });
        // Deleted, so the next detail open refetches server
        // truth instead of serving the stale unplayed row.
        assert!(!file.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn completed_unmarked_targeted_invalidation() {
        let (client, dir) = test_client("played-invalidate");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put("https://a", entry.clone(), true);
        let ep_row = |id: &str, series: &str, index: i64| {
            json!({"Id": id, "SeriesId": series,
                   "ParentIndexNumber": 1, "IndexNumber": index,
                   "UserData": {"Played": false,
                                "PlaybackPositionTicks": 7}})
        };
        // s1 holds ep7 (will be confirmed-marked) and ep8
        // (completed, mark unconfirmed); s2 and the ep9 item
        // detail are unrelated collateral candidates.
        let episodes_s1 = write_played_cache(
            &client,
            "https://a",
            &entry,
            "episodes",
            "Shows/s1/Episodes",
            json!({"Items": [ep_row("ep7", "s1", 7),
                             ep_row("ep8", "s1", 8)]}),
        );
        let episodes_s2 = write_played_cache(
            &client,
            "https://a",
            &entry,
            "episodes",
            "Shows/s2/Episodes",
            json!({"Items": [ep_row("other7", "s2", 7)]}),
        );
        // Same series, other season: the series-hash name
        // filter opens and parses this file, but it holds
        // no unconfirmed slot or id — targeted
        // invalidation must retain it. (The s2 file above
        // is never opened, so it cannot guard against
        // delete-on-open widening.)
        let episodes_s1_season2 = write_played_cache(
            &client,
            "https://a",
            &entry,
            "episodes",
            "Shows/s1/Episodes-season2",
            json!({"Items": [
                {"Id": "ep207", "SeriesId": "s1",
                 "ParentIndexNumber": 2, "IndexNumber": 7,
                 "UserData": {"Played": false,
                              "PlaybackPositionTicks": 7}},
            ]}),
        );
        let item_ep7 = write_played_cache(
            &client,
            "https://a",
            &entry,
            "item",
            "Users/ua/Items/ep7",
            json!({"Id": "ep7",
                   "UserData": {"Played": false,
                                "PlaybackPositionTicks": 7}}),
        );
        let item_ep8 = write_played_cache(
            &client,
            "https://a",
            &entry,
            "item",
            "Users/ua/Items/ep8",
            json!({"Id": "ep8",
                   "UserData": {"Played": false,
                                "PlaybackPositionTicks": 7}}),
        );
        let item_ep9 = write_played_cache(
            &client,
            "https://a",
            &entry,
            "item",
            "Users/ua/Items/ep9",
            json!({"Id": "ep9",
                   "UserData": {"Played": false,
                                "PlaybackPositionTicks": 7}}),
        );
        let seasons = write_played_cache(
            &client,
            "https://a",
            &entry,
            "seasons",
            "Shows/s1/Seasons",
            json!({"Items": []}),
        );
        // Below threshold: nothing happens.
        let partial = played_playback("a", "ua", "ep7", 7);
        client.apply_played_marks(&[played_entry(&partial, false, false)]);
        assert!(episodes_s1.exists() && item_ep7.exists());
        // Unknown server, Plex, and another user on the same
        // server are all skipped even when completed.
        let unknown = played_playback("unknown", "ua", "ep8", 8);
        let mut plex = played_playback("a", "ua", "ep8", 8);
        plex.server = etlp_core::Server::Plex;
        let other_user = played_playback("a", "ub", "ep8", 8);
        client.apply_played_marks(&[
            played_entry(&unknown, true, false),
            played_entry(&plex, true, false),
            played_entry(&other_user, true, false),
        ]);
        assert!(episodes_s1.exists() && item_ep8.exists());
        // One confirmed mark + one unconfirmed completion in
        // the same group: the marked episode's item detail
        // still scrubs, only files holding the unconfirmed
        // episode (s1 list, ep8 item) are invalidated, and
        // unrelated files survive untouched.
        let ep7 = played_playback("a", "ua", "ep7", 7);
        let ep8 = played_playback("a", "ua", "ep8", 8);
        client.apply_played_marks(&[
            played_entry(&ep7, true, true),
            played_entry(&ep8, true, false),
        ]);
        assert!(!episodes_s1.exists(), "holds unconfirmed ep8");
        assert!(!item_ep8.exists(), "unconfirmed item detail");
        assert!(episodes_s2.exists(), "unrelated series untouched");
        assert!(
            episodes_s1_season2.exists(),
            "same series other season retained despite being opened"
        );
        let (_, season2_data) =
            client.read_cache(&episodes_s1_season2).unwrap();
        assert_eq!(
            season2_data
                .get("Items")
                .unwrap()
                .as_array()
                .unwrap()
                .first()
                .unwrap()
                .get("UserData")
                .unwrap(),
            &json!({"Played": false, "PlaybackPositionTicks": 7}),
            "other season row untouched"
        );
        assert!(item_ep9.exists(), "unrelated item untouched");
        assert!(seasons.exists(), "other kinds untouched");
        let (_, item_data) = client.read_cache(&item_ep7).unwrap();
        assert_eq!(
            item_data.get("UserData").unwrap(),
            &json!({"Played": true, "PlaybackPositionTicks": 0}),
            "marked sibling still scrubbed in a mixed group"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn played_supersede_alternate_identity_scrubs_not_deletes() {
        // Same episode, two identities: one session completed
        // it without a confirmed mark, another marked it.
        // The slot supersede must drop the unconfirmed
        // identity as well, or the episodes/item files are
        // deleted for holding the unconfirmed id instead of
        // scrubbed by the confirmed mark. Both directions:
        // unconfirmed canonical + marked alternate, and
        // unconfirmed alternate + marked canonical.
        for (name, unconfirmed_id, marked_id) in [
            ("played-supersede-a", "ep8canon", "ep8alt"),
            ("played-supersede-b", "ep8alt", "ep8canon"),
        ] {
            let (client, dir) = test_client(name);
            let entry = json!({"user_id": "ua", "token": "ta"});
            client.store.put("https://a", entry.clone(), true);
            let episodes = write_played_cache(
                &client,
                "https://a",
                &entry,
                "episodes",
                "Shows/s1/Episodes",
                json!({"Items": [
                    {"Id": "ep8canon", "SeriesId": "s1",
                     "ParentIndexNumber": 1, "IndexNumber": 8,
                     "MediaSources": [{"Id": "src8",
                                       "ItemId": "ep8alt"}],
                     "UserData": {"Played": false,
                                  "PlaybackPositionTicks": 5}},
                ]}),
            );
            let item = write_played_cache(
                &client,
                "https://a",
                &entry,
                "item",
                "Users/ua/Items/ep8canon",
                json!({"Id": "ep8canon",
                       "MediaSources": [{"Id": "src8",
                                         "ItemId": "ep8alt"}],
                       "UserData": {"Played": false,
                                    "PlaybackPositionTicks": 5}}),
            );
            let unconfirmed = played_playback("a", "ua", unconfirmed_id, 8);
            let marked = played_playback("a", "ua", marked_id, 8);
            client.apply_played_marks(&[
                played_entry(&unconfirmed, true, false),
                played_entry(&marked, true, true),
            ]);
            assert!(
                episodes.exists(),
                "{name}: episodes scrubbed, not deleted"
            );
            let (_, data) = client.read_cache(&episodes).unwrap();
            assert_eq!(
                data.get("Items")
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .first()
                    .unwrap()
                    .get("UserData")
                    .unwrap(),
                &json!({"Played": true, "PlaybackPositionTicks": 0}),
                "{name}: row ticked by the confirmed mark"
            );
            assert!(item.exists(), "{name}: item scrubbed, not deleted");
            let (_, item_data) = client.read_cache(&item).unwrap();
            assert_eq!(
                item_data.get("UserData").unwrap(),
                &json!({"Played": true, "PlaybackPositionTicks": 0}),
                "{name}: header ticked by the confirmed mark"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
        // Same index in another season is a different
        // episode: its confirmed mark supersedes nothing,
        // so the unconfirmed season-1 completion still
        // invalidates the file holding it.
        let (client, dir) = test_client("played-supersede-season");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put("https://a", entry.clone(), true);
        let episodes = write_played_cache(
            &client,
            "https://a",
            &entry,
            "episodes",
            "Shows/s1/Episodes",
            json!({"Items": [
                {"Id": "ep8canon", "SeriesId": "s1",
                 "ParentIndexNumber": 1, "IndexNumber": 8,
                 "MediaSources": [{"Id": "src8",
                                   "ItemId": "ep8alt"}],
                 "UserData": {"Played": false,
                              "PlaybackPositionTicks": 5}},
            ]}),
        );
        let unconfirmed = played_playback("a", "ua", "ep8canon", 8);
        let mut marked_other_season = played_playback("a", "ua", "ep8alt", 8);
        marked_other_season.season_number = Some(2);
        client.apply_played_marks(&[
            played_entry(&unconfirmed, true, false),
            played_entry(&marked_other_season, true, true),
        ]);
        assert!(
            !episodes.exists(),
            "other-season mark does not supersede; file invalidated"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn played_dual_identity_same_batch_keeps_episodes_file() {
        // One settlement marks the same episode under both
        // its canonical and alternate identities. The row
        // carries both (Id + MediaSources ItemId), so both
        // keys must count as recognized: recording only the
        // first match leaves the alternate slot looking
        // stale and deletes the file just patched.
        let (client, dir) = test_client("played-dual-identity");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put("https://a", entry.clone(), true);
        let episodes = write_played_cache(
            &client,
            "https://a",
            &entry,
            "episodes",
            "Shows/s1/Episodes",
            json!({"Items": [
                {"Id": "ep7canon", "SeriesId": "s1",
                 "ParentIndexNumber": 1, "IndexNumber": 7,
                 "MediaSources": [{"Id": "src7",
                                   "ItemId": "ep7alt"}],
                 "UserData": {"Played": false,
                              "PlaybackPositionTicks": 5}},
            ]}),
        );
        let canon = played_playback("a", "ua", "ep7canon", 7);
        let alt = played_playback("a", "ua", "ep7alt", 7);
        client.apply_played_marks(&[
            played_entry(&canon, true, true),
            played_entry(&alt, true, true),
        ]);
        assert!(
            episodes.exists(),
            "dual-identity mark keeps the patched episodes file"
        );
        let (_, data) = client.read_cache(&episodes).unwrap();
        assert_eq!(
            data.get("Items")
                .unwrap()
                .as_array()
                .unwrap()
                .first()
                .unwrap()
                .get("UserData")
                .unwrap(),
            &json!({"Played": true, "PlaybackPositionTicks": 0}),
            "row ticked"
        );
        let _ = std::fs::remove_dir_all(&dir);

        // Genuine stale detection is preserved: a marked
        // slot whose identity appears nowhere on the row
        // still deletes the file for a refetch.
        let (client, dir) = test_client("played-stale-identity");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put("https://a", entry.clone(), true);
        let episodes = write_played_cache(
            &client,
            "https://a",
            &entry,
            "episodes",
            "Shows/s1/Episodes",
            json!({"Items": [
                {"Id": "ep7canon", "SeriesId": "s1",
                 "ParentIndexNumber": 1, "IndexNumber": 7,
                 "UserData": {"Played": false,
                              "PlaybackPositionTicks": 5}},
            ]}),
        );
        let unknown = played_playback("a", "ua", "ep7unknown", 7);
        client.apply_played_marks(&[played_entry(&unknown, true, true)]);
        assert!(
            !episodes.exists(),
            "unrecognized identity at the marked slot still deletes"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn played_slot_canonical_item_deleted_when_identity_unlisted() {
        // The episodes row slot-matches the played alternate
        // version and names the canonical item file, but the
        // canonical detail payload may not list the alternate
        // ItemId (MediaSources not aggregated). Identity
        // matching then cannot scrub that header: delete it
        // for a refetch instead of leaving it stale to TTL,
        // for both unconfirmed and confirmed alternate marks.
        // Aggregated payloads scrub and keep, and a marked
        // canonical identity wins over the slot delete even
        // when an unconfirmed alternate was superseded. An
        // already-terminal header (Played, no resume
        // position) is spared the slot delete — the target
        // state is already cached — but a nonzero position
        // is not terminal, and an unconfirmed identity
        // listed in the payload still deletes outright.
        // (name, item lists alt id, entries, episodes kept,
        //  item kept, header UserData, expected header)
        type Case<'a> = (
            &'a str,
            bool,
            &'a [(&'a str, bool)],
            bool,
            bool,
            Value,
            Option<Value>,
        );
        let unplayed = json!({"Played": false,
                              "PlaybackPositionTicks": 5});
        let ticked = json!({"Played": true,
                            "PlaybackPositionTicks": 0});
        let cases: [Case<'_>; 8] = [
            // (a) unconfirmed alt, unlisted: both deleted.
            (
                "played-slot-canon-a",
                false,
                &[("ep8alt", false)],
                false,
                false,
                unplayed.clone(),
                None,
            ),
            // (b) marked alt, unlisted: row ticked+kept,
            // canonical item deleted.
            (
                "played-slot-canon-b",
                false,
                &[("ep8alt", true)],
                true,
                false,
                unplayed.clone(),
                None,
            ),
            // (c) marked alt, aggregated: item scrubbed+kept.
            (
                "played-slot-canon-c",
                true,
                &[("ep8alt", true)],
                true,
                true,
                unplayed.clone(),
                Some(ticked.clone()),
            ),
            // (d) supersede: unconfirmed alt + marked canon,
            // unlisted alt: item scrubbed by canon identity.
            (
                "played-slot-canon-d",
                false,
                &[("ep8alt", false), ("ep8canon", true)],
                true,
                true,
                unplayed,
                Some(ticked.clone()),
            ),
            // (e) marked alt, unlisted, header already
            // terminal (position absent): item kept as-is.
            (
                "played-slot-canon-e",
                false,
                &[("ep8alt", true)],
                true,
                true,
                json!({"Played": true}),
                Some(json!({"Played": true})),
            ),
            // (f) unconfirmed alt, unlisted, header already
            // terminal (position 0): episodes deleted for
            // the unconfirmed row, item kept as-is.
            (
                "played-slot-canon-f",
                false,
                &[("ep8alt", false)],
                false,
                true,
                ticked.clone(),
                Some(ticked),
            ),
            // (g) marked alt, unlisted, header Played but
            // with a resume position: not terminal, deleted.
            (
                "played-slot-canon-g",
                false,
                &[("ep8alt", true)],
                true,
                false,
                json!({"Played": true,
                       "PlaybackPositionTicks": 5}),
                None,
            ),
            // (h) unconfirmed alt listed in the payload:
            // identity deletion wins even over a terminal
            // header (guard covers the slot branch only).
            (
                "played-slot-canon-h",
                true,
                &[("ep8alt", false)],
                false,
                false,
                json!({"Played": true,
                       "PlaybackPositionTicks": 0}),
                None,
            ),
        ];
        for (
            name,
            aggregated,
            marks,
            episodes_kept,
            item_kept,
            header,
            expected_header,
        ) in cases
        {
            let (client, dir) = test_client(name);
            let entry = json!({"user_id": "ua", "token": "ta"});
            client.store.put("https://a", entry.clone(), true);
            let episodes = write_played_cache(
                &client,
                "https://a",
                &entry,
                "episodes",
                "Shows/s1/Episodes",
                json!({"Items": [
                    {"Id": "ep8canon", "SeriesId": "s1",
                     "ParentIndexNumber": 1, "IndexNumber": 8,
                     "MediaSources": [{"Id": "src8",
                                       "ItemId": "ep8alt"}],
                     "UserData": {"Played": false,
                                  "PlaybackPositionTicks": 5}},
                ]}),
            );
            let item_sources = if aggregated {
                json!([{"Id": "src8", "ItemId": "ep8alt"}])
            } else {
                json!([{"Id": "src8", "ItemId": "ep8other"}])
            };
            let item = write_played_cache(
                &client,
                "https://a",
                &entry,
                "item",
                "Users/ua/Items/ep8canon",
                json!({"Id": "ep8canon",
                       "MediaSources": item_sources,
                       "UserData": header}),
            );
            let playbacks: Vec<PlaybackData> = marks
                .iter()
                .map(|(id, _)| played_playback("a", "ua", id, 8))
                .collect();
            let entries: Vec<SyncEntry<'_>> = playbacks
                .iter()
                .zip(marks.iter())
                .map(|(data, (_, marked))| played_entry(data, true, *marked))
                .collect();
            client.apply_played_marks(&entries);
            assert_eq!(
                episodes.exists(),
                episodes_kept,
                "{name}: episodes kept={episodes_kept}"
            );
            assert_eq!(
                item.exists(),
                item_kept,
                "{name}: canonical item kept={item_kept}"
            );
            if episodes_kept {
                let (_, data) = client.read_cache(&episodes).unwrap();
                assert_eq!(
                    data.get("Items")
                        .unwrap()
                        .as_array()
                        .unwrap()
                        .first()
                        .unwrap()
                        .get("UserData")
                        .unwrap(),
                    &json!({"Played": true,
                            "PlaybackPositionTicks": 0}),
                    "{name}: row ticked"
                );
            }
            if let Some(expected) = &expected_header {
                let (_, item_data) = client.read_cache(&item).unwrap();
                assert_eq!(
                    item_data.get("UserData").unwrap(),
                    expected,
                    "{name}: header as expected, not merely kept"
                );
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn played_version_bumps_on_mark_intent() {
        let (client, dir) = test_client("played-version");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put("https://a", entry.clone(), true);
        let version = || client.played_version.load(Ordering::Acquire);
        let v0 = version();
        // Below threshold and unknown-server entries carry no
        // intent for a resolved server: no signal.
        let partial = played_playback("a", "ua", "ep7", 7);
        let unknown = played_playback("unknown", "ua", "ep7", 7);
        client.apply_played_marks(&[
            played_entry(&partial, false, false),
            played_entry(&unknown, true, false),
        ]);
        assert_eq!(version(), v0);
        // A confirmed mark with no cache files at all — the
        // api_days=0 / cache-cleared state — still bumps, so
        // an open detail page re-reads (and refetches server
        // truth) instead of keeping its pre-mark rows.
        let ep7 = played_playback("a", "ua", "ep7", 7);
        client.apply_played_marks(&[played_entry(&ep7, true, true)]);
        assert_eq!(version(), v0 + 1);
        // Re-applying the same mark is a new mark event for
        // any page rendered since: bump again. The cost is
        // one local re-read per open detail tab.
        write_played_cache(
            &client,
            "https://a",
            &entry,
            "episodes",
            "Shows/s1/Episodes",
            json!({"Items": [
                {"Id": "ep7", "SeriesId": "s1",
                 "ParentIndexNumber": 1, "IndexNumber": 7,
                 "UserData": {"Played": true,
                              "PlaybackPositionTicks": 0}},
            ]}),
        );
        client.apply_played_marks(&[played_entry(&ep7, true, true)]);
        assert_eq!(version(), v0 + 2);
        // Completed-but-unconfirmed also signals, with or
        // without files to invalidate.
        client.apply_played_marks(&[played_entry(&ep7, true, false)]);
        assert_eq!(version(), v0 + 3);
        client.apply_played_marks(&[played_entry(&ep7, true, false)]);
        assert_eq!(version(), v0 + 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn played_scrub_payload_shapes() {
        let (client, dir) = test_client("played-shapes");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put("https://a", entry.clone(), true);
        // Numeric episode Id with no UserData, UserData null,
        // and a match only via AlternateMediaSources: all
        // three rows must end up with a played UserData.
        let episodes = write_played_cache(
            &client,
            "https://a",
            &entry,
            "episodes",
            "Shows/s1/Episodes",
            json!({"Items": [
                {"Id": 7, "SeriesId": "s1",
                 "ParentIndexNumber": 1, "IndexNumber": 7},
                {"Id": "ep8", "SeriesId": "s1",
                 "ParentIndexNumber": 1, "IndexNumber": 8,
                 "UserData": null},
                {"Id": "ep9canon", "SeriesId": "s1",
                 "ParentIndexNumber": 1, "IndexNumber": 9,
                 "AlternateMediaSources": [{"ItemId": "ep9alt"}]},
            ]}),
        );
        // The numeric episode's item detail, also without
        // UserData, named by its exact filename.
        let item = write_played_cache(
            &client,
            "https://a",
            &entry,
            "item",
            "Users/ua/Items/7",
            json!({"Id": 7}),
        );
        let ep7 = played_playback("a", "ua", "7", 7);
        let ep8 = played_playback("a", "ua", "ep8", 8);
        let ep9 = played_playback("a", "ua", "ep9alt", 9);
        client.apply_played_marks(&[
            played_entry(&ep7, true, true),
            played_entry(&ep8, true, true),
            played_entry(&ep9, true, true),
        ]);
        let (_, data) = client.read_cache(&episodes).unwrap();
        let items = data.get("Items").unwrap().as_array().unwrap();
        for (i, row) in items.iter().enumerate() {
            assert_eq!(
                row.get("UserData").unwrap(),
                &json!({"Played": true, "PlaybackPositionTicks": 0}),
                "row {i} patched"
            );
        }
        let (_, item_data) = client.read_cache(&item).unwrap();
        assert_eq!(
            item_data.get("UserData").unwrap(),
            &json!({"Played": true, "PlaybackPositionTicks": 0})
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn played_resolve_port_and_path_variants() {
        let (client, dir) = test_client("played-ports");
        // (saved spelling, playback scheme, playback netloc,
        // should resolve). The netloc carries any path
        // prefix (parse splits _serverAddress at the first
        // "://"), so a saved /jellyfin prefix resolves when
        // the playback address carries it too — exactly, or
        // with an explicit default port — and skips when
        // the playback address lacks it.
        let cases: [(&str, &str, &str, bool); 8] = [
            ("https://a", "https", "a:443", true),
            ("https://b:443", "https", "b", true),
            ("http://c", "http", "c:80", true),
            ("http://d:80", "http", "d", true),
            ("https://e:8443", "https", "e", false),
            ("https://f/jellyfin", "https", "f/jellyfin", true),
            ("https://g/jellyfin", "https", "g:443/jellyfin", true),
            ("https://h/jellyfin", "https", "h", false),
        ];
        for (saved, scheme, netloc, resolves) in cases {
            let entry = json!({"user_id": "ua", "token": "ta"});
            client.store.put(saved, entry.clone(), true);
            let file = write_played_cache(
                &client,
                saved,
                &entry,
                "episodes",
                "Shows/s1/Episodes",
                json!({"Items": [
                    {"Id": "ep7", "SeriesId": "s1",
                     "ParentIndexNumber": 1, "IndexNumber": 7,
                     "UserData": {"Played": false,
                                  "PlaybackPositionTicks": 3}},
                ]}),
            );
            let mut ep = played_playback(netloc, "ua", "ep7", 7);
            ep.scheme = scheme.into();
            let v0 = client.played_version.load(Ordering::Acquire);
            client.apply_played_marks(&[played_entry(&ep, true, true)]);
            let (_, data) = client.read_cache(&file).unwrap();
            let played = data
                .get("Items")
                .unwrap()
                .as_array()
                .unwrap()
                .first()
                .unwrap()
                .get("UserData")
                .unwrap()
                .get("Played")
                .unwrap()
                .clone();
            assert_eq!(played, json!(resolves), "{saved} via {netloc}");
            assert_eq!(
                client.played_version.load(Ordering::Acquire),
                if resolves { v0 + 1 } else { v0 },
                "bump only when resolved: {saved} via {netloc}"
            );
            let _ = std::fs::remove_file(&file);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn played_marks_scrub_non_active_server_only() {
        let (client, dir) = test_client("played-nonactive");
        let entry_a = json!({"user_id": "ua", "token": "ta"});
        let entry_b = json!({"user_id": "ub", "token": "tb"});
        client.store.put("https://a", entry_a.clone(), true);
        client.store.put("https://b", entry_b.clone(), false);
        let payload = json!({"Items": [
            {"Id": "ep7", "SeriesId": "s1",
             "ParentIndexNumber": 1, "IndexNumber": 7,
             "UserData": {"Played": false,
                          "PlaybackPositionTicks": 123}},
        ]});
        let file_a = write_played_cache(
            &client,
            "https://a",
            &entry_a,
            "episodes",
            "Shows/s1/Episodes",
            payload.clone(),
        );
        let file_b = write_played_cache(
            &client,
            "https://b",
            &entry_b,
            "episodes",
            "Shows/s1/Episodes",
            payload,
        );
        // Playback came from B while A is the active server:
        // only B's cache is patched.
        let ep7 = played_playback("b", "ub", "ep7", 7);
        client.apply_played_marks(&[played_entry(&ep7, true, true)]);
        let played_of = |file: &Path| {
            client
                .read_cache(file)
                .unwrap()
                .1
                .get("Items")
                .unwrap()
                .as_array()
                .unwrap()
                .first()
                .unwrap()
                .get("UserData")
                .unwrap()
                .get("Played")
                .unwrap()
                .clone()
        };
        assert_eq!(played_of(&file_b), json!(true));
        assert_eq!(played_of(&file_a), json!(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn marked_episode_unmatched_slot_drops_episodes_file() {
        let (client, dir) = test_client("played-stale-slot");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put("https://a", entry.clone(), true);
        // Same series/season/index slot under an identity no
        // match key recognizes: the patch cannot reach this
        // row, so the file is dropped for a refetch. Another
        // series' list is not collateral.
        let stale = write_played_cache(
            &client,
            "https://a",
            &entry,
            "episodes",
            "Shows/s1/Episodes",
            json!({"Items": [
                {"Id": "unrecognized", "SeriesId": "s1",
                 "ParentIndexNumber": 1, "IndexNumber": 7,
                 "UserData": {"Played": false,
                              "PlaybackPositionTicks": 123}},
            ]}),
        );
        let other = write_played_cache(
            &client,
            "https://a",
            &entry,
            "episodes",
            "Shows/s2/Episodes",
            json!({"Items": [
                {"Id": "other7", "SeriesId": "s2",
                 "ParentIndexNumber": 1, "IndexNumber": 7,
                 "UserData": {"Played": false,
                              "PlaybackPositionTicks": 1}},
            ]}),
        );
        let ep7 = played_playback("a", "ua", "ep7", 7);
        client.apply_played_marks(&[played_entry(&ep7, true, true)]);
        assert!(!stale.exists());
        assert!(other.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn episodes_cache_kind_normalizes_series_spelling() {
        // GUID case/hyphen variants and numeric zero-padding
        // must land on one filename: episodes_for hashes the
        // raw spelling, scrub hashes the id_key-normalized
        // slot key, so the kind helper normalizes first.
        assert_eq!(
            episodes_cache_kind("A1B2C3D4-E5F6-4788-99AA-BBCCDDEEFF00"),
            episodes_cache_kind("a1b2c3d4e5f6478899aabbccddeeff00")
        );
        assert_eq!(episodes_cache_kind("007"), episodes_cache_kind("7"));
        assert_ne!(episodes_cache_kind("s1"), episodes_cache_kind("s2"));
        let (client, dir) = test_client("episodes-kind-name");
        let entry = json!({"user_id": "ua", "token": "ta"});
        let file = client.cache_file(
            "https://a",
            &entry,
            &episodes_cache_kind("S1"),
            "Shows/S1/Episodes",
            &p(&[]),
        );
        let name = file.file_name().unwrap().to_string_lossy();
        assert!(
            name.contains(&format!("_{}_v1_", episodes_cache_kind("s1"))),
            "filename carries series hash: {name}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn played_scrub_opens_only_played_series_files() {
        let (client, dir) = test_client("played-series-filter");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put("https://a", entry.clone(), true);
        let row = |series: &str| {
            json!({"Items": [
                {"Id": "ep7", "SeriesId": series,
                 "ParentIndexNumber": 1, "IndexNumber": 7,
                 "UserData": {"Played": false,
                              "PlaybackPositionTicks": 123}},
            ]})
        };
        let own = write_played_cache(
            &client,
            "https://a",
            &entry,
            "episodes",
            "Shows/s1/Episodes",
            row("s1"),
        );
        // Another series' file holding the same episode id:
        // identity alone would patch it if the scan opened
        // every series' files; the filename filter must not.
        let other = write_played_cache(
            &client,
            "https://a",
            &entry,
            "episodes",
            "Shows/s2/Episodes",
            row("s2"),
        );
        let other_before = std::fs::read(&other).unwrap();
        // Pre-upgrade name (no series hash): neither read nor
        // scrubbed; prune reclaims it, detail refetches once.
        let old = client.api_dir().join(format!(
            "{}_episodes_v1_{}.json",
            LocalClient::prefix("https://a", &entry),
            "0".repeat(64)
        ));
        std::fs::write(
            &old,
            json!({"fetched_at": 1000.0, "started_at": 900.0,
                   "data": row("s1")})
            .to_string(),
        )
        .unwrap();
        let old_before = std::fs::read(&old).unwrap();
        let ep7 = played_playback("a", "ua", "ep7", 7);
        client.apply_played_marks(&[played_entry(&ep7, true, true)]);
        let (_, data) = client.read_cache(&own).unwrap();
        assert_eq!(
            data.pointer("/Items/0/UserData/Played"),
            Some(&json!(true))
        );
        assert_eq!(std::fs::read(&other).unwrap(), other_before);
        assert_eq!(std::fs::read(&old).unwrap(), old_before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn played_scrub_corrupt_own_series_file_does_not_block() {
        // With no text prefilter, a corrupt season file of
        // the played series goes straight to parse, fails,
        // and is counted for the summary warn — but it must
        // neither abort the scan nor be deleted, and a good
        // season file of the same series still scrubs. A
        // corrupt file of another series is never opened.
        let (client, dir) = test_client("played-corrupt-own");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put("https://a", entry.clone(), true);
        let good = write_played_cache(
            &client,
            "https://a",
            &entry,
            "episodes",
            "Shows/s1/Episodes",
            json!({"Items": [
                {"Id": "ep7", "SeriesId": "s1",
                 "ParentIndexNumber": 1, "IndexNumber": 7,
                 "UserData": {"Played": false,
                              "PlaybackPositionTicks": 123}},
            ]}),
        );
        let corrupt = |series: &str| {
            let file = client.cache_file(
                "https://a",
                &entry,
                &episodes_cache_kind(series),
                &format!("Shows/{series}/Episodes"),
                &p(&[("SeasonId", "season2")]),
            );
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, "not json {{{").unwrap();
            file
        };
        let corrupt_own = corrupt("s1");
        let corrupt_other = corrupt("s2");
        let ep7 = played_playback("a", "ua", "ep7", 7);
        client.apply_played_marks(&[played_entry(&ep7, true, true)]);
        let (_, data) = client.read_cache(&good).unwrap();
        assert_eq!(
            data.pointer("/Items/0/UserData/Played"),
            Some(&json!(true)),
            "good season file scrubbed despite corrupt sibling"
        );
        assert_eq!(
            std::fs::read_to_string(&corrupt_own).unwrap(),
            "not json {{{",
            "corrupt own-series file kept, not deleted"
        );
        assert_eq!(
            std::fs::read_to_string(&corrupt_other).unwrap(),
            "not json {{{",
            "corrupt other-series file untouched"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn played_scrub_dual_series_group() {
        let (client, dir) = test_client("played-dual-series");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put("https://a", entry.clone(), true);
        let file = |series: &str, ep: &str, index: i64| {
            write_played_cache(
                &client,
                "https://a",
                &entry,
                "episodes",
                &format!("Shows/{series}/Episodes"),
                json!({"Items": [
                    {"Id": ep, "SeriesId": series,
                     "ParentIndexNumber": 1, "IndexNumber": index,
                     "UserData": {"Played": false,
                                  "PlaybackPositionTicks": 3}},
                ]}),
            )
        };
        let s1 = file("s1", "ep7", 7);
        let s2 = file("s2", "ep3", 3);
        let ep7 = played_playback("a", "ua", "ep7", 7);
        let mut ep3 = played_playback("a", "ua", "ep3", 3);
        ep3.series_id = "s2".into();
        client.apply_played_marks(&[
            played_entry(&ep7, true, true),
            played_entry(&ep3, true, true),
        ]);
        for f in [&s1, &s2] {
            let (_, data) = client.read_cache(f).unwrap();
            assert_eq!(
                data.pointer("/Items/0/UserData/Played"),
                Some(&json!(true)),
                "{f:?} scrubbed"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn played_no_series_skips_episodes_scan_item_still_applies() {
        let (client, dir) = test_client("played-no-series");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put("https://a", entry.clone(), true);
        // An episodes file whose row carries the played id:
        // with no series slot the scan is skipped entirely,
        // so the row stays stale until expiry/refresh, while
        // the exact-name item file is still scrubbed. Covers
        // both a movie and an episode missing its series id.
        for (item_id, item_type) in [("movie1", "Movie"), ("ep7", "Episode")] {
            let episodes = write_played_cache(
                &client,
                "https://a",
                &entry,
                "episodes",
                "Shows/s1/Episodes",
                json!({"Items": [
                    {"Id": item_id, "SeriesId": "s1",
                     "ParentIndexNumber": 1, "IndexNumber": 7,
                     "UserData": {"Played": false,
                                  "PlaybackPositionTicks": 123}},
                ]}),
            );
            let episodes_before = std::fs::read(&episodes).unwrap();
            let item = write_played_cache(
                &client,
                "https://a",
                &entry,
                "item",
                &format!("Users/ua/Items/{item_id}"),
                json!({"Id": item_id,
                       "UserData": {"Played": false,
                                    "PlaybackPositionTicks": 123}}),
            );
            let mut data = played_playback("a", "ua", item_id, 7);
            data.series_id = String::new();
            data.item_type = item_type.into();
            client.apply_played_marks(&[played_entry(&data, true, true)]);
            assert_eq!(
                std::fs::read(&episodes).unwrap(),
                episodes_before,
                "{item_type}: episodes scan skipped"
            );
            let (_, item_data) = client.read_cache(&item).unwrap();
            assert_eq!(
                item_data.pointer("/UserData/Played"),
                Some(&json!(true)),
                "{item_type}: item scrubbed by exact name"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn mark_played_deletes_series_hashed_episodes_cache() {
        // The manual-mark invalidation deletes by the
        // "episodes_" name prefix, which the series-hashed
        // kind still carries.
        let (client, dir) = test_client("mark-delete-episodes");
        let (addr, _count) = spawn_counting_server(200, "{}", 0);
        let server = format!("http://{addr}");
        let entry = json!({"user_id": "ua", "token": "ta"});
        client.store.put(&server, entry.clone(), true);
        let episodes = write_played_cache(
            &client,
            &server,
            &entry,
            "episodes",
            "Shows/s1/Episodes",
            json!({"Items": []}),
        );
        assert!(episodes.exists());
        let http = HttpClient::new().expect("http client");
        client
            .mark_played(
                &http,
                &json!({"item_id": "x1", "played": true,
                        "server": server}),
            )
            .await
            .unwrap();
        assert!(!episodes.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hidden_cap_evicts_unpinned_before_pinned() {
        let (client, dir) = test_client("hidden-cap");
        let entry = json!({"user_id": "ua", "token": "ta"});
        let prefix = LocalClient::prefix("https://a", &entry);
        client.pin_hidden_resume(&prefix, "pinned");
        for i in 0..(HIDDEN_RESUME_CAP + 5) {
            client.note_hidden_resume("https://a", &entry, &format!("i{i}"));
        }
        let map = client.hidden_resume.lock().unwrap();
        let list = map.get(&prefix).unwrap();
        assert_eq!(list.len(), HIDDEN_RESUME_CAP);
        assert!(list.iter().any(|(id, _, pinned)| id == "pinned" && *pinned));
        drop(map);
        // All pinned: cap still bounds the list, oldest goes.
        let mut all: Vec<(String, f64, bool)> = (0..HIDDEN_RESUME_CAP + 2)
            .map(|i| (format!("p{i}"), 0.0, true))
            .collect();
        enforce_hidden_cap(&mut all);
        assert_eq!(all.len(), HIDDEN_RESUME_CAP);
        assert_eq!(all.first().unwrap().0, "p2");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hidden_cap_protects_newest_against_all_pinned() {
        let (client, dir) = test_client("hidden-cap-newest");
        let entry = json!({"user_id": "ua", "token": "ta"});
        let prefix = LocalClient::prefix("https://a", &entry);
        for i in 0..HIDDEN_RESUME_CAP {
            client.pin_hidden_resume(&prefix, &format!("p{i}"));
        }
        // The new hide is the only unpinned entry: it must not
        // be the one evicted, or an in-flight resume refresh
        // could resurrect it. Oldest pinned goes instead.
        client.note_hidden_resume("https://a", &entry, "new");
        {
            let map = client.hidden_resume.lock().unwrap();
            let list = map.get(&prefix).unwrap();
            assert_eq!(list.len(), HIDDEN_RESUME_CAP);
            assert!(list.iter().any(|(id, _, pinned)| id == "new" && !pinned));
            assert!(!list.iter().any(|(id, _, _)| id == "p0"));
            assert!(list.iter().any(|(id, _, pinned)| id == "p1" && *pinned));
        }
        // Scrub then fails and pins the new hide in place: no
        // growth, no further eviction.
        client.pin_hidden_resume(&prefix, "new");
        let map = client.hidden_resume.lock().unwrap();
        let list = map.get(&prefix).unwrap();
        assert_eq!(list.len(), HIDDEN_RESUME_CAP);
        assert!(list.iter().any(|(id, _, pinned)| id == "new" && *pinned));
        assert!(list.iter().any(|(id, _, _)| id == "p1"));
        drop(map);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
