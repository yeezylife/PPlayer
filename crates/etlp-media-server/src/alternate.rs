//! Alternate-shape (`AlternateMediaSources`) episode assembly.
//!
//! Newer Emby servers, when asked for the `AlternateMediaSources` field, return
//! one item per episode whose `MediaSources` array lists *every* version, each
//! carrying its own `ItemId`. This is a different shape from the legacy list
//! (one item per version) handled by [`crate::list_episodes`]; the two are kept
//! deliberately separate so a change to one cannot silently break the other.
//!
//! Assembly here is a per-episode *source selection* — pick the active version
//! for the current episode and a consistent version elsewhere — after which the
//! one-version-per-episode items flow through the shared
//! [`finalize_playlist`](crate::list_episodes::finalize_playlist) tail.

use etlp_core::PlaybackData;
use regex::{Regex, RegexBuilder};
use tracing::debug;

use crate::dto::{Item, MediaSource};
use crate::list_episodes::{ListContext, finalize_playlist};
use crate::version::{
    normalized_version_label, pick_by_prefer_rules, select_version_index,
};
use crate::version_filter::{
    build_episode_template_regex, extract_filter_tokens, paths_equal, stem,
};

/// The final path component, splitting on both separators.
fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// The version-discriminating label of a source, lowercased for matching.
///
/// Prefers the source `Name` (the release label, e.g. `"WEB-DL.LINETV"`) and
/// falls back to the file basename when the server sends no name.
fn version_label(source: &MediaSource) -> String {
    if source.name.is_empty() {
        basename(&source.path).to_lowercase()
    } else {
        source.name.to_lowercase()
    }
}

/// Build a season/episode-parameterized regex from the currently playing source
/// (trying its file stem first, then its release label) so sibling episodes can
/// follow the exact version the user selected even when names include `SxxExx`.
fn build_alt_template_regex(
    parent_index: Option<i64>,
    index: Option<i64>,
    source_path: &str,
    source_name: &str,
) -> Option<Regex> {
    let path_stem = stem(source_path);
    let candidates: [&str; 2] = [path_stem, source_name];
    for text in candidates {
        if text.is_empty() {
            continue;
        }
        if let Some(pattern) =
            build_episode_template_regex(text, parent_index, index)
            && let Ok(re) =
                RegexBuilder::new(&pattern).case_insensitive(true).build()
            && re.is_match(text)
        {
            return Some(re);
        }
    }
    None
}

/// Whether `source` matches the episode template regex by its file stem or name.
fn source_matches_template(source: &MediaSource, re: &Regex) -> bool {
    let path_stem = stem(&source.path);
    (!path_stem.is_empty() && re.is_match(path_stem))
        || (!source.name.is_empty() && re.is_match(&source.name))
}

/// Whether `source` matches all fingerprint tokens (checking its path first,
/// then its release label).
fn source_matches_tokens(source: &MediaSource, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return false;
    }
    let path_lower = source.path.to_lowercase();
    if !path_lower.is_empty()
        && tokens.iter().all(|t| path_lower.contains(t.as_str()))
    {
        return true;
    }
    let name_lower = source.name.to_lowercase();
    !name_lower.is_empty()
        && tokens.iter().all(|t| name_lower.contains(t.as_str()))
}

