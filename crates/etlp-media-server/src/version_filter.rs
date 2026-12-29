//! Multi-version playlist filtering helpers.
//!
//! When several files back the same episode (e.g. `S01E01.mkv` and
//! `S01E01 - VCB.mkv`), the playlist must collapse them to one entry per
//! episode. This module ports the two *pure* building blocks used by the larger
//! `version_filter` heuristic:
//!
//! * [`shortest_episode`] — `multi_ver_find_sortest_ep`: among files for one
//!   episode, the one with the shortest basename, plus whether every sibling
//!   name starts with that file's stem (i.e. they are real derivations of it);
//! * [`filter_by_raw_name`] — `version_filter_by_raw_name`: keep one file per
//!   episode by that rule, stopping at the first episode that is not a clean
//!   derivation.
//!
//! The full `version_filter` orchestration (official-rule / clean-path /
//! filter-regex passes) is ported separately.

use regex::RegexBuilder;
use tracing::debug;

use crate::dto::Item;
use crate::prefer::version_prefer_for_playlist;
use crate::version::pick_by_prefer_rules;

/// The playlist key `"{ParentIndexNumber}-{IndexNumber}"`, or `None` when either
/// index is missing (the Python `ep_to_key` would `KeyError`).
#[must_use]
pub fn episode_key(item: &Item) -> Option<String> {
    let parent = item.parent_index_number?;
    let index = item.index_number?;
    Some(format!("{parent}-{index}"))
}

/// The basename (final path component) of a path, splitting on both separators.
fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// The stem (basename without its final extension) of a path.
pub(crate) fn stem(path: &str) -> &str {
    let name = basename(path);
    match name.rsplit_once('.') {
        // A leading dot (dotfile) is part of the name, not an extension.
        Some((head, _)) if !head.is_empty() => head,
        _ => name,
    }
}

/// Among files for one episode, find the one with the shortest basename and
/// report whether every file's name starts with that file's stem.
///
/// Returns `None` only for an empty slice. Mirrors `multi_ver_find_sortest_ep`.
#[must_use]
pub fn shortest_episode(same_episode: &[Item]) -> Option<(&Item, bool)> {
    let shortest = same_episode.iter().min_by_key(|item| {
        basename(item.path.as_deref().unwrap_or("")).chars().count()
    })?;
    let shortest_stem = stem(shortest.path.as_deref().unwrap_or(""));
    let is_real_raw = same_episode.iter().all(|item| {
        basename(item.path.as_deref().unwrap_or("")).starts_with(shortest_stem)
    });
    Some((shortest, is_real_raw))
}

/// Keep one file per episode by the shortest-stem rule, stopping at the first
/// episode whose files are not all derivations of the shortest one.
///
/// Episodes are grouped by [`episode_key`] in first-seen order. Mirrors
/// `version_filter_by_raw_name`; an episode whose key cannot be built is
/// treated as its own singleton group (kept as-is).
#[must_use]
pub fn filter_by_raw_name(episodes: &[Item]) -> Vec<Item> {
    let mut groups: Vec<(Option<String>, Vec<&Item>)> = Vec::new();
    for ep in episodes {
        let key = episode_key(ep);
        match groups.iter_mut().find(|(k, _)| *k == key && key.is_some()) {
            Some((_, items)) => items.push(ep),
            None => groups.push((key, vec![ep])),
        }
    }

    let mut success = Vec::new();
    for (_, eps) in groups {
        if eps.len() == 1 {
            if let Some(first) = eps.first() {
                success.push((*first).clone());
            }
            continue;
        }
        let owned: Vec<Item> = eps.iter().map(|e| (*e).clone()).collect();
        match shortest_episode(&owned) {
            Some((ep, true)) => success.push(ep.clone()),
            _ => break,
        }
    }
    success
}

/// Inputs for [`version_filter`], gathered from config and the played item.
#[derive(Debug, Clone)]
pub struct VersionFilterInput<'a> {
    /// The played file's path (`data['file_path']`).
    pub file_path: &'a str,
    /// Whether this is a shuffle playlist (`playlist_info`); skips filtering.
    pub playlist: bool,
    /// The `[playlist] version_filter` regex (already read from config).
    pub version_filter_re: &'a str,
    /// The played item's media source id (fallback to locate the current ep).
    pub media_source_id: &'a str,
    /// `dev.version_prefer` regex rules (keywords match as substrings).
    pub version_prefer: &'a [String],
    /// Whether `dev.version_prefer_for_playlist` is enabled.
    pub version_prefer_enabled: bool,
    /// Starting version hand-picked: later episodes follow
    /// it; otherwise each re-applies `version_prefer`.
    pub version_hand_picked: bool,
}

/// Whether an item's path contains `rule`.
fn path_contains(item: &Item, rule: &str) -> bool {
    item.path.as_deref().is_some_and(|p| p.contains(rule))
}

/// Path comparison tolerant of platform separator differences.
///
/// Emby on Windows may use backslashes while the userscript sends the same
/// path with forward slashes. Normalising before comparing avoids a silent
/// miss that would cause `version_filter` to return all episodes unfiltered.
pub fn paths_equal(a: &str, b: &str) -> bool {
    a == b || a.replace('\\', "/") == b.replace('\\', "/")
}

/// Locate the currently playing episode by file path, falling back to the
/// media source id (mirrors the two lookups in `version_filter`).
fn find_current<'a>(
    episodes: &'a [Item],
    file_path: &str,
    media_source_id: &str,
) -> Option<&'a Item> {
    // Empty identity never matches: a null Path/Id normalised to "" on
    // both sides would otherwise locate the first path-less episode (or
    // the first source with an empty id) as the current one.
    let by_path = if file_path.is_empty() {
        None
    } else {
        episodes.iter().find(|ep| {
            ep.path
                .as_deref()
                .is_some_and(|p| paths_equal(p, file_path))
                || ep
                    .media_sources
                    .first()
                    .is_some_and(|s| paths_equal(&s.path, file_path))
        })
    };
    if let Some(found) = by_path {
        debug!(
            "find_current: matched by path id={:?} path={:?}",
            found.id,
            found.path.as_deref().unwrap_or("<none>")
        );
        return Some(found);
    }
    let by_id = if media_source_id.is_empty() {
        None
    } else {
        episodes.iter().find(|ep| {
            ep.media_sources
                .first()
                .is_some_and(|s| s.id == media_source_id)
        })
    };
    match &by_id {
        Some(found) => debug!(
            "find_current: matched by media_source_id={:?} id={:?}",
            media_source_id, found.id
        ),
        None => {
            let sample: Vec<&str> = episodes
                .iter()
                .take(6)
                .map(|e| e.path.as_deref().unwrap_or("<none>"))
                .collect();
            debug!(
                "find_current: no match file_path={:?} \
                 media_source_id={:?} ep_count={} \
                 first_paths={:?}",
                file_path,
                media_source_id,
                episodes.len(),
                sample
            );
        }
    }
    by_id
}

