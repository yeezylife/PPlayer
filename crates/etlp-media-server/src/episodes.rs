//! Per-episode parsing for the playlist.
//!
//! [`build_title_intro_maps`] precomputes the pretty title and intro markers per
//! episode key, and [`parse_episode_item`] turns one season episode into a
//! [`PlaybackData`] entry, reusing the base item's connection fields. Both are
//! pure; the network fetch and the `version_filter` heuristic that select which
//! episodes reach here live in the caller.

use std::collections::BTreeMap;

use etlp_core::{MediaChapter, PlaybackData, Subtitle};

use crate::dto::Item;
use crate::meta::{emby_title, intro_markers, parse_chapters};
use crate::parse::apply_title_translate;
use crate::path_map::translate_path;
use crate::subtitle::subtitle_checker;

/// Ticks are 100ns; `10^7` per second.
const TICKS_PER_SEC: i64 = 10_000_000;
/// Runtime sentinel when the server reports none (24h).
const RUNTIME_FALLBACK_SEC: i64 = 86_400;

/// Pretty title, intro markers, and normalized chapters keyed by `"{parent}-{index}"`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TitleIntroMaps {
    /// Episode key → pretty display title.
    pub title: BTreeMap<String, String>,
    /// Episode key → intro start second.
    pub start: BTreeMap<String, i64>,
    /// Episode key → intro end second.
    pub end: BTreeMap<String, i64>,
    /// Episode key → normalized chapter markers.
    pub chapters: BTreeMap<String, Vec<MediaChapter>>,
}

/// The episode key `"{ParentIndexNumber}-{IndexNumber}"`, with `None` rendered
/// literally and a missing index defaulting to `0` (matching `parse_item`).
fn episode_key(item: &Item) -> String {
    let parent = match item.parent_index_number {
        Some(p) => p.to_string(),
        None => "None".to_owned(),
    };
    format!("{parent}-{}", item.index_number.unwrap_or(0))
}

/// Build the per-episode title/intro maps.
///
/// Returns the maps plus a `fail` flag: `true` when the episode list is empty
/// or an episode in the target season is missing its index numbers (the Python
/// `title_intro_map_fail`), which tells the caller to fall back to the played
/// item's own title.
#[must_use]
pub fn build_title_intro_maps(
    episodes_info: &[Item],
    season_id: &str,
    playlist: bool,
) -> (TitleIntroMaps, bool) {
    let mut maps = TitleIntroMaps::default();
    if playlist {
        return (maps, false);
    }
    let mut fail = episodes_info.is_empty();
    for ep in episodes_info {
        // Only exclude an episode whose SeasonId is explicitly set to a
        // *different* season. When SeasonId is absent (None) we include it:
        // the userscript payload often omits SeasonId from episodesInfo items.
        if ep.season_id.as_deref().is_some_and(|sid| sid != season_id) {
            continue;
        }
        // IndexNumber is required; ParentIndexNumber is optional.
        // When ParentIndexNumber is absent (userscript often omits it) we
        // store the title under the index-only key ("3") instead of the
        // composite key ("4-3"). parse_episode_item falls back to this key
        // when the full composite key is not found.
        let Some(index_num) = ep.index_number else {
            fail = true;
            continue;
        };
        let key = if ep.parent_index_number.is_some() {
            episode_key(ep)
        } else {
            index_num.to_string()
        };
        maps.title.insert(key.clone(), emby_title(ep));
        let intro = intro_markers(ep);
        if let Some(start) = intro.start {
            maps.start.insert(key.clone(), start);
        }
        if let Some(end) = intro.end {
            maps.end.insert(key.clone(), end);
        }
        let chapters = parse_chapters(ep);
        if !chapters.is_empty() {
            maps.chapters.insert(key, chapters);
        }
    }
    (maps, fail)
}