/// Pick the one source to play for a single episode.
///
/// Selection order:
/// 1. Currently playing source (matched by id or path) — a hand-picked
///    starting version is respected.
/// 2. `dev.version_prefer` rules (`prefer_rules`), when
///    `version_prefer_for_playlist` is enabled, the start was not
///    hand-picked, and a rule matches: every other episode follows
///    `version_prefer`, not the version the playlist happened to start
///    on (e.g. episode 1 only had version B, episode 2 has A and B
///    with A preferred — episode 2 plays A). A hand-picked start
///    passes no rules, so later episodes follow the hand pick via
///    the template/tokens/preference below.
/// 3. Season/episode template derived from the active source (unique match).
/// 4. `[playlist] version_filter` fingerprint tokens derived from the active
///    source (unique match).
/// 5. Hand-picked start: the source whose label equals the active
///    label once season/episode markers are stripped (the template
///    may have failed on a renamed file; `version_prefer` is never
///    a hand-pick fallback). Otherwise `preference` (active
///    version's label first, then `dev.version_prefer`), falling
///    back to index 0.
///
/// Returns `None` only for an episode with no source.
#[allow(clippy::too_many_arguments)]
fn pick_alt_source<'a>(
    item: &'a Item,
    current_source_id: &str,
    current_path: &str,
    template_re: Option<&Regex>,
    filter_tokens: &[String],
    preference: &[String],
    prefer_rules: &[String],
    hand_picked: bool,
) -> Option<&'a MediaSource> {
    if !current_source_id.is_empty()
        && let Some(found) = item
            .media_sources
            .iter()
            .find(|s| s.id == current_source_id)
    {
        return Some(found);
    }
    if !current_path.is_empty()
        && let Some(found) = item
            .media_sources
            .iter()
            .find(|s| paths_equal(&s.path, current_path))
    {
        return Some(found);
    }
    if item.media_sources.is_empty() {
        return None;
    }
    // version_prefer first for every non-current episode: only when a rule
    // actually matches a label, so an episode with no preferred version
    // still follows the current version via the template/tokens below.
    if !prefer_rules.is_empty() {
        // Shared regex semantics, per candidate: release label and
        // file basename, so anchored/alternation rules behave the
        // same as in the legacy shape.
        let candidates: Vec<Vec<String>> = item
            .media_sources
            .iter()
            .map(|s| vec![version_label(s), basename(&s.path).to_lowercase()])
            .collect();
        if let Some(index) = pick_by_prefer_rules(&candidates, prefer_rules) {
            return item.media_sources.get(index);
        }
    }
    if let Some(re) = template_re {
        let mut matched = item
            .media_sources
            .iter()
            .filter(|s| source_matches_template(s, re));
        if let Some(first) = matched.next()
            && matched.next().is_none()
        {
            return Some(first);
        }
    }
    if !filter_tokens.is_empty() {
        let mut matched = item
            .media_sources
            .iter()
            .filter(|s| source_matches_tokens(s, filter_tokens));
        if let Some(first) = matched.next()
            && matched.next().is_none()
        {
            return Some(first);
        }
    }
    if hand_picked {
        // Follow the hand pick by label identity alone; never
        // fall through to version_prefer (preference carries no
        // prefer rules in this mode, and the stripped-label match
        // survives episode-number changes in the label).
        if let Some(active) = preference.first() {
            let want = normalized_version_label(active);
            if !want.is_empty()
                && let Some(found) = item.media_sources.iter().find(|s| {
                    normalized_version_label(&version_label(s)) == want
                        || normalized_version_label(basename(&s.path)) == want
                })
            {
                return Some(found);
            }
        }
        return item.media_sources.first();
    }
    let labels: Vec<String> =
        item.media_sources.iter().map(version_label).collect();
    let index = select_version_index(&labels, preference);
    item.media_sources.get(index)
}

/// Project the chosen source onto a single-version item.
///
/// The shared per-episode builder expects one item to mean one version, so the
/// chosen source's own `ItemId` becomes the item id (addressing the right Emby
/// item — the played version stays in sync with the selection) and its media
/// path becomes the item path, while episode metadata (indices, name, provider
/// ids, series) is inherited from the parent item.
fn version_item(parent: &Item, source: &MediaSource) -> Item {
    let id = source
        .item_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&parent.id)
        .to_owned();
    Item {
        id,
        path: Some(source.path.clone()),
        media_sources: vec![source.clone()],
        ..parent.clone()
    }
}

/// Whether `items` carry the legacy one-item-per-version shape instead of the
/// collapsed alternate shape — detected when some episode (keyed by parent and
/// index number) appears more than once. A server that ignored the
/// `AlternateMediaSources` request returns this legacy shape, which the caller
/// must route to [`crate::list_episodes::assemble_episodes`] instead.
#[must_use]
pub fn looks_like_legacy_shape(items: &[Item]) -> bool {
    let mut seen: Vec<(Option<i64>, i64)> = Vec::new();
    for item in items {
        let Some(index) = item.index_number else {
            // Items with no index cannot be keyed; skip them for this signal.
            continue;
        };
        let key = (item.parent_index_number, index);
        if seen.contains(&key) {
            return true;
        }
        seen.push(key);
    }
    false
}