/// The episodes from `ep_current` onward whose keys stay in lock-step with
/// `cut_keys` — the Python `check_ep_cur_is_sequence`.
fn sequence_from_current(
    ep_data: &[Item],
    ep_current: &Item,
    cut_keys: &[String],
) -> Vec<Item> {
    if cut_keys.len() == 1 {
        return vec![ep_current.clone()];
    }
    let Some(start) = ep_data.iter().position(|e| e == ep_current) else {
        debug!(
            "sequence_from_current: ep_current id={:?} not found \
             in ep_data ({} items) — returning empty",
            ep_current.id,
            ep_data.len()
        );
        return Vec::new();
    };
    let tail = ep_data.get(start..).unwrap_or(&[]);
    tail.iter()
        .zip(cut_keys.iter())
        .filter(|(ep, key)| episode_key(ep).as_deref() == Some(key.as_str()))
        .map(|(ep, _)| ep.clone())
        .collect()
}

/// The `official_rule` (text after the last `" - "`) and `clean_path` (text
/// after the first `E\d\d?`, dropped when too short) used by the builtin pass.
fn name_rules(file_path: &str) -> (Option<&str>, Option<String>) {
    let official = file_path.rsplit_once(" - ").map(|(_, tail)| tail);
    let clean = RegexBuilder::new(r"E\d\d?")
        .case_insensitive(true)
        .build()
        .ok()
        .and_then(|re| {
            let rest = re.splitn(file_path, 2).last().unwrap_or("").trim();
            if rest.chars().count() <= 5 {
                None
            } else {
                Some(rest.to_owned())
            }
        });
    (official, clean)
}

/// Construct a regex pattern from `cur_name` (typically a file stem or release label)
/// where season and episode markers are parameterized.
pub(crate) fn build_episode_template_regex(
    cur_name: &str,
    _parent_index: Option<i64>,
    index: Option<i64>,
) -> Option<String> {
    let mut s = cur_name.to_owned();

    // Placeholders that cannot appear in normal filenames:
    const SEASON_EP_PH: &str = "\x01SEASON_EP\x01";
    const EP_PH: &str = "\x01EP\x01";

    // 1. S02E06 / S2E6 style patterns:
    if let Ok(re_se) = RegexBuilder::new(r"s\d+[-_ ]*e\d+")
        .case_insensitive(true)
        .build()
    {
        s = re_se.replace_all(&s, SEASON_EP_PH).into_owned();
    }

    // 2. E06 / EP06 style patterns:
    if let Ok(re_e) =
        RegexBuilder::new(r"ep?\d+").case_insensitive(true).build()
    {
        s = re_e.replace_all(&s, EP_PH).into_owned();
    }

    // 3. Chinese episode notations like 第06话 / 第6集:
    if let Ok(re_zh) = RegexBuilder::new(r"第?\s*\d+\s*[话話集期]").build()
    {
        s = re_zh.replace_all(&s, EP_PH).into_owned();
    }

    // 4. Standalone episode number surrounded by delimiters (e.g. " - 06 " or "[06]"):
    // Rust regex crate does not support lookaround, so we use capture groups $1 and $2.
    if let Some(idx) = index {
        let num_pat = format!(r"([\s\-_.\[(]|^)0*{idx}([\s\-_.\])]|$)");
        if let Ok(re_num) =
            RegexBuilder::new(&num_pat).case_insensitive(true).build()
        {
            let repl = format!("${{1}}{EP_PH}${{2}}");
            s = re_num.replace_all(&s, repl.as_str()).into_owned();
        }
    }

    // If no placeholders were inserted, we cannot generalize a template.
    if !s.contains(SEASON_EP_PH) && !s.contains(EP_PH) {
        return None;
    }

    // Escape regex special chars in the template skeleton:
    let escaped = regex::escape(&s);

    // Substitute the placeholders with regex patterns:
    let escaped_se_ph = regex::escape(SEASON_EP_PH);
    let escaped_ep_ph = regex::escape(EP_PH);

    let pattern = escaped
        .replace(&escaped_se_ph, r"[sS]\d+[-_ ]*[eE]\d+")
        .replace(
            &escaped_ep_ph,
            r"(?:\d{1,4}|[eE][pP]?\d+|第?\s*\d+\s*[话話集期]?)",
        );

    Some(format!("^{pattern}$"))
}

/// Outcome of [`template_match`].
enum TemplateMatch {
    /// Every unique episode key in the season matched exactly one candidate.
    Full(Vec<Item>),
    /// A proper subset of episode keys (at least 2, including the current
    /// episode) matched uniquely.
    Partial(Vec<Item>),
}

/// Try to match the playlist using a template derived from the current episode's file stem.
///
/// Abstract the season and episode number into a regex pattern (ignoring file
/// extensions so `.mkv` / `.mp4` differences do not break matching) and collect
/// every episode in `seq_keys` that has exactly one candidate matching the
/// template. Returns [`TemplateMatch::Full`] when every key matches, or
/// [`TemplateMatch::Partial`] when at least two keys (including the current
/// episode) match uniquely.
fn template_match(
    episodes: &[Item],
    ep_current: &Item,
    seq_keys: &[String],
    file_path: &str,
) -> Option<TemplateMatch> {
    let cur_stem = stem(file_path);
    if cur_stem.is_empty() {
        return None;
    }

    let pattern = build_episode_template_regex(
        cur_stem,
        ep_current.parent_index_number,
        ep_current.index_number,
    )?;
    let re = RegexBuilder::new(&pattern)
        .case_insensitive(true)
        .build()
        .ok()?;

    // Sanity check: the current episode itself must match the generated regex.
    if !re.is_match(cur_stem) {
        debug!(cur_stem = ?cur_stem, "version_filter: template_match self match failed");
        return None;
    }

    // For every key in seq_keys, find candidates matching the template.
    let mut matched = Vec::with_capacity(seq_keys.len());
    for key in seq_keys {
        let candidates: Vec<&Item> = episodes
            .iter()
            .filter(|i| episode_key(i).as_deref() == Some(key.as_str()))
            .filter(|i| {
                let candidate_stem = i.path.as_deref().map(stem).unwrap_or("");
                re.is_match(candidate_stem)
            })
            .collect();

        // Only accept unambiguous single-candidate matches per episode key.
        if candidates.len() == 1
            && let Some(first) = candidates.first()
        {
            matched.push((*first).clone());
        }
    }

    // Sanity check: must contain the current episode or an item with equal path.
    if !matched.iter().any(|i| {
        paths_equal(i.path.as_deref().unwrap_or(""), file_path)
            || i == ep_current
    }) {
        return None;
    }

    if matched.len() == seq_keys.len() {
        Some(TemplateMatch::Full(matched))
    } else if matched.len() >= 2 {
        Some(TemplateMatch::Partial(matched))
    } else {
        None
    }
}

