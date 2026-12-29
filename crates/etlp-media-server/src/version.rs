//! Version selection and comparison.
//!
//! * [`pick_by_prefer_rules`] is the shared `version_prefer` matcher:
//!   ordered case-insensitive regex rules (plain keywords match as
//!   substrings) over per-candidate names; [`select_version_index`]
//!   wraps it with a first-source fallback for the initial pick.
//! * [`match_version_range`] reproduces `match_version_range`: whether a dotted
//!   version string falls within an inclusive `min-max` range.

/// A version label/basename with season/episode markers removed,
/// lowercased: one release's identity across episodes (`S03E03`
/// and `S03E04` names of the same version normalise equal). The
/// hand-pick follow fallback in both playlist shapes matches on
/// this when template/token heuristics fail on a renamed file.
#[must_use]
pub(crate) fn normalized_version_label(text: &str) -> String {
    let mut out = text.to_lowercase();
    for pattern in [r"s\d+[-_ ]*e\d+", r"ep?\d+", r"第?\s*\d+\s*[话話集期]"]
    {
        if let Ok(re) = regex::RegexBuilder::new(pattern)
            .case_insensitive(true)
            .build()
        {
            out = re.replace_all(&out, "").into_owned();
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Pick the candidate preferred by the ordered `version_prefer` rules.
///
/// This is the one matching semantics every version-preference path
/// shares (initial source pick, legacy playlist, alternate playlist,
/// local selector preselection): each rule is a case-insensitive
/// regular expression — a plain keyword matches as a substring, and
/// alternation/anchors work as written — tested against each
/// candidate's names (basename and/or release label) individually,
/// never against a joined string, so `^.*VersionA\.mkv$` can match.
/// Recorded/accepted: rules are regexes on every path now, so a
/// legacy literal keyword containing metacharacters (`[VCB]`,
/// `v2.0`) changes meaning; plain keywords are unaffected and the
/// config comment documents regex semantics.
/// Empty and invalid rules are skipped (an empty rule must not match
/// everything). The first rule with a match wins; within a rule the
/// first matching candidate wins. `None` when no rule matches.
#[must_use]
pub fn pick_by_prefer_rules(
    candidates: &[Vec<String>],
    rules: &[String],
) -> Option<usize> {
    for rule in rules {
        if rule.is_empty() {
            continue;
        }
        let Ok(re) = regex::RegexBuilder::new(rule)
            .case_insensitive(true)
            .build()
        else {
            continue;
        };
        if let Some(index) = candidates
            .iter()
            .position(|names| names.iter().any(|name| re.is_match(name)))
        {
            return Some(index);
        }
    }
    None
}

/// Pick the source index preferred by the ordered `rules`, falling
/// back to `0` when `rules` is empty or nothing matches. `names` are
/// the per-source basenames; matching is [`pick_by_prefer_rules`].
#[must_use]
pub fn select_version_index(names: &[String], rules: &[String]) -> usize {
    let candidates: Vec<Vec<String>> =
        names.iter().map(|name| vec![name.clone()]).collect();
    pick_by_prefer_rules(&candidates, rules).unwrap_or(0)
}

/// Parse a dotted version into numeric components, ignoring non-numeric parts.
fn parse_version(version: &str) -> Vec<i64> {
    version
        .split('.')
        .map(|part| part.trim().parse::<i64>().unwrap_or(0))
        .collect()
}

/// Compare two dotted versions component-wise (shorter is zero-padded).
fn compare_version(a: &str, b: &str) -> std::cmp::Ordering {
    let (va, vb) = (parse_version(a), parse_version(b));
    let max = va.len().max(vb.len());
    for i in 0..max {
        let x = va.get(i).copied().unwrap_or(0);
        let y = vb.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            std::cmp::Ordering::Equal => continue,
            other => return other,
        }
    }
    std::cmp::Ordering::Equal
}

/// Whether `version` is within the inclusive `min-max` range
/// (e.g. `"4.6.7.0-4.7.14.0"`). Malformed ranges yield `false`.
#[must_use]
pub fn match_version_range(version: &str, range: &str) -> bool {
    let Some((min, max)) = range.trim().split_once('-') else {
        return false;
    };
    compare_version(version, min.trim()).is_ge()
        && compare_version(version, max.trim()).is_le()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_lowercase()).collect()
    }

    fn rules(items: &[&str]) -> Vec<String> {
        items.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn empty_rules_pick_first() {
        let n = names(&["a.vcb.mkv", "b.baha.mkv"]);
        assert_eq!(select_version_index(&n, &[]), 0);
    }

    #[test]
    fn picks_highest_priority_rule_source() {
        // Priority order: vcb before baha; baha source is index 1.
        let n = names(&["ep01.Baha.mkv", "ep01.VCB.mkv"]);
        let r = rules(&["vcb", "baha"]);
        assert_eq!(select_version_index(&n, &r), 1);
    }

    #[test]
    fn falls_back_to_first_on_no_match() {
        let n = names(&["ep01.GroupA.mkv", "ep01.GroupB.mkv"]);
        let r = rules(&["nonexistent"]);
        assert_eq!(select_version_index(&n, &r), 0);
    }

    #[test]
    fn earlier_rule_wins_over_later_even_if_later_is_index_zero() {
        // "baha" is index 0, "vcb" is index 1, but rule order prefers vcb.
        let n = names(&["ep.Baha.mkv", "ep.VCB.mkv"]);
        let r = rules(&["vcb", "baha"]);
        assert_eq!(select_version_index(&n, &r), 1);
    }

    #[test]
    fn anchored_and_alternation_rules_match_per_name() {
        let n = names(&["ep01.VersionB.mkv", "ep01.VersionA.mkv"]);
        // Anchors apply to a single basename, not a joined string.
        assert_eq!(
            select_version_index(&n, &rules(&[r"^.*VersionA\.mkv$"])),
            1
        );
        // Alternation is a regex, not a literal keyword.
        let n = names(&["ep01.Baha.mkv", "ep01.MWeb.mkv"]);
        assert_eq!(select_version_index(&n, &rules(&["CHDWEB|MWeb"])), 1);
    }

    #[test]
    fn empty_and_invalid_rules_are_skipped() {
        let n = names(&["ep01.VersionB.mkv", "ep01.VersionA.mkv"]);
        // An empty rule must not match everything (first source);
        // it is skipped and the next rule decides.
        assert_eq!(select_version_index(&n, &rules(&["", "VersionA"])), 1);
        assert_eq!(select_version_index(&n, &rules(&["", "("])), 0);
        let candidates: Vec<Vec<String>> =
            n.iter().map(|name| vec![name.clone()]).collect();
        assert_eq!(pick_by_prefer_rules(&candidates, &rules(&[""])), None);
    }

    #[test]
    fn version_range_inclusive_bounds() {
        assert!(match_version_range("4.7.0.0", "4.6.7.0-4.7.14.0"));
        assert!(match_version_range("4.6.7.0", "4.6.7.0-4.7.14.0"));
        assert!(match_version_range("4.7.14.0", "4.6.7.0-4.7.14.0"));
        assert!(!match_version_range("4.8.0.0", "4.6.7.0-4.7.14.0"));
        assert!(!match_version_range("4.6.6.9", "4.6.7.0-4.7.14.0"));
    }

    #[test]
    fn version_range_zero_pads_shorter() {
        // Shorter side is zero-padded: "4.8" == "4.8.0.0" < "4.8.0.40".
        assert!(match_version_range("4.8.0.40", "4.8-9.9.9.9"));
        assert!(!match_version_range("4.7", "4.8-9.9.9.9"));
        assert!(!match_version_range("4.8", "4.8.0.40-9.9.9.9"));
    }

    #[test]
    fn malformed_range_is_false() {
        assert!(!match_version_range("4.7", "not-a-range-x"));
        assert!(!match_version_range("4.7", "noseparator"));
    }
}