/// Assemble the playlist from the alternate (`AlternateMediaSources`) shape.
///
/// Each fetched item is already one episode whose `MediaSources` lists every
/// version. One source is selected per episode — the active version for the
/// current episode, the preferred version elsewhere — and the resulting
/// one-version-per-episode items are handed to the shared
/// [`finalize_playlist`] tail.
#[must_use]
pub fn assemble_episodes_alt(
    ctx: &ListContext,
    fetched: &[Item],
) -> Vec<PlaybackData> {
    let current_id = ctx.base.media_source_id.as_str();
    let current_path = ctx.base.file_path.as_str();
    let current_match: Option<(&Item, &MediaSource)> =
        fetched.iter().find_map(|item| {
            item.media_sources
                .iter()
                .find(|s| {
                    (!current_id.is_empty() && s.id == current_id)
                        || (!current_path.is_empty()
                            && paths_equal(&s.path, current_path))
                })
                .map(|s| (item, s))
        });

    let template_re = match current_match {
        Some((parent, src)) => build_alt_template_regex(
            parent.parent_index_number,
            parent.index_number,
            &src.path,
            &src.name,
        ),
        None if !current_path.is_empty() => build_alt_template_regex(
            ctx.base.season_number,
            ctx.base.index,
            current_path,
            "",
        ),
        None => None,
    };

    let filter_tokens: Vec<String> = match current_match {
        Some((_, src)) => {
            let from_path =
                extract_filter_tokens(&ctx.config.version_filter, &src.path)
                    .unwrap_or_default();
            if !from_path.is_empty() {
                from_path
            } else {
                extract_filter_tokens(&ctx.config.version_filter, &src.name)
                    .unwrap_or_default()
            }
        }
        None => extract_filter_tokens(&ctx.config.version_filter, current_path)
            .unwrap_or_default(),
    };

    // Fallback only (no version_prefer rule matched an episode): the label
    // of the version the user is watching takes top preference so the rest
    // of the season follows the same release whenever it is available.
    let mut preference: Vec<String> = Vec::new();
    if let Some((_, src)) = current_match {
        // Escaped: preference matching is regex now, and the
        // active label is a literal, not a pattern. Hand-picked
        // mode compares it stripped, where escaping is inert
        // only if undone — so keep the raw label there.
        let label = version_label(src);
        preference.push(if ctx.version_hand_picked {
            label
        } else {
            regex::escape(&label)
        });
    }
    if !ctx.version_hand_picked {
        preference.extend(ctx.config.version_prefer.iter().cloned());
    }

    let mut episodes: Vec<Item> = fetched
        .iter()
        .filter_map(|item| {
            let source = pick_alt_source(
                item,
                current_id,
                current_path,
                template_re.as_ref(),
                &filter_tokens,
                &preference,
                if ctx.config.version_prefer_for_playlist
                    && !ctx.version_hand_picked
                {
                    &ctx.config.version_prefer
                } else {
                    &[]
                },
                ctx.version_hand_picked,
            )?;
            Some(version_item(item, source))
        })
        .collect();
    episodes.sort_by_key(|item| (item.parent_index_number, item.index_number));

    debug!(
        "assemble_episodes_alt: selected {} of {} fetched episodes \
         (current_id={:?}, template_active={}, filter_tokens={:?}, \
          preference={:?}, prefer_rules={:?}, prefer_enabled={}, \
          version_hand_picked={})",
        episodes.len(),
        fetched.len(),
        current_id,
        template_re.is_some(),
        filter_tokens,
        preference,
        ctx.config.version_prefer,
        ctx.config.version_prefer_for_playlist,
        ctx.version_hand_picked
    );

    finalize_playlist(ctx, &episodes)
}

#[cfg(test)]
mod tests {
    use etlp_core::Server;

    use super::*;
    use crate::parse::EmbyParseConfig;

