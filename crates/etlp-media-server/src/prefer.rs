//! Per-episode version preference for playlists.
//!
//! When a season exposes several versions per episode, the playlist must pick
//! one version for every episode key. The chosen version follows, in order:
//!
//! 1. a single available version — taken as-is;
//! 2. for the currently playing key, the version matching the played file
//!    (a hand-picked starting version is respected);
//! 3. when the start was not hand-picked, the first `version_prefer`
//!    regex that matches a version name — every other episode
//!    follows `version_prefer`, not the version the playlist
//!    happened to start on;
//! 4. otherwise (hand-picked start, or no rule matches) the version
//!    already selected by the ini regex filter (`ep_success_map`,
//!    i.e. following the current/hand-picked version); a hand-picked
//!    start then matches the hand pick's episode-stripped label
//!    (renamed-file follow, same as the alternate shape), and only
//!    then the first version. A hand-picked start never falls back
//!    to `version_prefer`: following the hand pick is the point.
//!
//! Rule matching is the shared [`crate::version::pick_by_prefer_rules`]
//! semantics: ordered case-insensitive regexes over each version's
//! basename individually (anchors and alternation work, empty rules
//! are skipped), identical to the alternate shape and the initial
//! source pick.

use tracing::debug;

use crate::dto::Item;
use crate::version::{normalized_version_label, pick_by_prefer_rules};

/// Group `eps_data` by their parallel `cur_list` key, preserving first-seen key
/// order (the Python `defaultdict(list)` insertion order).
fn group_by_key<'a>(
    cur_list: &[String],
    eps_data: &'a [Item],
) -> Vec<(String, Vec<&'a Item>)> {
    let mut groups: Vec<(String, Vec<&'a Item>)> = Vec::new();
    for (key, item) in cur_list.iter().zip(eps_data.iter()) {
        match groups.iter_mut().find(|(k, _)| k == key) {
            Some((_, items)) => items.push(item),
            None => groups.push((key.clone(), vec![item])),
        }
    }
    groups
}

/// The lowercased basename of a path.
fn basename(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_lowercase()
}

/// Every name identifying this version: the item `Path` basename
/// plus the first media source's path basename and `Name`. The
/// item path can be a display/strm path while the real media
/// filename lives on the source (the alternate shape matches
/// label + basename for the same reason), so rule and hand-pick
/// label matching both consult all of them. Empty names dropped.
fn version_names(item: &Item) -> Vec<String> {
    let mut names = vec![basename(item.path.as_deref().unwrap_or(""))];
    if let Some(source) = item.media_sources.first() {
        names.push(basename(&source.path));
        names.push(source.name.to_lowercase());
    }
    names.retain(|name| !name.is_empty());
    // Recorded residual: dedup() only removes adjacent duplicates,
    // so a non-adjacent repeat can survive. Harmless — matching
    // just compares the same name twice; no semantic effect.
    names.dedup();
    names
}

/// Whether `file_path` identifies this version (its `Path` or first source).
///
/// Recorded residual: current-item location relies on this
/// path-identity model. If several version items of the current
/// episode share the exact same generic .strm `Path` and nothing
/// in the path distinguishes them, the first such item is taken
/// as the played one. That is a limitation of the pre-existing
/// `is_played_version`/`file_path` identity model, not introduced
/// by the hand-picked label follow; fixing it would need a new
/// identity signal, out of proportion to the bounded consequence
/// (following the first version on those episodes).
fn is_played_version(item: &Item, file_path: &str) -> bool {
    // Empty identity never matches: a null Path normalised to "" on both
    // sides would otherwise crown the first path-less version as played.
    if file_path.is_empty() {
        return false;
    }
    if item.path.as_deref() == Some(file_path) {
        return true;
    }
    item.media_sources
        .first()
        .is_some_and(|s| s.path == file_path)
}

/// Pick the preferred version among `sources` by the ordered
/// `version_prefer` rules, or `None` when no rule matches.
fn pick_by_rules<'a>(
    sources: &[&'a Item],
    rules: &[String],
) -> Option<&'a Item> {
    let candidates: Vec<Vec<String>> =
        sources.iter().map(|s| version_names(s)).collect();
    let picked = pick_by_prefer_rules(&candidates, rules)
        .and_then(|index| sources.get(index).copied());
    debug!(
        "pick_by_rules: rules={rules:?} candidates={candidates:?} -> {:?}",
        picked.and_then(|item| item.path.as_deref())
    );
    picked
}