/// The builtin substring pass over `official_rule` / `clean_path`.
///
/// Returns `Ok(full_match)` when a rule selects exactly one file per key (the
/// Python early `return`), or `Err(seq_match)` carrying the best sequence
/// match found (possibly empty) for the caller to weigh against the filter pass.
fn builtin_pass(
    episodes: &[Item],
    eps_after: &[Item],
    ep_current: &Item,
    seq_keys: &[String],
    cut_keys: &[String],
    rules: (Option<&str>, Option<String>),
) -> Result<Vec<Item>, Vec<Item>> {
    let (official, clean) = rules;
    for (scope, data, keys) in
        [("full", episodes, seq_keys), ("tail", eps_after, cut_keys)]
    {
        for (rule_name, rule) in
            [("official", official), ("clean_path", clean.as_deref())]
                .into_iter()
                .filter_map(|(n, r)| r.map(|v| (n, v)))
        {
            let matched: Vec<Item> = data
                .iter()
                .filter(|i| path_contains(i, rule))
                .cloned()
                .collect();
            debug!(
                "builtin_pass: scope={} rule_name={} rule={:?} matched={}/{}",
                scope,
                rule_name,
                rule,
                matched.len(),
                keys.len()
            );
            if matched.len() == keys.len() && keys.len() > 1 {
                debug!(
                    "builtin_pass: exact full match via {} rule={:?} ({} episodes): {:?}",
                    rule_name,
                    rule,
                    matched.len(),
                    matched
                        .iter()
                        .map(|e| e.path.as_deref().unwrap_or("?"))
                        .collect::<Vec<_>>()
                );
                return Ok(matched);
            }
            let seq = sequence_from_current(&matched, ep_current, cut_keys);
            if seq.len() >= 2 {
                debug!(
                    "builtin_pass: partial sequence via {} rule={:?} ({} episodes from current)",
                    rule_name,
                    rule,
                    seq.len()
                );
                return Err(seq);
            }
        }
    }
    debug!("builtin_pass: no rule produced a usable match, returning empty");
    Err(Vec::new())
}

/// Extract deduplicated lowercased fingerprint tokens from `text` using the
/// configured `[playlist] version_filter` regex (stripping CR/LF).
pub(crate) fn extract_filter_tokens(
    version_filter_re: &str,
    text: &str,
) -> Option<Vec<String>> {
    let ver_re = version_filter_re.trim().trim_matches('|');
    if ver_re.is_empty() {
        return Some(Vec::new());
    }
    let single_line: String = ver_re.split(['\n', '\r']).collect();
    let outer = RegexBuilder::new(&single_line)
        .case_insensitive(true)
        .build()
        .ok()?;
    if text.is_empty() {
        return Some(Vec::new());
    }
    let tokens = outer
        .find_iter(text)
        .map(|m| m.as_str().to_lowercase())
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    Some(tokens)
}

/// Per-key follow-current selections from every legacy heuristic:
/// episode template, `version_filter` fingerprint tokens (unique
/// per key, plus the in-sequence run), the builtin official/clean
/// pass, and raw-name derivation. This is the `ep_success_map`
/// `version_prefer` falls back to for episodes no prefer rule
/// matches, so a prefer-first playlist keeps following the current
/// version wherever any heuristic can identify it instead of
/// degrading to the first version. Earlier heuristics win per key.
/// Recorded/accepted: this priority (template first, token
/// unique-only) and running builtin/raw-name on the no-regex path
/// differ from the old per-path maps; treated as an improvement,
/// historical version_filter tests cover the merge paths.
fn follow_current_success_map(
    input: &VersionFilterInput,
    episodes: &[Item],
    ep_current: &Item,
    seq_keys: &[String],
    cut_keys: &[String],
    eps_after: &[Item],
) -> Vec<(String, Item)> {
    let mut success_map: Vec<(String, Item)> = Vec::new();
    let mut add = |items: Vec<Item>| {
        for item in items {
            if let Some(k) = episode_key(&item)
                && !success_map.iter().any(|(e, _)| e == &k)
            {
                success_map.push((k, item));
            }
        }
    };
    if let Some(matched) =
        template_match(episodes, ep_current, seq_keys, input.file_path)
    {
        add(match matched {
            TemplateMatch::Full(items) | TemplateMatch::Partial(items) => items,
        });
    }
    let ver_re = input.version_filter_re.trim().trim_matches('|');
    if !ver_re.is_empty()
        && let Some(tokens) = extract_filter_tokens(ver_re, input.file_path)
        && !tokens.is_empty()
    {
        let ep_data: Vec<Item> = episodes
            .iter()
            .filter(|ep| {
                let path = ep.path.as_deref().unwrap_or("").to_lowercase();
                tokens.iter().all(|t| path.contains(t.as_str()))
            })
            .cloned()
            .collect();
        // Unique token match per key first, then the contiguous
        // sequence from the current episode.
        let mut unique: Vec<Item> = Vec::new();
        for key in seq_keys {
            let mut matched = ep_data
                .iter()
                .filter(|ep| episode_key(ep).as_deref() == Some(key.as_str()));
            if let Some(first) = matched.next()
                && matched.next().is_none()
            {
                unique.push(first.clone());
            }
        }
        add(unique);
        add(sequence_from_current(&ep_data, ep_current, cut_keys));
    }
    let rules = name_rules(input.file_path);
    match builtin_pass(
        episodes,
        eps_after,
        ep_current,
        seq_keys,
        cut_keys,
        (rules.0, rules.1),
    ) {
        Ok(full) => add(full),
        Err(seq) => add(seq),
    }
    add(filter_by_raw_name(episodes));
    success_map
}