    /// One source in the alternate shape: id `mediasource_<item>` plus the
    /// matching `ItemId`, a release label and a media path carrying that label.
    fn source(item: &str, label: &str) -> MediaSource {
        MediaSource {
            id: format!("mediasource_{item}"),
            item_id: Some(item.to_owned()),
            name: label.to_owned(),
            path: format!("/mnt/media/S01E0x {label}.mkv"),
            run_time_ticks: Some(12_000_000_000),
            ..MediaSource::default()
        }
    }

    /// One collapsed episode with all its versions, ordered Baha/LINETV/CR.
    fn alt_episode(primary_item: &str, index: i64) -> Item {
        Item {
            id: primary_item.to_owned(),
            path: Some(format!("/mnt/strm/S01E0{index}.strm")),
            parent_index_number: Some(1),
            index_number: Some(index),
            media_sources: vec![
                source(&format!("{primary_item}0"), "WEB-DL.Baha"),
                source(&format!("{primary_item}1"), "WEB-DL.LINETV"),
                source(&format!("{primary_item}2"), "WEB-DL.CR"),
            ],
            ..Item::default()
        }
    }

    #[test]
    fn pick_alt_source_falls_back_to_path_when_id_mismatches() {
        let ep = alt_episode("29", 1);
        // ID doesn't match, but path matches with alternate separators
        let chosen = pick_alt_source(
            &ep,
            "mismatched_id",
            r"\mnt\media\S01E0x WEB-DL.LINETV.mkv",
            None,
            &[],
            &[],
            &[],
            false,
        )
        .expect("a source");
        assert_eq!(chosen.id, "mediasource_291");
        assert_eq!(chosen.name, "WEB-DL.LINETV");
    }

    #[test]
    fn pick_alt_source_prefers_current_id() {
        let ep = alt_episode("29", 1);
        // Current selection is the LINETV source -> it wins over preference.
        let chosen = pick_alt_source(
            &ep,
            "mediasource_291",
            "",
            None,
            &[],
            &[],
            &[],
            false,
        )
        .expect("a source");
        assert_eq!(chosen.id, "mediasource_291");
        assert_eq!(chosen.name, "WEB-DL.LINETV");
    }

    #[test]
    fn pick_alt_source_falls_back_to_preference_label() {
        let ep = alt_episode("30", 2);
        // Not the current episode (no id match); preference points to LINETV.
        let preference = vec!["web-dl.linetv".to_owned()];
        let chosen = pick_alt_source(
            &ep,
            "mediasource_291",
            "",
            None,
            &[],
            &preference,
            &[],
            false,
        )
        .expect("a source");
        assert_eq!(chosen.name, "WEB-DL.LINETV");
    }

    #[test]
    fn pick_alt_source_defaults_to_first_without_preference() {
        let ep = alt_episode("31", 3);
        let chosen =
            pick_alt_source(&ep, "absent", "", None, &[], &[], &[], false)
                .expect("a source");
        assert_eq!(chosen.name, "WEB-DL.Baha");
    }

    #[test]
    fn version_item_addresses_the_versions_own_item() {
        let ep = alt_episode("29", 1);
        let src = ep.media_sources.get(1).expect("LINETV source, ItemId 291");
        let item = version_item(&ep, src);
        assert_eq!(item.id, "291", "must address the version's own item id");
        assert_eq!(item.path.as_deref(), Some(src.path.as_str()));
        assert_eq!(item.media_sources.len(), 1);
        // Episode metadata is inherited from the parent.
        assert_eq!(item.index_number, Some(1));
        assert_eq!(item.parent_index_number, Some(1));
    }

    fn base_playing(current_source_id: &str) -> PlaybackData {
        PlaybackData {
            server: Server::Emby,
            scheme: "https".into(),
            netloc: "h:8096".into(),
            api_key: "KEY".into(),
            device_id: "DEV".into(),
            play_session_id: "ps".into(),
            server_version: "4.9.5.0".into(),
            media_source_id: current_source_id.into(),
            ..PlaybackData::default()
        }
    }