/// Follow the hand pick by label identity: try labels most
/// specific first and take a label only when it matches exactly
/// one source — a generic display-path label matching every
/// version must not crown the first source.
fn pick_by_hand_picked_labels<'a>(
    sources: &[&'a Item],
    labels: &[String],
) -> Option<&'a Item> {
    labels.iter().find_map(|label| {
        let mut matches = sources.iter().copied().filter(|s| {
            version_names(s)
                .iter()
                .any(|name| normalized_version_label(name) == *label)
        });
        match (matches.next(), matches.next()) {
            (Some(only), None) => Some(only),
            _ => None,
        }
    })
}

/// Choose one version per episode key for the playlist.
///
/// Returns `None` when the feature is disabled or no `version_prefer` rules are
/// configured. `ep_success_map` maps an
/// episode key to the version already chosen by the ini regex filter;
/// `current_key`/`file_path` identify the episode being played now.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn version_prefer_for_playlist(
    cur_list: &[String],
    eps_data: &[Item],
    ep_success_map: &[(String, Item)],
    current_key: &str,
    file_path: &str,
    rules: &[String],
    enabled: bool,
    hand_picked: bool,
) -> Option<Vec<Item>> {
    if !enabled || rules.is_empty() {
        return None;
    }
    // Hand-picked version identities for the renamed-file follow
    // below, most specific first: the played item's version names
    // (source name/path before the item display path, which may
    // be a generic .strm path carrying no version identity),
    // then the played file basename. Episode markers stripped.
    let hand_picked_labels: Vec<String> = if hand_picked {
        let mut labels: Vec<String> = cur_list
            .iter()
            .zip(eps_data.iter())
            .find(|(key, item)| {
                key.as_str() == current_key
                    && is_played_version(item, file_path)
            })
            .map(|(_, item)| {
                version_names(item)
                    .into_iter()
                    .rev()
                    .map(|name| normalized_version_label(&name))
                    .collect()
            })
            .unwrap_or_default();
        labels.push(normalized_version_label(&basename(file_path)));
        labels.retain(|label| !label.is_empty());
        labels.dedup();
        labels
    } else {
        Vec::new()
    };
    let groups = group_by_key(cur_list, eps_data);
    debug!(
        "version_prefer_for_playlist: {} groups {} rules current_key={:?}",
        groups.len(),
        rules.len(),
        current_key
    );
    // Cap the per-group selection trace so a large season does not flood the
    // log; a trailing line reports how many selections were suppressed.
    const MAX_PICK_LOG: usize = 10;
    let mut result = Vec::with_capacity(groups.len());
    let mut logged = 0usize;
    for (key, sources) in groups {
        let Some(first) = sources.first() else {
            continue;
        };
        if sources.len() == 1 {
            result.push((*first).clone());
            continue;
        }
        let (picked, reason): (&Item, &str) = if key == current_key {
            let played = sources
                .iter()
                .find(|s| is_played_version(s, file_path))
                .copied()
                .unwrap_or(*first);
            (played, "by-played-file")
        } else if !hand_picked
            && let Some(picked) = pick_by_rules(&sources, rules)
        {
            (picked, "by-prefer-rule")
        } else if let Some((_, ep)) =
            ep_success_map.iter().find(|(k, _)| *k == key)
        {
            (ep, "by-filter")
        } else if hand_picked
            && let Some(picked) =
                pick_by_hand_picked_labels(&sources, &hand_picked_labels)
        {
            // Template/filter heuristics missed (renamed file):
            // follow the hand pick by label identity, even when
            // it is not the first source — never version_prefer.
            (picked, "by-hand-picked-label")
        } else {
            // Hand-picked start with no follow-current match, or
            // no rule matched: first version. Never re-apply
            // version_prefer here — for a hand pick that would
            // silently undo the user's choice on exactly the
            // episodes the follow heuristics could not resolve.
            (*first, "by-first")
        };
        if logged < MAX_PICK_LOG {
            debug!(
                "    -> {}: {:?}",
                reason,
                picked.path.as_deref().unwrap_or("?")
            );
        }
        logged += 1;
        result.push(picked.clone());
    }
    if logged > MAX_PICK_LOG {
        debug!(
            "    -> … {} more selections (suppressed)",
            logged - MAX_PICK_LOG
        );
    }
    debug!(
        "version_prefer_for_playlist: selected {} episodes",
        result.len()
    );
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::MediaSource;

    fn item(id: &str, path: &str) -> Item {
        Item {
            id: id.to_owned(),
            path: Some(path.to_owned()),
            ..Item::default()
        }
    }

    #[test]
    fn empty_file_path_never_identifies_played_version() {
        // Null Path normalised to "" on both sides must not crown the
        // first path-less version; the caller then keeps the first
        // version only via its explicit fallback, not via identity.
        let mut pathless = item("pathless", "");
        pathless.media_sources = vec![MediaSource {
            path: String::new(),
            ..MediaSource::default()
        }];
        assert!(!is_played_version(&pathless, ""));
        assert!(!is_played_version(&item("none", "/m/x.mkv"), ""));
        // Real identity still matches, via Path and via first source.
        assert!(is_played_version(&item("a", "/m/x.mkv"), "/m/x.mkv"));
        let mut via_source = item("b", "/m/other.mkv");
        via_source.media_sources = vec![MediaSource {
            path: "/m/x.mkv".to_owned(),
            ..MediaSource::default()
        }];
        assert!(is_played_version(&via_source, "/m/x.mkv"));
    }

    #[test]
    fn disabled_or_no_rules_returns_none() {
        assert!(
            version_prefer_for_playlist(
                &[],
                &[],
                &[],
                "1-1",
                "x",
                &["vcb".to_owned()],
                false,
                false,
            )
            .is_none()
        );
        assert!(
            version_prefer_for_playlist(
                &[],
                &[],
                &[],
                "1-1",
                "x",
                &[],
                true,
                false
            )
            .is_none()
        );
    }

    #[test]
    fn single_version_taken_as_is() {
        let eps = vec![item("a", "/m/s01e01.mkv")];
        let keys = vec!["1-1".to_owned()];
        let res = version_prefer_for_playlist(
            &keys,
            &eps,
            &[],
            "1-1",
            "/m/s01e01.mkv",
            &["vcb".to_owned()],
            true,
            false,
        )
        .expect("some");
        assert_eq!(res.len(), 1);
        assert_eq!(res.first().expect("entry").id, "a");
    }

    #[test]
    fn current_key_uses_played_file() {
        // Two versions for the current key; the played file_path wins over the
        // version_prefer rule.
        let eps = vec![
            item("vcb", "/m/s01e01.VCB.mkv"),
            item("baha", "/m/s01e01.Baha.mkv"),
        ];
        let keys = vec!["1-1".to_owned(), "1-1".to_owned()];
        let res = version_prefer_for_playlist(
            &keys,
            &eps,
            &[],
            "1-1",
            "/m/s01e01.Baha.mkv",
            &["vcb".to_owned()],
            true,
            false,
        )
        .expect("some");
        assert_eq!(res.len(), 1);
        assert_eq!(res.first().expect("entry").id, "baha");
    }

    #[test]
    fn current_key_wins_even_if_ep_success_map_has_different_version() {
        let ep_open = item("open_6", "/m/s02e06.Open.strm");
        let ep_tg = item("tg_6", "/m/s02e06.TG.strm");
        let eps = vec![ep_open.clone(), ep_tg.clone()];
        let keys = vec!["2-6".to_owned(), "2-6".to_owned()];

        // Suppose ep_success_map chose Open version for key 2-6
        let ep_success_map = vec![("2-6".to_owned(), ep_open.clone())];

        let res = version_prefer_for_playlist(
            &keys,
            &eps,
            &ep_success_map,
            "2-6",
            "/m/s02e06.TG.strm",
            &["open".to_owned()],
            true,
            false,
        )
        .expect("some");

        assert_eq!(res.len(), 1);
        assert_eq!(
            res.first().expect("entry").id,
            "tg_6",
            "Current key MUST pick the played file version (Anchor First) despite ep_success_map"
        );
    }

    #[test]
    fn other_key_uses_regex_preference() {
        // A non-current key picks by the version_prefer regex (vcb wins).
        let eps = vec![
            item("baha", "/m/s01e02.Baha.mkv"),
            item("vcb", "/m/s01e02.VCB.mkv"),
        ];
        let keys = vec!["1-2".to_owned(), "1-2".to_owned()];
        let res = version_prefer_for_playlist(
            &keys,
            &eps,
            &[],
            "1-1",
            "/m/s01e01.x.mkv",
            &["vcb".to_owned()],
            true,
            false,
        )
        .expect("some");
        assert_eq!(res.len(), 1);
        assert_eq!(res.first().expect("entry").id, "vcb");
    }

    #[test]
    fn prefer_rule_wins_over_ini_filter_success() {
        let eps = vec![
            item("vcb", "/m/s01e02.VCB.mkv"),
            item("baha", "/m/s01e02.Baha.mkv"),
        ];
        let keys = vec!["1-2".to_owned(), "1-2".to_owned()];
        // ep_success_map (following the current version) chose baha, but
        // version_prefer ranks vcb first for every non-current episode.
        let chosen =
            vec![("1-2".to_owned(), item("baha", "/m/s01e02.Baha.mkv"))];
        let res = version_prefer_for_playlist(
            &keys,
            &eps,
            &chosen,
            "1-1",
            "/m/s01e01.x.mkv",
            &["vcb".to_owned()],
            true,
            false,
        )
        .expect("some");
        assert_eq!(res.first().expect("entry").id, "vcb");
    }

    #[test]
    fn ini_filter_success_used_when_no_rule_matches() {
        // No version_prefer rule matches either version: fall back to
        // following the current version via ep_success_map.
        let eps = vec![
            item("vcb", "/m/s01e02.VCB.mkv"),
            item("baha", "/m/s01e02.Baha.mkv"),
        ];
        let keys = vec!["1-2".to_owned(), "1-2".to_owned()];
        let chosen =
            vec![("1-2".to_owned(), item("baha", "/m/s01e02.Baha.mkv"))];
        let res = version_prefer_for_playlist(
            &keys,
            &eps,
            &chosen,
            "1-1",
            "/m/s01e01.x.mkv",
            &["nonexistent".to_owned()],
            true,
            false,
        )
        .expect("some");
        assert_eq!(res.first().expect("entry").id, "baha");
    }

    #[test]
    fn hand_picked_start_ini_filter_wins_over_rule() {
        // Hand-picked start: ep_success_map (following the hand
        // pick) beats the version_prefer rule for later episodes.
        let eps = vec![
            item("vcb", "/m/s01e02.VCB.mkv"),
            item("baha", "/m/s01e02.Baha.mkv"),
        ];
        let keys = vec!["1-2".to_owned(), "1-2".to_owned()];
        let chosen =
            vec![("1-2".to_owned(), item("baha", "/m/s01e02.Baha.mkv"))];
        let res = version_prefer_for_playlist(
            &keys,
            &eps,
            &chosen,
            "1-1",
            "/m/s01e01.Baha.mkv",
            &["vcb".to_owned()],
            true,
            true,
        )
        .expect("some");
        assert_eq!(res.first().expect("entry").id, "baha");
    }

    #[test]
    fn anchored_rule_and_empty_rule_semantics() {
        let eps = vec![
            item("b", "/m/Show S01E02 VersionB.mkv"),
            item("a", "/m/Show S01E02 VersionA.mkv"),
        ];
        let keys = vec!["1-2".to_owned(), "1-2".to_owned()];
        // Anchored regex matches a single basename.
        let res = version_prefer_for_playlist(
            &keys,
            &eps,
            &[],
            "1-1",
            "/m/x.mkv",
            &[r"^.*VersionA\.mkv$".to_owned()],
            true,
            false,
        )
        .expect("some");
        assert_eq!(res.first().expect("entry").id, "a");
        // Empty rule alone matches nothing: follow-current map
        // (here empty) then first version, not a forced pick.
        let chosen =
            vec![("1-2".to_owned(), item("a", "/m/Show S01E02 VersionA.mkv"))];
        let res = version_prefer_for_playlist(
            &keys,
            &eps,
            &chosen,
            "1-1",
            "/m/x.mkv",
            &["".to_owned()],
            true,
            false,
        )
        .expect("some");
        assert_eq!(res.first().expect("entry").id, "a");
    }

    #[test]
    fn hand_picked_without_filter_match_never_falls_back_to_prefer() {
        // Hand-picked B start; this episode is absent from
        // ep_success_map (template/filter failed). It must take
        // the first version, not the version_prefer winner A.
        let eps = vec![
            item("b", "/m/renamed-b.mkv"),
            item("a", "/m/Show S01E02 VersionA.mkv"),
        ];
        let keys = vec!["1-2".to_owned(), "1-2".to_owned()];
        let res = version_prefer_for_playlist(
            &keys,
            &eps,
            &[],
            "1-1",
            "/m/Show S01E01 VersionB.mkv",
            &["VersionA".to_owned(), "VersionB".to_owned()],
            true,
            true,
        )
        .expect("some");
        assert_eq!(res.first().expect("entry").id, "b");
    }

    #[test]
    fn hand_picked_second_source_followed_after_rename() {
        // Hand-picked WEB on ep3; ep4 sources are [CHD, WEB]
        // with WEB renamed (EP04 marker, other directory) and
        // absent from ep_success_map (template/filter failed).
        // Label identity must still follow WEB, not the first
        // source CHD (which is also the version_prefer winner).
        let eps = vec![
            item("chd", "/m/Show S01E04 CHD.mkv"),
            item("web", "/renamed/Show EP04 WEB.mkv"),
        ];
        let keys = vec!["1-4".to_owned(), "1-4".to_owned()];
        let res = version_prefer_for_playlist(
            &keys,
            &eps,
            &[],
            "1-3",
            "/m/Show S01E03 WEB.mkv",
            &["CHD".to_owned(), "WEB".to_owned()],
            true,
            true,
        )
        .expect("some");
        assert_eq!(res.first().expect("entry").id, "web");
    }

    #[test]
    fn matches_via_first_media_source_path() {
        let mut current = item("baha", "/other/display/path.mkv");
        current.media_sources = vec![MediaSource {
            id: "src".to_owned(),
            path: "/m/s01e01.Baha.mkv".to_owned(),
            ..MediaSource::default()
        }];
        let eps = vec![item("vcb", "/m/s01e01.VCB.mkv"), current];
        let keys = vec!["1-1".to_owned(), "1-1".to_owned()];
        let res = version_prefer_for_playlist(
            &keys,
            &eps,
            &[],
            "1-1",
            "/m/s01e01.Baha.mkv",
            &["vcb".to_owned()],
            true,
            false,
        )
        .expect("some");
        assert_eq!(res.first().expect("entry").id, "baha");
    }
    #[test]
    fn hand_picked_label_matches_first_media_source_name() {
        // Legacy item Path is a display/strm path; the real
        // version identity is on the first media source. The
        // hand-picked WEB (second source, renamed) must still
        // be followed via source path/name, not first CHD.
        let mut web = item("web", "/display/Show EP04.strm");
        web.media_sources = vec![MediaSource {
            id: "src".to_owned(),
            name: "Show EP04 WEB".to_owned(),
            path: "/media/Show EP04 WEB.mkv".to_owned(),
            ..MediaSource::default()
        }];
        let eps = vec![item("chd", "/m/Show S01E04 CHD.mkv"), web];
        let keys = vec!["1-4".to_owned(), "1-4".to_owned()];
        let res = version_prefer_for_playlist(
            &keys,
            &eps,
            &[],
            "1-3",
            "/m/Show S01E03 WEB.mkv",
            &["CHD".to_owned(), "WEB".to_owned()],
            true,
            true,
        )
        .expect("some");
        assert_eq!(res.first().expect("entry").id, "web");
    }

    #[test]
    fn hand_picked_label_from_current_item_names_when_file_path_is_strm() {
        // The played file_path itself is a generic .strm display
        // path; the WEB identity lives only on the current
        // item's media source. Labels must come from the current
        // item's version_names, and the generic display label
        // (matching both ep4 versions) must not crown CHD.
        let mut current = item("web3", "/display/Show S01E03.strm");
        current.media_sources = vec![MediaSource {
            id: "src3".to_owned(),
            name: "Show S01E03 WEB".to_owned(),
            path: "/media/Show S01E03 WEB.mkv".to_owned(),
            ..MediaSource::default()
        }];
        let mut chd = item("chd", "/display/Show S01E04.strm");
        chd.media_sources = vec![MediaSource {
            id: "src-chd".to_owned(),
            name: "Show S01E04 CHD".to_owned(),
            path: "/media/Show S01E04 CHD.mkv".to_owned(),
            ..MediaSource::default()
        }];
        let mut web = item("web", "/display/Show S01E04.strm");
        web.media_sources = vec![MediaSource {
            id: "src-web".to_owned(),
            name: "Show EP04 WEB".to_owned(),
            path: "/renamed/Show EP04 WEB.mkv".to_owned(),
            ..MediaSource::default()
        }];
        let eps = vec![current, chd, web];
        let keys = vec!["1-3".to_owned(), "1-4".to_owned(), "1-4".to_owned()];
        let res = version_prefer_for_playlist(
            &keys,
            &eps,
            &[],
            "1-3",
            "/display/Show S01E03.strm",
            &["CHD".to_owned(), "WEB".to_owned()],
            true,
            true,
        )
        .expect("some");
        assert_eq!(res.len(), 2);
        assert_eq!(res.get(1).expect("ep4").id, "web");
    }
}