/// Shared context for [`parse_episode_item`], gathered once per `list_episodes`
/// call. Mirrors the closed-over variables of the Python `parse_item`.
#[derive(Debug, Clone)]
pub struct EpisodeContext<'a> {
    pub scheme: &'a str,
    pub netloc: &'a str,
    /// `/emby` for Emby, empty for Jellyfin.
    pub extra: &'a str,
    /// `original` or `stream`, decided by the server version.
    pub stream_name: &'a str,
    pub device_id: &'a str,
    pub play_session_id: &'a str,
    pub api_key: &'a str,
    pub is_strm: bool,
    pub strm_direct: bool,
    pub is_http_direct_strm: bool,
    pub mount_disk_mode: bool,
    pub pretty_title: bool,
    /// The played item's basename; the current episode keeps the base position.
    pub main_ep_basename: &'a str,
    /// Subtitle probe index: `-1` when the current item had an inner subtitle,
    /// else `-3` (the Python `need_check_inner_sub`).
    pub need_check_inner_sub: i64,
    pub subtitle_priority: &'a [String],
    pub path_pairs: &'a [(String, String)],
    pub maps: &'a TitleIntroMaps,
    /// Pre-parsed character translation table from `dev.media_title_translate`.
    pub title_translate: &'a [(char, char)],
}

/// The file extension (with dot) of a path, or empty when none.
fn extension_with_dot(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((head, ext)) if !head.is_empty() => format!(".{ext}"),
        _ => String::new(),
    }
}

/// The basename of a path.
fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// `os.path.splitdrive(p)[1]` with separators flattened to `__`.
fn fake_name(path: &str) -> String {
    let no_drive = match path.split_once(':') {
        Some((drive, rest)) if drive.len() == 1 => rest,
        _ => path,
    };
    no_drive.replace(['/', '\\'], "__")
}

/// Fallback pretty display title derived directly from the fetched episode
/// item when the userscript-supplied `episodes_info` title map had no entry.
fn fallback_episode_title(item: &Item, base: &PlaybackData) -> Option<String> {
    let name = item.name.as_deref().filter(|s| !s.is_empty())?;
    if item.season_id.is_some()
        && item.series_name.as_deref().is_some_and(|s| !s.is_empty())
    {
        return Some(emby_title(item));
    }
    let series = item
        .series_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            (!base.series_name.is_empty()).then_some(base.series_name.as_str())
        });
    let Some(series) = series else {
        return Some(emby_title(item));
    };
    let (Some(parent), Some(index)) =
        (item.parent_index_number, item.index_number)
    else {
        return Some(format!("{series} - {name}"));
    };
    match item.index_number_end {
        Some(end) => {
            Some(format!("{series} S{parent}:E{index}-{end} - {name}"))
        }
        None => Some(format!("{series} S{parent}:E{index} - {name}")),
    }
}