    #[test]
    fn legacy_shape_detected_by_duplicate_episode_keys() {
        // Two items share key (1, 1) -> legacy one-item-per-version shape.
        let legacy = vec![
            Item {
                id: "a".into(),
                parent_index_number: Some(1),
                index_number: Some(1),
                ..Item::default()
            },
            Item {
                id: "b".into(),
                parent_index_number: Some(1),
                index_number: Some(1),
                ..Item::default()
            },
        ];
        assert!(looks_like_legacy_shape(&legacy));
        // The collapsed alternate shape has one item per episode.
        let collapsed = vec![alt_episode("29", 1), alt_episode("30", 2)];
        assert!(!looks_like_legacy_shape(&collapsed));
    }

    #[test]
    fn assemble_keeps_selected_version_and_stays_consistent() {
        // Watching episode 1's LINETV version (item 291). The playlist must
        // pin episode 1 to that exact version and pick LINETV for episode 2.
        let cfg = EmbyParseConfig::default();
        let played = base_playing("mediasource_291");
        let ctx = ListContext {
            base: &played,
            episodes_info: &[],
            season_id: "s1",
            playlist: false,
            config: &cfg,
            version_hand_picked: false,
        };
        let fetched = vec![alt_episode("29", 1), alt_episode("30", 2)];
        let result = assemble_episodes_alt(&ctx, &fetched);

        assert_eq!(result.len(), 2);
        let ep1 = result.first().expect("ep1");
        assert_eq!(
            ep1.item_id, "291",
            "current episode keeps selected version"
        );
        assert_eq!(ep1.media_source_id, "mediasource_291");
        assert!(ep1.stream_url.contains("/emby/videos/291/"));

        let ep2 = result.get(1).expect("ep2");
        assert_eq!(
            ep2.item_id, "301",
            "next episode follows same LINETV release"
        );
        assert_eq!(ep2.media_source_id, "mediasource_301");
    }

    #[test]
    fn assemble_prefer_wins_over_selected_version_with_season_episode_names() {
        // MediaSource names include S03Exx, version_prefer ranks CHDWEB/MWeb,
        // and playback starts on the plain WEB version of episode 3
        // (default start, not hand-picked). The starting episode keeps
        // its version; every other episode follows
        // version_prefer (episode 1 -> MWeb, episode 2 -> CHDWEB).
        let make_src = |id: &str, name: &str, ext: &str| MediaSource {
            id: format!("ms_{id}"),
            item_id: Some(id.to_owned()),
            name: name.to_owned(),
            path: format!("/Media-A/Show/Season 3/{name}.{ext}"),
            run_time_ticks: Some(12_000_000_000),
            ..MediaSource::default()
        };

        let ep1 = Item {
            id: "ep1".into(),
            parent_index_number: Some(3),
            index_number: Some(1),
            media_sources: vec![
                make_src(
                    "1_plain",
                    "魔鬼的计谋 - S03E01 - 1080p - WEB - x264",
                    "mp4",
                ),
                make_src(
                    "1_mweb",
                    "魔鬼的计谋 - S03E01 - 1080p - WEB-DL - x264 - DDP 5.1 - MWeb",
                    "mkv",
                ),
            ],
            ..Item::default()
        };
        // Episode 2 lacks the plain version -> should fall back to version_prefer.
        let ep2 = Item {
            id: "ep2".into(),
            parent_index_number: Some(3),
            index_number: Some(2),
            media_sources: vec![
                make_src(
                    "2_other",
                    "魔鬼的计谋 - S03E02 - 720p - WEB - x264",
                    "mkv",
                ),
                make_src(
                    "2_chd",
                    "魔鬼的计谋 - S03E02 - 1080p - WEB-DL - x264 - AAC 5.1 - CHDWEB",
                    "mkv",
                ),
            ],
            ..Item::default()
        };
        let ep3 = Item {
            id: "ep3".into(),
            parent_index_number: Some(3),
            index_number: Some(3),
            media_sources: vec![
                make_src(
                    "3_plain",
                    "魔鬼的计谋 - S03E03 - 1080p - WEB - x264",
                    "mkv",
                ),
                make_src(
                    "3_chd",
                    "魔鬼的计谋 - S03E03 - 1080p - WEB-DL - x264 - AAC 5.1 - CHDWEB",
                    "mkv",
                ),
            ],
            ..Item::default()
        };

        let cfg = EmbyParseConfig {
            version_prefer: vec!["CHDWEB".into(), "MWeb".into()],
            version_prefer_for_playlist: true,
            ..EmbyParseConfig::default()
        };
        let mut played = base_playing("ms_3_plain");
        played.file_path =
            "/Media-A/Show/Season 3/魔鬼的计谋 - S03E03 - 1080p - WEB - x264.mkv"
                .into();
        let ctx = ListContext {
            base: &played,
            episodes_info: &[],
            season_id: "s3",
            playlist: false,
            config: &cfg,
            version_hand_picked: false,
        };

        let result = assemble_episodes_alt(&ctx, &[ep1, ep2, ep3]);
        let ids: Vec<&str> =
            result.iter().map(|e| e.item_id.as_str()).collect();
        assert_eq!(ids, vec!["1_mweb", "2_chd", "3_plain"]);
    }