/// Filter a season's episodes down to one file per episode for the playlist.
///
/// Ports `data_parser.version_filter`. Every branch degrades safely: when the
/// heuristics cannot confidently build a sequence it returns just the current
/// episode (disabling the forward playlist) or the unfiltered list, never
/// panicking. Returns the chosen episode list.
#[must_use]
pub fn version_filter(
    input: &VersionFilterInput,
    episodes: &[Item],
) -> Vec<Item> {
    if input.playlist {
        debug!(
            "version_filter: playlist mode, passing all {} episodes through",
            episodes.len()
        );
        return episodes.to_vec();
    }

    let ver_re = input.version_filter_re.trim().trim_matches('|');

    // Build per-episode keys early so multi-version detection works even when
    // ver_re is empty (needed to apply version_prefer without a regex).
    let Some(keys): Option<Vec<String>> =
        episodes.iter().map(episode_key).collect()
    else {
        debug!(
            "version_filter: some episodes have missing indices, \
             returning all {} episodes unchanged",
            episodes.len()
        );
        return episodes.to_vec();
    };
    let seq_keys = dedup_keys(&keys);
    let ep_num = seq_keys.len();

    if ep_num == episodes.len() {
        // No multi-version episodes — nothing to filter.
        debug!(
            "version_filter: {} episodes, no multi-version detected, \
             returning all unchanged",
            episodes.len()
        );
        return episodes.to_vec();
    }

    debug!(
        "version_filter: {} raw episodes / {} unique episode keys \
         (multi-version present); file_path={:?}",
        episodes.len(),
        ep_num,
        input.file_path
    );

    let Some(ep_current) =
        find_current(episodes, input.file_path, input.media_source_id)
    else {
        debug!(
            "version_filter: cannot locate current episode \
             (file_path={:?} media_source_id={:?}) \
             in multi-version path — returning all {} unchanged",
            input.file_path,
            input.media_source_id,
            episodes.len()
        );
        return episodes.to_vec();
    };
    let Some(current_key) = episode_key(ep_current) else {
        return episodes.to_vec();
    };
    let curr_count = keys.iter().filter(|k| **k == current_key).count();
    let curr_raw_index =
        keys.iter().position(|k| *k == current_key).unwrap_or(0);

    debug!(
        "version_filter: current_key={:?}, curr_count={}, curr_raw_index={}",
        current_key, curr_count, curr_raw_index
    );

    // Only the current episode is multi-version: collapse and we are done.
    if curr_count > 1 {
        let mut trimmed = Vec::with_capacity(episodes.len());
        for (i, ep) in episodes.iter().enumerate() {
            if i > curr_raw_index && i < curr_raw_index + curr_count {
                continue;
            }
            if i == curr_raw_index {
                trimmed.push(ep_current.clone());
            } else {
                trimmed.push(ep.clone());
            }
        }
        if ep_num == trimmed.len() {
            debug!(
                "version_filter: single multi-version episode collapsed, \
                 returning {} episodes",
                trimmed.len()
            );
            return trimmed;
        }
    }

    let cut_start =
        seq_keys.iter().position(|k| *k == current_key).unwrap_or(0);
    let cut_keys: Vec<String> =
        seq_keys.get(cut_start..).unwrap_or(&[]).to_vec();
    let eps_after: Vec<Item> = episodes
        .iter()
        .filter(|i| episode_key(i).is_some_and(|k| cut_keys.contains(&k)))
        .cloned()
        .collect();

    // version_prefer first: when enabled, the start was not
    // hand-picked, and a rule matches some non-current episode
    // (shared per-basename regex semantics, so this gate and the
    // actual pick can never disagree), every non-current episode
    // follows version_prefer rather than the version the playlist
    // started on (episode 1 only had B, episode 2 has preferred
    // A -> play A). A hand-picked start skips this branch
    // entirely, so the legacy heuristics below follow the hand
    // pick. Episodes no rule matches fall back to following the
    // current version via every legacy heuristic
    // (`follow_current_success_map`). When no rule matches
    // anywhere, the legacy heuristics below run unchanged.
    if input.version_prefer_enabled
        && !input.version_hand_picked
        && !input.version_prefer.is_empty()
    {
        let any_rule_match = seq_keys
            .iter()
            .filter(|key| key.as_str() != current_key)
            .any(|key| {
                let candidates: Vec<Vec<String>> = episodes
                    .iter()
                    .filter(|ep| {
                        episode_key(ep).as_deref() == Some(key.as_str())
                    })
                    .map(|ep| {
                        vec![
                            basename(ep.path.as_deref().unwrap_or(""))
                                .to_lowercase(),
                        ]
                    })
                    .collect();
                pick_by_prefer_rules(&candidates, input.version_prefer)
                    .is_some()
            });
        if any_rule_match {
            let success_map = follow_current_success_map(
                input, episodes, ep_current, &seq_keys, &cut_keys, &eps_after,
            );
            if let Some(selected) = version_prefer_for_playlist(
                &keys,
                episodes,
                &success_map,
                &current_key,
                input.file_path,
                input.version_prefer,
                input.version_prefer_enabled,
                input.version_hand_picked,
            ) && !selected.is_empty()
            {
                debug!(
                    "version_filter: [DECISION] version_prefer-first selected {} episodes: {}",
                    selected.len(),
                    summarize_paths(&selected)
                );
                return selected;
            }
        }
    }

    // Files derived from a raw original (S01E01.mkv -> S01E01 - ver.mkv).
    if curr_count > 1 {
        let group = episodes.get(curr_raw_index..curr_raw_index + curr_count);
        if let Some((shortest, true)) = group.and_then(shortest_episode)
            && shortest.path.as_deref() == Some(input.file_path)
        {
            let raw = filter_by_raw_name(episodes);
            if let Some(idx) = raw.iter().position(|e| e == ep_current)
                && raw.get(idx + 1..).is_some_and(|r| !r.is_empty())
            {
                debug!(
                    "version_filter: raw-name derivation rule selected {} episodes",
                    raw.len()
                );
                return raw;
            }
        }
    }

    // 0. Template matching pass: derive a season/episode-agnostic template from
    // the played file's stem. Runs even when `version_filter` regex is empty.
    let template_partial: Vec<Item> = match template_match(
        episodes,
        ep_current,
        &seq_keys,
        input.file_path,
    ) {
        Some(TemplateMatch::Full(matched)) => {
            debug!(
                "version_filter: [DECISION] template full match selected {} episodes",
                matched.len()
            );
            return matched;
        }
        Some(TemplateMatch::Partial(partial)) => {
            debug!(
                "version_filter: template partial match found {}/{} episodes",
                partial.len(),
                seq_keys.len()
            );
            partial
        }
        None => Vec::new(),
    };

    // When no regex is configured, applying the filter pass would produce garbage
    // (an empty pattern matches everywhere). Combine any partial template match
    // with `version_prefer`; if neither yields a selection, return all.
    if ver_re.is_empty() {
        debug!(
            "version_filter: no regex — trying version_prefer \
             (enabled={}, {} rules, current_key={:?}, template_partial={})",
            input.version_prefer_enabled,
            input.version_prefer.len(),
            current_key,
            template_partial.len()
        );
        let success_map = follow_current_success_map(
            input, episodes, ep_current, &seq_keys, &cut_keys, &eps_after,
        );
        let prefer = version_prefer_for_playlist(
            &keys,
            episodes,
            &success_map,
            &current_key,
            input.file_path,
            input.version_prefer,
            input.version_prefer_enabled,
            input.version_hand_picked,
        );
        return match prefer {
            Some(ref p) if !p.is_empty() => {
                let selected = if template_partial.is_empty() {
                    p.clone()
                } else {
                    merge_by_key(p, &template_partial, &seq_keys)
                };
                debug!(
                    "version_filter: version_prefer selected {} episodes: {}",
                    selected.len(),
                    summarize_paths(&selected)
                );
                selected
            }
            _ if !template_partial.is_empty() => {
                debug!(
                    "version_filter: [DECISION] no regex/prefer, keeping template partial ({} episodes)",
                    template_partial.len()
                );
                template_partial
            }
            _ => {
                debug!(
                    "version_filter: version_prefer disabled/no rules, \
                     returning all {} episodes",
                    episodes.len()
                );
                episodes.to_vec()
            }
        };
    }

    // ── regex-based path (ver_re is non-empty) ────────────────────────────────

    let rules = name_rules(input.file_path);
    let builtin_res = match builtin_pass(
        episodes,
        &eps_after,
        ep_current,
        &seq_keys,
        &cut_keys,
        (rules.0, rules.1.clone()),
    ) {
        Ok(full) => {
            debug!(
                "version_filter: builtin pass (full match) selected {} episodes",
                full.len()
            );
            return full;
        }
        Err(seq) => seq,
    };

    debug!(
        "version_filter: builtin partial sequence len={}, \
         proceeding to filter-regex pass",
        builtin_res.len()
    );

    // filter-regex pass: derive tokens from the played path, keep episodes whose
    // path yields the same number of token matches. Strip both CR and LF so a
    // multi-line config (especially Windows CRLF) does not leave a stray \r
    // glued onto an alternative, which would silently never match.
    let Some(filter_tokens) = extract_filter_tokens(ver_re, input.file_path)
    else {
        debug!(
            "version_filter: invalid filter regex {:?}, falling back",
            ver_re
        );
        return fallback(builtin_res, ep_current);
    };
    debug!(
        "version_filter: filter-regex extracted tokens {:?} from {:?}",
        filter_tokens, input.file_path
    );
    let ep_data: Vec<Item> = episodes
        .iter()
        .filter(|i| {
            let path = i.path.as_deref().unwrap_or("").to_lowercase();
            !filter_tokens.is_empty()
                && filter_tokens.iter().all(|t| path.contains(t))
        })
        .cloned()
        .collect();
    debug!(
        "version_filter: filter-regex result: {}/{} episodes matched tokens {:?} \
         (need {} unique for exact)",
        ep_data.len(),
        episodes.len(),
        filter_tokens,
        ep_num
    );
    if ep_data.len() == ep_num {
        debug!(
            "version_filter: [DECISION] filter-regex exact match, \
             locked {} episodes via tokens {:?}",
            ep_data.len(),
            filter_tokens
        );
        return ep_data;
    }

    let success_map = follow_current_success_map(
        input, episodes, ep_current, &seq_keys, &cut_keys, &eps_after,
    );
    let prefer = version_prefer_for_playlist(
        &keys,
        episodes,
        &success_map,
        &current_key,
        input.file_path,
        input.version_prefer,
        input.version_prefer_enabled,
        input.version_hand_picked,
    );
    let has_prefer = prefer.as_ref().is_some_and(|p| !p.is_empty());
    debug!(
        "version_filter: version_prefer has_prefer={}, ep_data={}, builtin_res={}, template_partial={}",
        has_prefer,
        ep_data.len(),
        builtin_res.len(),
        template_partial.len()
    );

    let mut seq_res: Vec<Item> = Vec::new();
    if ep_data.is_empty() {
        if !has_prefer {
            let best = if template_partial.len() > builtin_res.len() {
                template_partial
            } else {
                builtin_res
            };
            return fallback(best, ep_current);
        }
    } else {
        let seq = sequence_from_current(&ep_data, ep_current, &cut_keys);
        let success = seq.len() >= 2;
        if !has_prefer {
            let mut best = builtin_res;
            if template_partial.len() > best.len() {
                best = template_partial;
            }
            if success && seq.len() > best.len() {
                return seq;
            }
            return fallback(best, ep_current);
        }
        seq_res = seq;
    }

    let prefer = prefer.unwrap_or_default();
    if !template_partial.is_empty()
        && template_partial.len() >= seq_res.len()
        && template_partial.len() >= builtin_res.len()
    {
        let merged = merge_by_key(&prefer, &template_partial, &seq_keys);
        debug!(
            "version_filter: [DECISION] merged template_partial({} eps)+prefer -> {} episodes: {}",
            template_partial.len(),
            merged.len(),
            summarize_paths(&merged)
        );
        return merged;
    }
    let filter_res = if seq_res.len() > builtin_res.len() {
        seq_res
    } else {
        builtin_res
    };
    if filter_res.len() <= 1 {
        debug!(
            "version_filter: filter_res too small, returning version_prefer \
             result ({} episodes)",
            prefer.len()
        );
        return prefer;
    }
    let merged = merge_prefer(&prefer, &filter_res, &seq_keys);
    debug!(
        "version_filter: [DECISION] merged filter({} eps)+prefer -> {} episodes: {}",
        filter_res.len(),
        merged.len(),
        summarize_paths(&merged)
    );
    merged
}

