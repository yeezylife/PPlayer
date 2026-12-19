//! Per-episode version preference for playlists.
//!
//! When a season exposes several versions per episode, the playlist must pick
//! one version for every episode key. The chosen version follows, in order:
//!
//! 1. a single available version — taken as-is;
//! 2. the version already selected by the ini regex filter (`ep_success_map`);
//! 3. for the currently playing key, the version matching the played file;
//! 4. otherwise the first `version_prefer` regex that matches the joined,
//!    lowercased basenames, falling back to the first version.
//!
//! Unlike [`crate::version::select_version_index`] (substring match for the
//! initial source pick), the rules here are full regular expressions, matching
//! the Python `re.compile(rule, re.I)` behaviour.

use regex::RegexBuilder;
use tracing::debug;

use crate::dto::Item;

/// Separator used when joining per-version basenames, matching the Python
/// `'_|_'.join(...)`.
const JOIN: &str = "_|_";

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

/// The lowercased basename of an item's `Path`.
fn path_basename(item: &Item) -> String {
    let path = item.path.as_deref().unwrap_or("");
    path.rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_lowercase()
}

/// Whether `file_path` identifies this version (its `Path` or first source).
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

/// Pick the preferred version among `sources` by the ordered regex `rules`,
/// or `None` when no rule matches (the caller then keeps the first version).
fn pick_by_rules<'a>(
    sources: &[&'a Item],
    rules: &[String],
) -> Option<&'a Item> {
    let names: Vec<String> = sources.iter().map(|s| path_basename(s)).collect();
    let joined = names.join(JOIN);
    for rule in rules {
        let Ok(re) = RegexBuilder::new(rule).case_insensitive(true).build()
        else {
            continue;
        };
        if let Some(m) = re.find(&joined) {
            let prefix = joined.get(..m.start()).unwrap_or("");
            let index = prefix.matches(JOIN).count();
            if let Some(picked) = sources.get(index) {
                debug!(
                    "pick_by_rules: rule {:?} matched {:?} in joined {:?} -> {:?}",
                    rule,
                    m.as_str(),
                    joined,
                    picked.path.as_deref().unwrap_or("?")
                );
                return Some(picked);
            }
        }
    }
    debug!(
        "pick_by_rules: no rule matched joined {:?}, falling back to first",
        joined
    );
    None
}

/// Choose one version per episode key for the playlist.
///
/// Returns `None` when the feature is disabled or no `version_prefer` rules are
/// configured. `ep_success_map` maps an
/// episode key to the version already chosen by the ini regex filter;
/// `current_key`/`file_path` identify the episode being played now.
#[must_use]
pub fn version_prefer_for_playlist(
    cur_list: &[String],
    eps_data: &[Item],
    ep_success_map: &[(String, Item)],
    current_key: &str,
    file_path: &str,
    rules: &[String],
    enabled: bool,
) -> Option<Vec<Item>> {
    if !enabled || rules.is_empty() {
        return None;
    }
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
        } else if let Some((_, ep)) =
            ep_success_map.iter().find(|(k, _)| *k == key)
        {
            (ep, "by-filter")
        } else {
            (
                pick_by_rules(&sources, rules).unwrap_or(*first),
                "by-prefer-rule",
            )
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
            )
            .is_none()
        );
        assert!(
            version_prefer_for_playlist(&[], &[], &[], "1-1", "x", &[], true)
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
        )
        .expect("some");
        assert_eq!(res.len(), 1);
        assert_eq!(res.first().expect("entry").id, "vcb");
    }

    #[test]
    fn ini_filter_success_wins_over_rule() {
        let eps = vec![
            item("vcb", "/m/s01e02.VCB.mkv"),
            item("baha", "/m/s01e02.Baha.mkv"),
        ];
        let keys = vec!["1-2".to_owned(), "1-2".to_owned()];
        // ep_success_map forces the baha version for key 1-2.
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
        )
        .expect("some");
        assert_eq!(res.first().expect("entry").id, "baha");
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
        )
        .expect("some");
        assert_eq!(res.first().expect("entry").id, "baha");
    }
}