    #[test]
    fn assemble_prefer_wins_over_fingerprint_and_template() {
        // Episode 1 is `baha@adweb` (default start, kept), episode 2
        // renamed to `baha@newweb`. `CR` is in version_prefer, so episodes
        // 2 and 3 play CR even though the version_filter fingerprint would
        // follow Baha.
        let make_src = |id: &str, name: &str| MediaSource {
            id: format!("ms_{id}"),
            item_id: Some(id.to_owned()),
            name: name.to_owned(),
            path: format!("/media/Show/{name}.mkv"),
            run_time_ticks: Some(12_000_000_000),
            ..MediaSource::default()
        };

        let ep1 = Item {
            id: "ep1".into(),
            parent_index_number: Some(1),
            index_number: Some(1),
            media_sources: vec![
                make_src("1_cr", "Show - S01E01 - 1080p - CR"),
                make_src("1_baha", "Show - S01E01 - 1080p - baha@adweb"),
            ],
            ..Item::default()
        };
        let ep2 = Item {
            id: "ep2".into(),
            parent_index_number: Some(1),
            index_number: Some(2),
            media_sources: vec![
                make_src("2_cr", "Show - S01E02 - 1080p - CR"),
                make_src("2_baha", "Show - S01E02 - 1080p - baha@newweb"),
            ],
            ..Item::default()
        };
        // Episode 3 also has CR -> version_prefer picks it.
        let ep3 = Item {
            id: "ep3".into(),
            parent_index_number: Some(1),
            index_number: Some(3),
            media_sources: vec![
                make_src("3_baha_v1", "Show - S01E03 - 1080p - baha@v1"),
                make_src("3_baha_v2", "Show - S01E03 - 1080p - baha@v2"),
                make_src("3_cr", "Show - S01E03 - 1080p - CR"),
            ],
            ..Item::default()
        };

        let cfg = EmbyParseConfig {
            version_filter: "Baha|CR".into(),
            version_prefer: vec!["CR".into()],
            version_prefer_for_playlist: true,
            ..EmbyParseConfig::default()
        };
        let mut played = base_playing("ms_1_baha");
        played.file_path =
            "/media/Show/Show - S01E01 - 1080p - baha@adweb.mkv".into();
        let ctx = ListContext {
            base: &played,
            episodes_info: &[],
            season_id: "s1",
            playlist: false,
            config: &cfg,
            version_hand_picked: false,
        };

        let result = assemble_episodes_alt(&ctx, &[ep1, ep2, ep3]);
        let ids: Vec<&str> =
            result.iter().map(|e| e.item_id.as_str()).collect();
        assert_eq!(ids, vec!["1_baha", "2_cr", "3_cr"]);
    }
    #[test]
    fn assemble_next_episode_upgrades_to_preferred_version() {
        // User scenario: prefer A then B. Episode 1 only has B; episode 2
        // has A and B. Autoplay must play A on episode 2, not follow B.
        let make_src = |id: &str, label: &str| MediaSource {
            id: format!("ms_{id}"),
            item_id: Some(id.to_owned()),
            name: label.to_owned(),
            path: format!("/media/Show {label}.mkv"),
            run_time_ticks: Some(12_000_000_000),
            ..MediaSource::default()
        };
        let ep1 = Item {
            id: "ep1".into(),
            parent_index_number: Some(1),
            index_number: Some(1),
            media_sources: vec![make_src("1_b", "VersionB")],
            ..Item::default()
        };
        let ep2 = Item {
            id: "ep2".into(),
            parent_index_number: Some(1),
            index_number: Some(2),
            media_sources: vec![
                make_src("2_b", "VersionB"),
                make_src("2_a", "VersionA"),
            ],
            ..Item::default()
        };
        let cfg = EmbyParseConfig {
            version_prefer: vec!["VersionA".into(), "VersionB".into()],
            version_prefer_for_playlist: true,
            ..EmbyParseConfig::default()
        };
        assert!(cfg.version_prefer_for_playlist);
        let played = base_playing("ms_1_b");
        let ctx = ListContext {
            base: &played,
            episodes_info: &[],
            season_id: "s1",
            playlist: false,
            config: &cfg,
            version_hand_picked: false,
        };
        let result = assemble_episodes_alt(&ctx, &[ep1, ep2]);
        let ids: Vec<&str> =
            result.iter().map(|e| e.item_id.as_str()).collect();
        assert_eq!(ids, vec!["1_b", "2_a"]);
    }