/// Degrade safely: the best builtin sequence if any, else the current episode
/// alone (disabling the forward playlist).
fn fallback(builtin_res: Vec<Item>, ep_current: &Item) -> Vec<Item> {
    if builtin_res.is_empty() {
        debug!(
            "version_filter: [DECISION] fallback to current episode only: {:?}",
            ep_current.path.as_deref().unwrap_or("?")
        );
        vec![ep_current.clone()]
    } else {
        debug!(
            "version_filter: [DECISION] fallback to builtin sequence ({} episodes)",
            builtin_res.len()
        );
        builtin_res
    }
}

/// Render episode paths for a debug log, truncating once the rendered list
/// passes `MAX_CHARS` characters of content. Remaining entries collapse into a
/// trailing `... and N more`, so a large season logs a bounded line instead of
/// dumping every path.
fn summarize_paths(items: &[Item]) -> String {
    const MAX_CHARS: usize = 1200;
    let mut out = String::from("[");
    let mut used = 0usize;
    let mut shown = 0usize;
    for (i, item) in items.iter().enumerate() {
        let path = item.path.as_deref().unwrap_or("?");
        let piece = if i == 0 {
            format!("{path:?}")
        } else {
            format!(", {path:?}")
        };
        let piece_chars = piece.chars().count();
        // Always show the first entry; stop once the budget is exceeded.
        if i > 0 && used + piece_chars > MAX_CHARS {
            break;
        }
        out.push_str(&piece);
        used += piece_chars;
        shown += 1;
    }
    let remaining = items.len() - shown;
    if remaining > 0 {
        out.push_str(&format!(", ... and {remaining} more"));
    }
    out.push(']');
    out
}

/// Splice `filter_res` into `prefer` between the prefer entries before its
/// first key and after its last key (the Python tail combination).
fn merge_prefer(
    prefer: &[Item],
    filter_res: &[Item],
    seq_keys: &[String],
) -> Vec<Item> {
    let first_key = filter_res.first().and_then(episode_key);
    let last_key = filter_res.last().and_then(episode_key);
    let first_index = first_key
        .as_deref()
        .and_then(|k| seq_keys.iter().position(|s| s.as_str() == k))
        .unwrap_or(0);
    let last_index = last_key
        .as_deref()
        .and_then(|k| seq_keys.iter().position(|s| s.as_str() == k))
        .unwrap_or(0);
    debug!(
        "merge_prefer: prefer={} filter_res={} seq_keys={} \
         first_key={:?} last_key={:?} first_index={} last_index={}",
        prefer.len(),
        filter_res.len(),
        seq_keys.len(),
        first_key,
        last_key,
        first_index,
        last_index
    );
    let head = prefer.get(..first_index).unwrap_or(&[]);
    let tail = prefer.get(last_index + 1..).unwrap_or(&[]);
    let mut res = head.to_vec();
    res.extend(filter_res.iter().cloned());
    res.extend(tail.iter().cloned());
    res
}