/// Parse one season episode into a [`PlaybackData`] playlist entry.
///
/// `base` is the currently-playing context whose connection/identity fields are
/// inherited; per-episode media fields are overridden. Returns `None` only when
/// the episode carries no media source.
#[must_use]
pub fn parse_episode_item(
    ctx: &EpisodeContext,
    base: &PlaybackData,
    item: &Item,
    order: i64,
) -> Option<PlaybackData> {
    let source = item.media_sources.first()?;
    let media_source_id = source.id.clone();
    let file_path = item.path.clone().unwrap_or_default();
    let source_path = source.path.clone();
    let item_id = item.id.clone();
    let container = crate::stream_url::resolve_container_ext(
        &file_path,
        source.container.as_deref(),
    );
    let base_name = basename(&file_path).to_owned();
    // Empty identity never matches: a null Path/Id normalised to "" on both
    // sides would otherwise mark every sibling as the current episode,
    // sharing one PlaySessionId across the season and inheriting the base
    // resume position into each of them.
    let is_current = (!base_name.is_empty()
        && base_name == ctx.main_ep_basename)
        || (!base.item_id.is_empty() && item_id == base.item_id);
    // Keep the server-issued PlaySessionId for the initial episode, but mint a
    // distinct session id for every sibling episode in the playlist: Emby-
    // compatible servers that bind a PlaySessionId to its first streamed item
    // reject subsequent episodes with 403 PLAY_SESSION_RESOURCE_MISMATCH when
    // the same id is reused across the season.
    let play_session_id = if is_current {
        ctx.play_session_id.to_owned()
    } else {
        uuid::Uuid::new_v4().simple().to_string()
    };

    let mut stream_url = format!(
        "{}://{}{}/videos/{item_id}/{}{container}?DeviceId={}\
         &MediaSourceId={media_source_id}&PlaySessionId={play_session_id}\
         &api_key={}&Static=true",
        ctx.scheme,
        ctx.netloc,
        ctx.extra,
        ctx.stream_name,
        // Same wire form as the auth header / progress / subtitle URL.
        etlp_net::wire_device_id(ctx.device_id),
        ctx.api_key,
    );
    if ctx.is_http_direct_strm {
        stream_url = source_path.clone();
    }

    let media_path = if ctx.mount_disk_mode {
        if ctx.is_strm {
            if ctx.strm_direct {
                translate_path(&source_path, ctx.path_pairs)
            } else {
                stream_url.clone()
            }
        } else {
            translate_path(&file_path, ctx.path_pairs)
        }
    } else if ctx.is_strm && ctx.strm_direct && !ctx.is_http_direct_strm {
        source_path.clone()
    } else {
        stream_url.clone()
    };

    let index = item.index_number.unwrap_or(0);
    let unique_key = episode_key(item);
    // Try the full composite key ("4-3") first, then the index-only key ("3").
    // The fallback handles episodes_info items that lacked ParentIndexNumber:
    // build_title_intro_maps stores their titles under just the index number.
    let idx_key = index.to_string();
    let mapped_title = ctx
        .maps
        .title
        .get(&unique_key)
        .or_else(|| ctx.maps.title.get(&idx_key));
    let fallback_title = if ctx.pretty_title && mapped_title.is_none() {
        fallback_episode_title(item, base)
    } else {
        None
    };
    let title = mapped_title
        .map(String::as_str)
        .or(fallback_title.as_deref());
    let raw_title = match title {
        Some(t) if ctx.pretty_title && !t.is_empty() => {
            format!("{t}  |  {base_name}")
        }
        _ => base_name.clone(),
    }
    .replace('"', "\u{201d}");
    let media_title = apply_title_translate(&raw_title, ctx.title_translate);
    let media_basename = basename(&media_path).to_owned();
    let total_sec = match source.run_time_ticks {
        Some(ticks) if ticks > 0 => ticks / TICKS_PER_SEC,
        _ => RUNTIME_FALLBACK_SEC,
    };

    let selection = subtitle_checker(
        &source.media_streams,
        ctx.need_check_inner_sub,
        ctx.mount_disk_mode,
        ctx.subtitle_priority,
    );
    // subtitle_checker selects external streams addressable by a
    // non-negative Index or by a usable DeliveryUrl. Prefer the
    // Index URL as before; a stream without a usable Index
    // (missing or negative sentinel) loads via its DeliveryUrl
    // verbatim (mirroring the main-episode path).
    let sub_file = selection.selected.as_ref().map(|stream| {
        if !stream.index.is_some_and(|i| i >= 0)
            && let Some(url) = stream.usable_delivery_url()
        {
            return format!("{}://{}{url}", ctx.scheme, ctx.netloc);
        }
        let ext = extension_with_dot(stream.path.as_deref().unwrap_or(""));
        format!(
            "{}://{}{}/Videos/{item_id}/{media_source_id}/Subtitles/{}/Stream{ext}?api_key={}&DeviceId={}",
            ctx.scheme,
            ctx.netloc,
            ctx.extra,
            stream.index.unwrap_or(0),
            ctx.api_key,
            etlp_net::wire_device_id(ctx.device_id),
        )
    });

    let start_sec = if is_current { base.start_sec } else { 0 };
    let position = if total_sec > 0 {
        start_sec as f64 / total_sec as f64
    } else {
        0.0
    };

    let item_chapters = parse_chapters(item);
    let chapters = if !item_chapters.is_empty() {
        item_chapters
    } else {
        ctx.maps
            .chapters
            .get(&unique_key)
            .or_else(|| ctx.maps.chapters.get(&idx_key))
            .cloned()
            .unwrap_or_default()
    };

    Some(PlaybackData {
        basename: base_name,
        media_basename,
        item_id,
        media_source_id,
        play_session_id,
        file_path,
        source_path,
        stream_url,
        media_path,
        fake_name: fake_name(item.path.as_deref().unwrap_or("")),
        total_sec,
        start_sec,
        position,
        size: source.size.unwrap_or(0),
        media_title,
        index: Some(index),
        order: Some(order),
        is_start_file: false,
        intro: {
            let map_start = ctx.maps.start.get(&unique_key).copied();
            let map_end = ctx.maps.end.get(&unique_key).copied();
            if map_start.is_some() || map_end.is_some() {
                etlp_core::IntroMarkers {
                    start: map_start,
                    end: map_end,
                }
            } else {
                intro_markers(item)
            }
        },
        chapters,
        sub: Subtitle {
            external: if base.sub.none { None } else { sub_file },
            inner_index: (selection.sub_inner_idx > 0 && !base.sub.none)
                .then_some(selection.sub_inner_idx),
            none: base.sub.none,
        },
        item_type: item.item_type.clone().unwrap_or_default(),
        provider_ids: item.provider_ids.clone(),
        // Identity fields fall back to the base (playing)
        // context when the fetched item omits them: an
        // empty overwrite would lose the season identity
        // the tail watch arms on, even though the roster
        // is season-scoped by construction.
        series_id: item
            .series_id
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| base.series_id.clone()),
        season_id: item
            .season_id
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| base.season_id.clone()),
        series_name: item
            .series_name
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| base.series_name.clone()),
        original_title: item.original_title.clone().unwrap_or_default(),
        item_name: item.name.clone().unwrap_or_default(),
        season_number: item.parent_index_number,
        premiere_date: item.premiere_date.clone(),
        genres: item.genres.clone(),
        ..base.clone()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::{Chapter, MediaSource, MediaStream};

    fn season_ep(parent: i64, index: i64, name: &str) -> Item {
        Item {
            name: Some(name.to_owned()),
            season_id: Some("s1".to_owned()),
            series_name: Some("Show".to_owned()),
            parent_index_number: Some(parent),
            index_number: Some(index),
            ..Item::default()
        }
    }

    #[test]
    fn title_map_built_per_episode() {
        let mut e1 = season_ep(1, 1, "Pilot");
        e1.chapters = vec![
            Chapter {
                name: None,
                marker_type: Some("IntroStart".to_owned()),
                start_position_ticks: Some(100_000_001),
            },
            Chapter {
                name: None,
                marker_type: Some("IntroEnd".to_owned()),
                start_position_ticks: Some(900_000_001),
            },
        ];
        let e2 = season_ep(1, 2, "Second");
        let (maps, fail) = build_title_intro_maps(&[e1, e2], "s1", false);
        assert!(!fail);
        assert_eq!(
            maps.title.get("1-1").map(String::as_str),
            Some("Show S1:E1 - Pilot")
        );
        assert_eq!(maps.start.get("1-1").copied(), Some(10));
        assert_eq!(maps.end.get("1-1").copied(), Some(90));
        // E2 has no chapters -> no intro entries.
        assert!(!maps.start.contains_key("1-2"));
    }

    #[test]
    fn missing_index_fails_the_map() {
        let mut bad = season_ep(1, 1, "X");
        bad.index_number = None;
        let (_, fail) = build_title_intro_maps(&[bad], "s1", false);
        assert!(fail);
    }

    #[test]
    fn empty_episodes_fail_flag() {
        let (_, fail) = build_title_intro_maps(&[], "s1", false);
        assert!(fail);
    }

    #[test]
    fn no_season_id_on_item_is_included() {
        // The userscript often omits SeasonId from episodesInfo items.
        // Episodes without SeasonId should be included in the title map, not
        // silently dropped.
        let ep = Item {
            name: Some("Pilot".to_owned()),
            season_id: None, // no SeasonId
            series_name: Some("Show".to_owned()),
            parent_index_number: Some(1),
            index_number: Some(1),
            ..Item::default()
        };
        let (maps, fail) = build_title_intro_maps(&[ep], "s1", false);
        assert!(!fail);
        assert!(
            maps.title.contains_key("1-1"),
            "episode without SeasonId must be included"
        );
    }

    #[test]
    fn mismatched_season_id_is_excluded() {
        // Episodes explicitly belonging to a different season are filtered out.
        let ep = Item {
            name: Some("Other".to_owned()),
            season_id: Some("s2".to_owned()),
            series_name: Some("Show".to_owned()),
            parent_index_number: Some(2),
            index_number: Some(1),
            ..Item::default()
        };
        let (maps, _) = build_title_intro_maps(&[ep], "s1", false);
        assert!(
            maps.title.is_empty(),
            "episode from different season must be excluded"
        );
    }

    #[test]
    fn no_parent_index_uses_index_only_key() {
        // The userscript often omits ParentIndexNumber. When that happens the
        // title must still be stored (under the index-only key "3") so that
        // parse_episode_item can find it via the fallback lookup.
        let ep = Item {
            name: Some("Episode Three".to_owned()),
            season_id: None,
            series_name: Some("Show".to_owned()),
            parent_index_number: None,
            index_number: Some(3),
            ..Item::default()
        };
        let (maps, _) = build_title_intro_maps(&[ep], "s1", false);
        assert!(
            maps.title.contains_key("3"),
            "title must be stored under index-only key when parent_index_number is absent"
        );
        assert!(
            !maps.title.contains_key("None-3"),
            "must not use 'None-N' format"
        );
    }

    #[test]
    fn parse_item_uses_index_only_fallback() {
        // When the title map was built from episodes_info lacking
        // ParentIndexNumber, parse_episode_item must still resolve the title
        // via the index-only key ("3") even though the assembled episode has
        // parent_index_number=Some(1) and episode_key returns "1-3".
        let mut maps = TitleIntroMaps::default();
        maps.title
            .insert("3".to_owned(), "Show S1:E3 - Three".to_owned());
        let context = ctx(&maps);
        let base = PlaybackData::default();
        let item = ep_with_source("300", 3, "/m/s01e03.mkv", 12_000_000_000);
        let data =
            parse_episode_item(&context, &base, &item, 2).expect("entry");
        assert_eq!(
            data.media_title, "Show S1:E3 - Three  |  s01e03.mkv",
            "title must be resolved via index-only fallback key"
        );
    }

    fn ctx<'a>(maps: &'a TitleIntroMaps) -> EpisodeContext<'a> {
        EpisodeContext {
            scheme: "https",
            netloc: "h:8096",
            extra: "/emby",
            stream_name: "original",
            device_id: "DEV",
            play_session_id: "ps",
            api_key: "KEY",
            is_strm: false,
            strm_direct: false,
            is_http_direct_strm: false,
            mount_disk_mode: false,
            pretty_title: true,
            main_ep_basename: "s01e01.mkv",
            need_check_inner_sub: -3,
            subtitle_priority: &[],
            path_pairs: &[],
            maps,
            title_translate: &[],
        }
    }

    fn ep_with_source(id: &str, index: i64, path: &str, ticks: i64) -> Item {
        Item {
            id: id.to_owned(),
            path: Some(path.to_owned()),
            parent_index_number: Some(1),
            index_number: Some(index),
            media_sources: vec![MediaSource {
                id: format!("src-{id}"),
                path: path.to_owned(),
                run_time_ticks: Some(ticks),
                size: Some(123),
                ..MediaSource::default()
            }],
            ..Item::default()
        }
    }

    #[test]
    fn parse_item_builds_network_entry() {
        let mut maps = TitleIntroMaps::default();
        maps.title
            .insert("1-2".to_owned(), "Show S1:E2 - Two".to_owned());
        let context = ctx(&maps);
        let base = PlaybackData {
            start_sec: 60,
            ..PlaybackData::default()
        };
        let item = ep_with_source("200", 2, "/m/s01e02.mkv", 12_000_000_000);
        let data =
            parse_episode_item(&context, &base, &item, 5).expect("entry");

        assert_eq!(data.item_id, "200");
        assert_eq!(data.media_source_id, "src-200");
        assert_eq!(data.basename, "s01e02.mkv");
        assert_eq!(data.order, Some(5));
        assert_eq!(data.index, Some(2));
        assert_eq!(data.total_sec, 1200);
        assert_eq!(data.size, 123);
        assert!(data.media_path.contains("/emby/videos/200/original.mkv"));
        assert_eq!(data.media_path, data.stream_url);
        assert_eq!(data.media_title, "Show S1:E2 - Two  |  s01e02.mkv");
        // Not the current episode -> position resets to 0.
        assert_eq!(data.start_sec, 0);
    }

    #[test]
    fn parse_item_carries_bangumi_metadata() {
        // The season/series/original-title/premiere fields must flow from the
        // Emby item into PlaybackData so the Bangumi title-search fallback can
        // resolve a subject when ProviderIds.Bangumi is missing.
        let maps = TitleIntroMaps::default();
        let context = ctx(&maps);
        let base = PlaybackData::default();
        let mut item =
            ep_with_source("210", 2, "/m/s04e02.mkv", 12_000_000_000);
        item.name = Some("Episode Title".to_owned());
        item.series_name = Some("Re:Zero".to_owned());
        item.original_title = Some("Re:ゼロから始める異世界生活".to_owned());
        item.parent_index_number = Some(4);
        item.premiere_date = Some("2024-10-09T00:00:00.0000000Z".to_owned());
        item.genres = vec!["动画".to_owned(), "奇幻".to_owned()];
        let data =
            parse_episode_item(&context, &base, &item, 0).expect("entry");

        assert_eq!(data.series_name, "Re:Zero");
        assert_eq!(data.original_title, "Re:ゼロから始める異世界生活");
        // The clean episode `Name` flows into `item_name`, distinct from the
        // series name and the player-facing `media_title`.
        assert_eq!(data.item_name, "Episode Title");
        assert_eq!(data.season_number, Some(4));
        assert_eq!(
            data.premiere_date.as_deref(),
            Some("2024-10-09T00:00:00.0000000Z")
        );
        assert_eq!(data.genres, vec!["动画".to_owned(), "奇幻".to_owned()]);
        assert_eq!(data.index, Some(2));
    }

    #[test]
    fn current_episode_keeps_base_position() {
        let maps = TitleIntroMaps::default();
        let context = ctx(&maps);
        let base = PlaybackData {
            start_sec: 60,
            ..PlaybackData::default()
        };
        let item = ep_with_source("100", 1, "/m/s01e01.mkv", 12_000_000_000);
        let data =
            parse_episode_item(&context, &base, &item, 0).expect("entry");
        assert_eq!(data.start_sec, 60);
        assert!((data.position - 0.05).abs() < 1e-9);
    }

    #[test]
    fn empty_identity_never_marks_episode_current() {
        // Null Path/Id normalised to "" on both sides must not make a
        // sibling the current episode: it would keep the shared
        // PlaySessionId and inherit the base resume position.
        let maps = TitleIntroMaps::default();
        let mut context = ctx(&maps);
        context.main_ep_basename = "";
        let base = PlaybackData {
            start_sec: 60,
            ..PlaybackData::default()
        };
        let item = ep_with_source("", 2, "", 12_000_000_000);
        let data =
            parse_episode_item(&context, &base, &item, 1).expect("entry");
        assert_eq!(data.start_sec, 0);
        assert_ne!(data.play_session_id, "ps");

        // Same for an empty item id alone, with a real but different
        // basename on each side.
        let context = ctx(&maps);
        let item = ep_with_source("", 2, "/m/s01e02.mkv", 12_000_000_000);
        let data =
            parse_episode_item(&context, &base, &item, 1).expect("entry");
        assert_eq!(data.start_sec, 0);
        assert_ne!(data.play_session_id, "ps");
    }

    #[test]
    fn external_subtitle_builds_videos_url() {
        let maps = TitleIntroMaps::default();
        let mut context = ctx(&maps);
        let priority = vec!["chs".to_owned()];
        context.subtitle_priority = &priority;
        let base = PlaybackData::default();
        let mut item =
            ep_with_source("100", 1, "/m/s01e01.mkv", 12_000_000_000);
        if let Some(source) = item.media_sources.first_mut() {
            source.media_streams = vec![MediaStream {
                stream_type: "Subtitle".to_owned(),
                index: Some(3),
                is_external: true,
                display_title: "chs".to_owned(),
                path: Some("/m/s01e01.chs.ass".to_owned()),
                ..MediaStream::default()
            }];
        }
        let data =
            parse_episode_item(&context, &base, &item, 0).expect("entry");
        assert_eq!(
            data.sub.external.as_deref(),
            Some(
                "https://h:8096/emby/Videos/100/src-100/Subtitles/3/Stream.ass?api_key=KEY&DeviceId=DEV"
            )
        );
    }

    #[test]
    fn external_subtitle_without_index_degrades_to_embedded() {
        // An external stream with no Index cannot be addressed by
        // /Subtitles/{index}/Stream; it must not silently fetch
        // stream 0, and the embedded fallback must still apply.
        let maps = TitleIntroMaps::default();
        let mut context = ctx(&maps);
        let priority = vec!["chs".to_owned()];
        context.subtitle_priority = &priority;
        context.need_check_inner_sub = -1;
        let base = PlaybackData::default();
        let mut item =
            ep_with_source("100", 1, "/m/s01e01.mkv", 12_000_000_000);
        if let Some(source) = item.media_sources.first_mut() {
            source.media_streams = vec![
                MediaStream {
                    stream_type: "Subtitle".to_owned(),
                    index: None,
                    is_external: true,
                    display_title: "chs".to_owned(),
                    path: Some("/m/s01e01.chs.ass".to_owned()),
                    ..MediaStream::default()
                },
                MediaStream {
                    stream_type: "Subtitle".to_owned(),
                    index: Some(2),
                    is_external: false,
                    display_title: "chs".to_owned(),
                    ..MediaStream::default()
                },
            ];
        }
        let data =
            parse_episode_item(&context, &base, &item, 0).expect("entry");
        assert!(data.sub.external.is_none());
        assert_eq!(data.sub.inner_index, Some(1));
    }

    #[test]
    fn external_subtitle_without_index_loads_via_delivery_url() {
        // Index null but a valid non-sup DeliveryUrl: the sibling
        // path loads it verbatim instead of degrading to embedded
        // or fetching /Subtitles/0/Stream.
        let maps = TitleIntroMaps::default();
        let mut context = ctx(&maps);
        let priority = vec!["chs".to_owned()];
        context.subtitle_priority = &priority;
        context.need_check_inner_sub = -1;
        let base = PlaybackData::default();
        let mut item =
            ep_with_source("100", 1, "/m/s01e01.mkv", 12_000_000_000);
        if let Some(source) = item.media_sources.first_mut() {
            source.media_streams = vec![
                MediaStream {
                    stream_type: "Subtitle".to_owned(),
                    index: None,
                    is_external: true,
                    display_title: "chs".to_owned(),
                    codec: Some("ass".to_owned()),
                    delivery_url: Some(
                        "/emby/Videos/100/src-100/Subtitles/2/0/Stream.ass"
                            .to_owned(),
                    ),
                    ..MediaStream::default()
                },
                MediaStream {
                    stream_type: "Subtitle".to_owned(),
                    index: Some(2),
                    is_external: false,
                    display_title: "chs".to_owned(),
                    ..MediaStream::default()
                },
            ];
        }
        let data =
            parse_episode_item(&context, &base, &item, 0).expect("entry");
        assert_eq!(
            data.sub.external.as_deref(),
            Some(
                "https://h:8096/emby/Videos/100/src-100/Subtitles/2/0/Stream.ass"
            )
        );
    }

    #[test]
    fn external_subtitle_negative_index_loads_via_delivery_url() {
        // Index -1 sentinel + DeliveryUrl: sibling path must not
        // build /Subtitles/-1/Stream.
        let maps = TitleIntroMaps::default();
        let mut context = ctx(&maps);
        let priority = vec!["chs".to_owned()];
        context.subtitle_priority = &priority;
        context.need_check_inner_sub = -1;
        let base = PlaybackData::default();
        let mut item =
            ep_with_source("100", 1, "/m/s01e01.mkv", 12_000_000_000);
        if let Some(source) = item.media_sources.first_mut() {
            source.media_streams = vec![MediaStream {
                stream_type: "Subtitle".to_owned(),
                index: Some(-1),
                is_external: true,
                display_title: "chs".to_owned(),
                codec: Some("ass".to_owned()),
                delivery_url: Some(
                    "/emby/Videos/100/src-100/Subtitles/2/0/Stream.ass"
                        .to_owned(),
                ),
                ..MediaStream::default()
            }];
        }
        let data =
            parse_episode_item(&context, &base, &item, 0).expect("entry");
        assert_eq!(
            data.sub.external.as_deref(),
            Some(
                "https://h:8096/emby/Videos/100/src-100/Subtitles/2/0/Stream.ass"
            )
        );
    }

    #[test]
    fn sibling_episodes_get_distinct_play_session_ids() {
        let maps = TitleIntroMaps::default();
        let context = ctx(&maps);
        let base = PlaybackData {
            item_id: "100".to_owned(),
            play_session_id: "ps".to_owned(),
            ..PlaybackData::default()
        };

        let ep1 = ep_with_source("100", 1, "/m/s01e01.mkv", 12_000_000_000);
        let ep2 = ep_with_source("200", 2, "/m/s01e02.mkv", 12_000_000_000);
        let ep3 = ep_with_source("300", 3, "/m/s01e03.mkv", 12_000_000_000);

        let d1 = parse_episode_item(&context, &base, &ep1, 0).expect("ep1");
        let d2 = parse_episode_item(&context, &base, &ep2, 1).expect("ep2");
        let d3 = parse_episode_item(&context, &base, &ep3, 2).expect("ep3");

        // Current episode keeps the server-issued PlaySessionId.
        assert_eq!(d1.play_session_id, "ps");
        assert!(d1.stream_url.contains("PlaySessionId=ps&"));

        // Sibling episodes get fresh, distinct 32-char hex PlaySessionIds
        // matching both `PlaybackData.play_session_id` and `stream_url`.
        assert_ne!(d2.play_session_id, "ps");
        assert_ne!(d3.play_session_id, "ps");
        assert_ne!(d2.play_session_id, d3.play_session_id);
        assert_eq!(d2.play_session_id.len(), 32);
        assert_eq!(d3.play_session_id.len(), 32);
        assert!(
            d2.stream_url
                .contains(&format!("PlaySessionId={}&", d2.play_session_id))
        );
        assert!(
            d3.stream_url
                .contains(&format!("PlaySessionId={}&", d3.play_session_id))
        );
    }

    #[test]
    fn strm_episode_uses_source_container_extension() {
        let maps = TitleIntroMaps::default();
        let context = ctx(&maps);
        let base = PlaybackData::default();
        let mut ep = ep_with_source("200", 2, "/strm/Show/S01E02.strm", 10);
        if let Some(source) = ep.media_sources.first_mut() {
            source.path = "https://cdn.example/s01e02.mkv".to_owned();
            source.container = Some("mkv".to_owned());
        }

        let data = parse_episode_item(&context, &base, &ep, 1).expect("ep");
        assert!(
            data.stream_url.contains("/emby/videos/200/original.mkv?"),
            "expected .mkv container in static URL, got: {}",
            data.stream_url
        );
    }

    #[test]
    fn parse_item_falls_back_to_item_metadata_when_title_map_empty() {
        let maps = TitleIntroMaps::default();
        let context = ctx(&maps);
        let base = PlaybackData {
            series_name: "极速车魂".to_owned(),
            ..PlaybackData::default()
        };
        let mut ep = ep_with_source(
            "200",
            2,
            "/m/154526 S01E02 1080p.WEB.Baha.strm",
            10,
        );
        ep.name = Some("Turn02「震撼的MFG新世代」".to_owned());
        // Even if the fetched item omits season_id/series_name, base.series_name
        // still supplies the series title for fallback formatting.
        let data = parse_episode_item(&context, &base, &ep, 1);
        assert_eq!(
            data.as_ref().map(|d| d.media_title.as_str()),
            Some(
                "极速车魂 S1:E2 - Turn02「震撼的MFG新世代」  |  154526 S01E02 1080p.WEB.Baha.strm"
            )
        );

        // When pretty_title is disabled (e.g. shuffle playlist), keep bare filename.
        let mut plain_ctx = ctx(&maps);
        plain_ctx.pretty_title = false;
        let plain = parse_episode_item(&plain_ctx, &base, &ep, 1);
        assert_eq!(
            plain.as_ref().map(|d| d.media_title.as_str()),
            Some("154526 S01E02 1080p.WEB.Baha.strm")
        );
    }
}