    #[test]
    fn assemble_default_start_next_episode_prefers() {
        // Default start on B (episode 1 only had B in the scenario
        // above; here the start simply was not hand-picked): episode
        // 2 follows version_prefer (A), not the starting version.
        let make_src = |id: &str, label: &str| MediaSource {
            id: format!("ms_{id}"),
            item_id: Some(id.to_owned()),
            name: label.to_owned(),
            path: format!("/media/Show {label}.mkv"),
            run_time_ticks: Some(12_000_000_000),
            ..MediaSource::default()
        };
        let ep = |n: i64| Item {
            id: format!("ep{n}"),
            parent_index_number: Some(1),
            index_number: Some(n),
            media_sources: vec![
                make_src(&format!("{n}_a"), "VersionA"),
                make_src(&format!("{n}_b"), "VersionB"),
            ],
            ..Item::default()
        };
        let cfg = EmbyParseConfig {
            version_prefer: vec!["VersionA".into(), "VersionB".into()],
            version_prefer_for_playlist: true,
            ..EmbyParseConfig::default()
        };
        let played = base_playing("ms_1_b");
        let ctx = ListContext {
            base: &played,
            episodes_info: &[],
            season_id: "s1",
            playlist: false,
            config: &cfg,
            version_hand_picked: false,
        };
        let result = assemble_episodes_alt(&ctx, &[ep(1), ep(2)]);
        let ids: Vec<&str> =
            result.iter().map(|e| e.item_id.as_str()).collect();
        assert_eq!(ids, vec!["1_b", "2_a"]);
    }
    #[test]
    fn assemble_follows_selected_version_with_season_episode_names_over_prefer()
    {
        // Hand-picked plain WEB on S03E03; S03E04's plain file was
        // renamed so template/fingerprint matching fails and the
        // active label carries S03E03. The hand pick must still
        // follow by stripped label, never fall back to the
        // version_prefer winner CHDWEB (listed first).
        let make_src = |id: &str, name: &str, path: &str| MediaSource {
            id: format!("ms_{id}"),
            item_id: Some(id.to_owned()),
            name: name.to_owned(),
            path: path.to_owned(),
            run_time_ticks: Some(12_000_000_000),
            ..MediaSource::default()
        };
        let ep3 = Item {
            id: "ep3".into(),
            parent_index_number: Some(3),
            index_number: Some(3),
            media_sources: vec![
                make_src(
                    "3_plain",
                    "Show - S03E03 - 1080p - WEB - x264",
                    "/media/Show.S03E03.WEB.mkv",
                ),
                make_src(
                    "3_chd",
                    "Show - S03E03 - 1080p - WEB-DL - CHDWEB",
                    "/media/Show.S03E03.CHDWEB.mkv",
                ),
            ],
            ..Item::default()
        };
        let ep4 = Item {
            id: "ep4".into(),
            parent_index_number: Some(3),
            index_number: Some(4),
            media_sources: vec![
                make_src(
                    "4_chd",
                    "Show - S03E04 - 1080p - WEB-DL - CHDWEB",
                    "/media/other-a.mkv",
                ),
                make_src(
                    "4_plain",
                    "Show - S03E04 - 1080p - WEB - x264",
                    "/media/renamed.mkv",
                ),
            ],
            ..Item::default()
        };
        let cfg = EmbyParseConfig {
            version_prefer: vec!["CHDWEB".into()],
            version_prefer_for_playlist: true,
            ..EmbyParseConfig::default()
        };
        let mut played = base_playing("ms_3_plain");
        played.file_path = "/media/Show.S03E03.WEB.mkv".into();
        let ctx = ListContext {
            base: &played,
            episodes_info: &[],
            season_id: "s3",
            playlist: false,
            config: &cfg,
            version_hand_picked: true,
        };
        let result = assemble_episodes_alt(&ctx, &[ep3, ep4]);
        let ids: Vec<&str> =
            result.iter().map(|e| e.item_id.as_str()).collect();
        assert_eq!(ids, vec!["3_plain", "4_plain"]);
    }