/// Merge per-key matched items with `prefer`, preserving `seq_keys` order.
///
/// Unlike [`merge_prefer`] (which splices a single contiguous range), this
/// handles non-contiguous partial matches without dropping intermediate keys.
fn merge_by_key(
    prefer: &[Item],
    matched: &[Item],
    seq_keys: &[String],
) -> Vec<Item> {
    let mut res = Vec::with_capacity(seq_keys.len());
    for key in seq_keys {
        if let Some(item) = matched
            .iter()
            .find(|i| episode_key(i).as_deref() == Some(key.as_str()))
        {
            res.push(item.clone());
        } else if let Some(item) = prefer
            .iter()
            .find(|i| episode_key(i).as_deref() == Some(key.as_str()))
        {
            res.push(item.clone());
        }
    }
    res
}

/// Deduplicate keys preserving first-seen order (Python `dict.fromkeys`).
fn dedup_keys(keys: &[String]) -> Vec<String> {
    let mut seen = Vec::new();
    for key in keys {
        if !seen.contains(key) {
            seen.push(key.clone());
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(id: &str, parent: i64, index: i64, path: &str) -> Item {
        Item {
            id: id.to_owned(),
            path: Some(path.to_owned()),
            parent_index_number: Some(parent),
            index_number: Some(index),
            ..Item::default()
        }
    }

    #[test]
    fn find_current_empty_identity_never_matches() {
        // Null Path/Id normalised to "" on both sides must not locate
        // the first path-less episode as the current one.
        let mut pathless = ep("a", 1, 1, "");
        pathless.media_sources = vec![crate::dto::MediaSource {
            id: String::new(),
            path: String::new(),
            ..crate::dto::MediaSource::default()
        }];
        let real = ep("b", 1, 2, "/m/s01e02.mkv");
        let eps = vec![pathless, real];
        assert!(find_current(&eps, "", "").is_none());
        // Real identity still matches, by path and by source id.
        assert_eq!(
            find_current(&eps, "/m/s01e02.mkv", "").map(|e| e.id.as_str()),
            Some("b")
        );
        let mut with_source = ep("c", 1, 3, "/m/s01e03.mkv");
        with_source.media_sources = vec![crate::dto::MediaSource {
            id: "src-c".to_owned(),
            path: "/m/s01e03.mkv".to_owned(),
            ..crate::dto::MediaSource::default()
        }];
        let eps = vec![with_source];
        assert_eq!(
            find_current(&eps, "", "src-c").map(|e| e.id.as_str()),
            Some("c")
        );
    }

    #[test]
    fn summarize_paths_truncates_when_over_budget() {
        let items: Vec<Item> = (0..300)
            .map(|i| {
                ep(
                    &i.to_string(),
                    5,
                    i,
                    &format!("/mnt/media/season5/episode_number_{i:04}.mkv"),
                )
            })
            .collect();
        let s = summarize_paths(&items);
        // Tail collapses into a single "... and N more" marker.
        assert!(s.contains("... and"));
        assert!(s.contains("more"));
        // Far smaller than dumping all 300 paths, with a small overhead margin.
        assert!(s.chars().count() < 1400, "len was {}", s.chars().count());
    }

    #[test]
    fn summarize_paths_shows_short_lists_in_full() {
        let items = vec![ep("1", 5, 1, "/m/a.mkv"), ep("2", 5, 2, "/m/b.mkv")];
        let s = summarize_paths(&items);
        assert!(!s.contains("... and"));
        assert!(s.contains("/m/a.mkv"));
        assert!(s.contains("/m/b.mkv"));
    }

    #[test]
    fn episode_key_requires_both_indices() {
        assert_eq!(
            episode_key(&ep("1", 1, 2, "/m/x.mkv")).as_deref(),
            Some("1-2")
        );
        let mut missing = ep("1", 1, 2, "/m/x.mkv");
        missing.index_number = None;
        assert!(episode_key(&missing).is_none());
    }

    #[test]
    fn shortest_episode_detects_real_derivations() {
        // "S01E01.mkv" is the raw; "S01E01 - VCB.mkv" derives from its stem.
        let eps = vec![
            ep("a", 1, 1, "/m/S01E01 - VCB.mkv"),
            ep("b", 1, 1, "/m/S01E01.mkv"),
        ];
        let (chosen, is_real_raw) = shortest_episode(&eps).expect("non-empty");
        assert_eq!(chosen.id, "b");
        assert!(is_real_raw);
    }

    #[test]
    fn shortest_episode_flags_unrelated_names() {
        let eps = vec![
            ep("a", 1, 1, "/m/Apple.mkv"),
            ep("b", 1, 1, "/m/Banana.mkv"),
        ];
        let (chosen, is_real_raw) = shortest_episode(&eps).expect("non-empty");
        assert_eq!(chosen.id, "a"); // shorter basename
        assert!(!is_real_raw);
    }

    #[test]
    fn filter_by_raw_name_keeps_one_per_episode() {
        let eps = vec![
            ep("a1", 1, 1, "/m/S01E01.mkv"),
            ep("a2", 1, 1, "/m/S01E01 - VCB.mkv"),
            ep("b1", 1, 2, "/m/S01E02.mkv"),
        ];
        let res = filter_by_raw_name(&eps);
        let ids: Vec<&str> = res.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["a1", "b1"]);
    }

    #[test]
    fn filter_by_raw_name_stops_at_unrelated_episode() {
        let eps = vec![
            ep("a1", 1, 1, "/m/S01E01.mkv"),
            ep("a2", 1, 1, "/m/S01E01 - VCB.mkv"),
            ep("b1", 1, 2, "/m/Apple.mkv"),
            ep("b2", 1, 2, "/m/Banana.mkv"),
        ];
        let res = filter_by_raw_name(&eps);
        // Episode 1 collapses; episode 2 is not a clean derivation -> stop.
        let ids: Vec<&str> = res.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["a1"]);
    }

    fn input<'a>(
        file_path: &'a str,
        ver_re: &'a str,
    ) -> VersionFilterInput<'a> {
        VersionFilterInput {
            file_path,
            playlist: false,
            version_filter_re: ver_re,
            media_source_id: "",
            version_prefer: &[],
            version_prefer_enabled: false,
            version_hand_picked: false,
        }
    }

    #[test]
    fn no_multi_version_passes_through() {
        let eps = vec![
            ep("a", 1, 1, "/m/S01E01.mkv"),
            ep("b", 1, 2, "/m/S01E02.mkv"),
        ];
        let res = version_filter(&input("/m/S01E01.mkv", "1080p|720p"), &eps);
        assert_eq!(res.len(), 2);
    }

    #[test]
    fn official_rule_selects_one_per_episode() {
        let eps = vec![
            ep("a1", 1, 1, "/m/Show S01E01 - 1080p.mkv"),
            ep("a2", 1, 1, "/m/Show S01E01 - 720p.mkv"),
            ep("b1", 1, 2, "/m/Show S01E02 - 1080p.mkv"),
            ep("b2", 1, 2, "/m/Show S01E02 - 720p.mkv"),
        ];
        let res = version_filter(
            &input("/m/Show S01E01 - 1080p.mkv", "1080p|720p"),
            &eps,
        );
        let ids: Vec<&str> = res.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["a1", "b1"]);
    }

    #[test]
    fn unmatched_disables_playlist_to_current_only() {
        let eps = vec![
            ep("a1", 1, 1, "/m/x1.mkv"),
            ep("b1", 1, 2, "/m/y1.mkv"),
            ep("b2", 1, 2, "/m/y2.mkv"),
        ];
        let res = version_filter(&input("/m/x1.mkv", "1080p"), &eps);
        let ids: Vec<&str> = res.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["a1"]);
    }

    #[test]
    fn crlf_in_filter_regex_matches_like_single_line() {
        // A Windows CRLF (or any multi-line) filter must behave exactly like
        // the same pattern written on one line: the alternative after the line
        // break must not carry a stray \r that would never match a file path.
        let eps = vec![
            ep("a1", 1, 1, "/m/Show S01E01 - 1080p.mkv"),
            ep("a2", 1, 1, "/m/Show S01E01 - 720p.mkv"),
            ep("b1", 1, 2, "/m/Show S01E02 - 1080p.mkv"),
            ep("b2", 1, 2, "/m/Show S01E02 - 720p.mkv"),
        ];
        let ids = |res: Vec<Item>| -> Vec<String> {
            res.iter().map(|e| e.id.clone()).collect()
        };
        let crlf_ids = ids(version_filter(
            &input("/m/Show S01E01 - 720p.mkv", "1080p|\r\n720p"),
            &eps,
        ));
        let single_ids = ids(version_filter(
            &input("/m/Show S01E01 - 720p.mkv", "1080p|720p"),
            &eps,
        ));
        assert_eq!(crlf_ids, single_ids);
        assert_eq!(single_ids, vec!["a2".to_owned(), "b2".to_owned()]);
    }

    #[test]
    fn empty_filter_or_playlist_passes_through() {
        let eps = vec![ep("a", 1, 1, "/m/a.mkv")];
        assert_eq!(version_filter(&input("/m/a.mkv", ""), &eps).len(), 1);
        let mut pl = input("/m/a.mkv", "1080p");
        pl.playlist = true;
        assert_eq!(version_filter(&pl, &eps).len(), 1);
    }

    #[test]
    fn template_match_sword_isekai_double_dash_with_tg_and_open() {
        // Reproduces the exact user issue from "转生成为魔剑 (2022)":
        // Filenames contain double dashes and Chinese characters, with both Open and TG versions.
        let mut eps = Vec::new();
        for i in 1..=6 {
            let open_id = format!("open_{i}");
            let open_path = format!(
                "/root/media/emby/ANiStrmEm/Season 2/S02E0{i} - [ANi] 轉生就是劍 第二季 - 0{i} [1080P][Baha][WEB-DL][AAC AVC][CHT].mp4.strm"
            );
            eps.push(ep(&open_id, 2, i, &open_path));

            let tg_id = format!("tg_{i}");
            let tg_path = format!(
                "/root/media/emby/ANiStrmEm/Season 2/S02E0{i} - [ANi] 轉生就是劍 第二季 - 0{i} [1080P][Baha][WEB-DL][AAC AVC][CHT].mp4_TG.strm"
            );
            eps.push(ep(&tg_id, 2, i, &tg_path));
        }

        let played_tg_ep6 = "/root/media/emby/ANiStrmEm/Season 2/S02E06 - [ANi] 轉生就是劍 第二季 - 06 [1080P][Baha][WEB-DL][AAC AVC][CHT].mp4_TG.strm";

        // Even with a default filter regex that has no TG/Open keywords:
        let res = version_filter(
            &input(played_tg_ep6, "喵萌奶茶屋|爱恋字幕社|1080p"),
            &eps,
        );

        assert_eq!(res.len(), 6, "Must select all 6 episodes");
        let matched_ids: Vec<&str> =
            res.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            matched_ids,
            vec!["tg_1", "tg_2", "tg_3", "tg_4", "tg_5", "tg_6"],
            "All selected episodes must be TG version, exactly matching played episode 6"
        );
    }

    #[test]
    fn template_match_cross_season_continuous_playlist() {
        let eps = vec![
            ep("s1_e1", 1, 1, "/media/Show S01E01 [1080p][TG].mkv"),
            ep("s1_e1_alt", 1, 1, "/media/Show S01E01 [720p].mkv"),
            ep("s2_e1", 2, 1, "/media/Show S02E01 [1080p][TG].mkv"),
            ep("s2_e1_alt", 2, 1, "/media/Show S02E01 [720p].mkv"),
        ];

        let played = "/media/Show S02E01 [1080p][TG].mkv";
        let res = version_filter(&input(played, "1080p"), &eps);
        assert_eq!(res.len(), 2);
        let ids: Vec<&str> = res.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["s1_e1", "s2_e1"]);
    }

    #[test]
    fn filter_regex_all_tokens_subset_match() {
        // When played file matches two tokens (Baha and WEB-DL),
        // another episode having ONLY Baha must NOT be matched.
        let eps = vec![
            ep("ep1_both", 1, 1, "/media/Show S01E01 [Baha][WEB-DL].mkv"),
            ep("ep1_baha_only", 1, 1, "/media/Show S01E01 [Baha].mkv"),
            ep("ep2_both", 1, 2, "/media/Show S01E02 [Baha][WEB-DL].mkv"),
            ep("ep2_baha_only", 1, 2, "/media/Show S01E02 [Baha].mkv"),
        ];

        let played = "/media/Show S01E01 [Baha][WEB-DL].mkv";
        let res = version_filter(&input(played, "Baha|WEB-DL"), &eps);
        let ids: Vec<&str> = res.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["ep1_both", "ep2_both"]);
    }

    #[test]
    fn template_match_runs_with_empty_filter_and_ignores_extension() {
        let eps = vec![
            ep(
                "e1_plain",
                3,
                1,
                "/m/Show - S03E01 - 1080p - WEB - x264.mp4",
            ),
            ep(
                "e1_chd",
                3,
                1,
                "/m/Show - S03E01 - 1080p - WEB-DL - x264 - CHDWEB.mkv",
            ),
            ep(
                "e2_plain",
                3,
                2,
                "/m/Show - S03E02 - 1080p - WEB - x264.mkv",
            ),
            ep(
                "e2_chd",
                3,
                2,
                "/m/Show - S03E02 - 1080p - WEB-DL - x264 - CHDWEB.mkv",
            ),
        ];
        let prefer = vec!["CHDWEB".to_owned()];
        let vf_in = VersionFilterInput {
            file_path: "/m/Show - S03E02 - 1080p - WEB - x264.mkv",
            playlist: false,
            version_filter_re: "",
            media_source_id: "",
            version_prefer: &prefer,
            version_prefer_enabled: true,
            version_hand_picked: false,
        };
        let res = version_filter(&vf_in, &eps);
        let ids: Vec<&str> = res.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["e1_chd", "e2_plain"]);
    }

    #[test]
    fn template_partial_match_merges_missing_episode_from_prefer() {
        let eps = vec![
            ep(
                "e1_plain",
                3,
                1,
                "/m/Show - S03E01 - 1080p - WEB - x264.mkv",
            ),
            ep(
                "e1_chd",
                3,
                1,
                "/m/Show - S03E01 - 1080p - WEB-DL - x264 - CHDWEB.mkv",
            ),
            // Episode 2 has no plain x264 version -> filled by prefer (CHDWEB).
            ep("e2_hevc", 3, 2, "/m/Show - S03E02 - 720p - WEB - HEVC.mkv"),
            ep(
                "e2_chd",
                3,
                2,
                "/m/Show - S03E02 - 1080p - WEB-DL - x264 - CHDWEB.mkv",
            ),
            ep(
                "e3_plain",
                3,
                3,
                "/m/Show - S03E03 - 1080p - WEB - x264.mkv",
            ),
            ep(
                "e3_chd",
                3,
                3,
                "/m/Show - S03E03 - 1080p - WEB-DL - x264 - CHDWEB.mkv",
            ),
        ];
        let prefer = vec!["CHDWEB".to_owned()];
        let vf_in = VersionFilterInput {
            file_path: "/m/Show - S03E03 - 1080p - WEB - x264.mkv",
            playlist: false,
            version_filter_re: "1080p|WEB|x264",
            media_source_id: "",
            version_prefer: &prefer,
            version_prefer_enabled: true,
            version_hand_picked: false,
        };
        let res = version_filter(&vf_in, &eps);
        let ids: Vec<&str> = res.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["e1_chd", "e2_chd", "e3_plain"]);
    }
    #[test]
    fn prefer_first_next_episode_upgrades_from_only_available_version() {
        // User scenario, legacy one-item-per-version shape: prefer
        // VersionA then VersionB; episode 1 only has B, episode 2 has
        // both. Episode 2 must play A, not follow B via template match.
        let eps = vec![
            ep("e1_b", 1, 1, "/m/Show - S01E01 - VersionB.mkv"),
            ep("e2_b", 1, 2, "/m/Show - S01E02 - VersionB.mkv"),
            ep("e2_a", 1, 2, "/m/Show - S01E02 - VersionA.mkv"),
        ];
        let prefer = vec!["VersionA".to_owned(), "VersionB".to_owned()];
        let vf_in = VersionFilterInput {
            file_path: "/m/Show - S01E01 - VersionB.mkv",
            playlist: false,
            version_filter_re: "",
            media_source_id: "",
            version_prefer: &prefer,
            version_prefer_enabled: true,
            version_hand_picked: false,
        };
        let res = version_filter(&vf_in, &eps);
        let ids: Vec<&str> = res.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["e1_b", "e2_a"]);
    }

    #[test]
    fn hand_picked_start_followed_in_legacy_shape() {
        // Same versions, but B on episode 1 was hand-picked
        // (A preferred and available): episode 2 follows B.
        let eps = vec![
            ep("e1_a", 1, 1, "/m/Show - S01E01 - VersionA.mkv"),
            ep("e1_b", 1, 1, "/m/Show - S01E01 - VersionB.mkv"),
            ep("e2_b", 1, 2, "/m/Show - S01E02 - VersionB.mkv"),
            ep("e2_a", 1, 2, "/m/Show - S01E02 - VersionA.mkv"),
        ];
        let prefer = vec!["VersionA".to_owned(), "VersionB".to_owned()];
        let vf_in = VersionFilterInput {
            file_path: "/m/Show - S01E01 - VersionB.mkv",
            playlist: false,
            version_filter_re: "",
            media_source_id: "",
            version_prefer: &prefer,
            version_prefer_enabled: true,
            version_hand_picked: true,
        };
        let res = version_filter(&vf_in, &eps);
        let ids: Vec<&str> = res.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["e1_b", "e2_b"]);
    }

    #[test]
    fn prefer_first_keeps_builtin_heuristic_for_unmatched_episode() {
        // No template (no episode markers) and no fingerprint
        // regex: only the builtin official-rule pass can follow
        // VersionB. Episode 2 matches the prefer rule and plays
        // A; episode 3 matches no rule and must follow B via the
        // builtin pass, not degrade to its first version X.
        let eps = vec![
            ep("e1_b", 1, 1, "/m/alpha - VersionB.mkv"),
            ep("e2_a", 1, 2, "/m/beta VersionA.mkv"),
            ep("e2_b", 1, 2, "/m/gamma - VersionB.mkv"),
            ep("e3_x", 1, 3, "/m/delta VersionX.mkv"),
            ep("e3_b", 1, 3, "/m/epsilon - VersionB.mkv"),
        ];
        let prefer = vec!["VersionA".to_owned()];
        let vf_in = VersionFilterInput {
            file_path: "/m/alpha - VersionB.mkv",
            playlist: false,
            version_filter_re: "",
            media_source_id: "",
            version_prefer: &prefer,
            version_prefer_enabled: true,
            version_hand_picked: false,
        };
        let res = version_filter(&vf_in, &eps);
        let ids: Vec<&str> = res.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["e1_b", "e2_a", "e3_b"]);
    }

    #[test]
    fn prefer_first_anchored_rule_and_empty_rule_gate() {
        // Anchored rule: gate and pick share per-basename regex
        // semantics, so episode 2 upgrades to A.
        let eps = vec![
            ep("e1_b", 1, 1, "/m/Show S01E01 VersionB.mkv"),
            ep("e2_b", 1, 2, "/m/Show S01E02 VersionB.mkv"),
            ep("e2_a", 1, 2, "/m/Show S01E02 VersionA.mkv"),
        ];
        let prefer = vec![r"^.*VersionA\.mkv$".to_owned()];
        let vf_in = VersionFilterInput {
            file_path: "/m/Show S01E01 VersionB.mkv",
            playlist: false,
            version_filter_re: "",
            media_source_id: "",
            version_prefer: &prefer,
            version_prefer_enabled: true,
            version_hand_picked: false,
        };
        let res = version_filter(&vf_in, &eps);
        let ids: Vec<&str> = res.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["e1_b", "e2_a"]);

        // Empty rule alone: never triggers prefer-first; the
        // legacy template follow-current path decides (B).
        let prefer = vec![String::new()];
        let vf_in = VersionFilterInput {
            version_prefer: &prefer,
            ..vf_in
        };
        let res = version_filter(&vf_in, &eps);
        let ids: Vec<&str> = res.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["e1_b", "e2_b"]);
    }
}