    #[test]
    fn assemble_prefer_regex_alternation_matches_alt_labels() {
        // Same regex semantics as legacy: CHDWEB|MWeb is one rule.
        let make_src = |id: &str, label: &str| MediaSource {
            id: format!("ms_{id}"),
            item_id: Some(id.to_owned()),
            name: label.to_owned(),
            path: format!("/media/Show {label}.mkv"),
            run_time_ticks: Some(12_000_000_000),
            ..MediaSource::default()
        };
        let ep1 = Item {
            id: "ep1".into(),
            parent_index_number: Some(1),
            index_number: Some(1),
            media_sources: vec![make_src("1_baha", "Baha")],
            ..Item::default()
        };
        let ep2 = Item {
            id: "ep2".into(),
            parent_index_number: Some(1),
            index_number: Some(2),
            media_sources: vec![
                make_src("2_baha", "Baha"),
                make_src("2_mweb", "MWeb"),
            ],
            ..Item::default()
        };
        let cfg = EmbyParseConfig {
            version_prefer: vec!["CHDWEB|MWeb".into()],
            version_prefer_for_playlist: true,
            ..EmbyParseConfig::default()
        };
        let played = base_playing("ms_1_baha");
        let ctx = ListContext {
            base: &played,
            episodes_info: &[],
            season_id: "s1",
            playlist: false,
            config: &cfg,
            version_hand_picked: false,
        };
        let result = assemble_episodes_alt(&ctx, &[ep1, ep2]);
        let ids: Vec<&str> =
            result.iter().map(|e| e.item_id.as_str()).collect();
        assert_eq!(ids, vec!["1_baha", "2_mweb"]);
    }

    #[test]
    fn assemble_hand_picked_start_followed_by_next_episode() {
        // Hand-picking B on episode 1 (A preferred and available):
        // episode 2 follows the hand pick (B), not version_prefer.
        let make_src = |id: &str, label: &str| MediaSource {
            id: format!("ms_{id}"),
            item_id: Some(id.to_owned()),
            name: label.to_owned(),
            path: format!("/media/Show {label}.mkv"),
            run_time_ticks: Some(12_000_000_000),
            ..MediaSource::default()
        };
        let ep = |n: i64| Item {
            id: format!("ep{n}"),
            parent_index_number: Some(1),
            index_number: Some(n),
            media_sources: vec![
                make_src(&format!("{n}_a"), "VersionA"),
                make_src(&format!("{n}_b"), "VersionB"),
            ],
            ..Item::default()
        };
        let cfg = EmbyParseConfig {
            version_prefer: vec!["VersionA".into(), "VersionB".into()],
            version_prefer_for_playlist: true,
            ..EmbyParseConfig::default()
        };
        let played = base_playing("ms_1_b");
        let ctx = ListContext {
            base: &played,
            episodes_info: &[],
            season_id: "s1",
            playlist: false,
            config: &cfg,
            version_hand_picked: true,
        };
        let result = assemble_episodes_alt(&ctx, &[ep(1), ep(2)]);
        let ids: Vec<&str> =
            result.iter().map(|e| e.item_id.as_str()).collect();
        assert_eq!(ids, vec!["1_b", "2_b"]);
    }
}
