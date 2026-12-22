//! Subtitle track selection.
//!
//! Given all media streams and the subtitle index requested by the player
//! (`>=0` selected, `-1` unspecified, `-3` playlist external-only probe,
//! `<= -1000` synthetic index stamped on an explicitly picked
//! DeliveryUrl-only external track by the local selector),
//! decide the embedded subtitle index to force (`sub_inner_idx`, mpv `--sid`)
//! and/or the external subtitle stream to load.

use etlp_config::matching::{PriorityRules, cmp_priority_orders};

use crate::dto::MediaStream;

/// Base of the synthetic subtitle indexes the local selector
/// mints for DeliveryUrl-only external tracks: the index for
/// stream position `pos` is `SYNTHETIC_SUBTITLE_INDEX_BASE -
/// pos`, so every synthetic index is at or below the base,
/// distinct from `-1` (auto), `-2` (none) and `-3` (playlist
/// probe). The selector stamps the index onto the picked
/// stream in the PlaybackInfo payload; `page.html` mirrors
/// the `-1000` literal, pinned by a selector test.
pub const SYNTHETIC_SUBTITLE_INDEX_BASE: i64 = -1000;

/// The resolved subtitle selection.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SubtitleSelection {
    /// The (possibly updated) subtitle index.
    pub sub_index: i64,
    /// 1-based index of the embedded subtitle to force, or 0 for none.
    pub sub_inner_idx: i64,
    /// The chosen external subtitle stream, if any.
    pub selected: Option<MediaStream>,
}

/// Pick the global index of the highest-priority stream among `candidates`
/// (each is `(global_index, stream)`), or `None` if none match a rule.
///
/// Ties on the highest-priority matched keyword are broken by comparing
/// subsequent matched keywords in `priority` order; a track with additional
/// matches beats one without, and exact ties preserve original stream order.
fn best_by_priority(
    candidates: &[(usize, &MediaStream)],
    rules: &PriorityRules,
) -> Option<usize> {
    candidates
        .iter()
        .filter_map(|(gi, s)| {
            let orders = rules.orders(&s.priority_title());
            if orders.is_empty() {
                None
            } else {
                Some((orders, *gi))
            }
        })
        .min_by(|(a, _), (b, _)| cmp_priority_orders(a, b))
        .map(|(_, gi)| gi)
}

/// Select subtitles. `sub_index` is the player-provided index, `priority` the
/// `dev.subtitle_priority` rule list.
#[must_use]
pub fn subtitle_checker(
    streams: &[MediaStream],
    sub_index: i64,
    mount_disk_mode: bool,
    priority: &[String],
) -> SubtitleSelection {
    let rules = PriorityRules::new(priority);
    // A synthetic index only identifies its track via the
    // stamp the local selector put on the PlaybackInfo stream.
    // When no stream here carries it (the stamp landed on
    // another version, or the DeliveryUrl differed between
    // the detail and PlaybackInfo payloads), the pick is
    // unresolvable in this source: degrade to `-1` auto
    // priority selection instead of silently playing with
    // no subtitle. A missing real index keeps the explicit
    // no-match behaviour.
    let sub_index = if sub_index <= SYNTHETIC_SUBTITLE_INDEX_BASE
        && !streams.iter().any(|s| s.index == Some(sub_index))
    {
        -1
    } else {
        sub_index
    };
    let mut result = SubtitleSelection {
        sub_index,
        sub_inner_idx: 0,
        selected: None,
    };

    let subs: Vec<(usize, &MediaStream)> = streams
        .iter()
        .enumerate()
        .filter(|(_, s)| s.is_subtitle())
        .collect();
    let inner: Vec<(usize, &MediaStream)> = subs
        .iter()
        .filter(|(_, s)| !s.is_external)
        .copied()
        .collect();
    // An external stream is addressable with a non-negative Index
    // (a negative sentinel counts as missing, via the
    // /Subtitles/{index}/Stream URL) or with a usable DeliveryUrl
    // (loaded verbatim, no Index needed). One with neither is
    // excluded here so the embedded-subtitle fallback below still
    // applies instead of silently fetching subtitle stream 0.
    let external: Vec<(usize, &MediaStream)> = subs
        .iter()
        .filter(|(_, s)| {
            s.is_external
                && (s.index.is_some_and(|i| i >= 0)
                    || s.usable_delivery_url().is_some())
        })
        .copied()
        .collect();

    // -1 with no external but some embedded: pick embedded by priority.
    if sub_index == -1
        && external.is_empty()
        && !inner.is_empty()
        && let Some(global) = best_by_priority(&inner, &rules)
        && let Some(pos) = inner.iter().position(|(gi, _)| *gi == global)
    {
        result.sub_inner_idx = (pos + 1) as i64;
    }

    // Explicit selection (Index field, 0 is valid; synthetic
    // indexes <= -1000 were stamped onto the picked
    // DeliveryUrl-only track, so they match by equality too).
    if (sub_index >= 0 || sub_index <= SYNTHETIC_SUBTITLE_INDEX_BASE)
        && let Some((idx, stream)) = streams
            .iter()
            .enumerate()
            .find(|(_, s)| s.index == Some(sub_index))
    {
        if stream.is_external {
            result.selected = if mount_disk_mode {
                None
            } else {
                Some(stream.clone())
            };
        } else if let Some(pos) = inner.iter().position(|(gi, _)| *gi == idx) {
            result.sub_inner_idx = (pos + 1) as i64;
        }
    }

    // -1 / -3 without disk mode: pick an external subtitle by priority.
    if (sub_index == -1 || sub_index == -3) && !mount_disk_mode {
        if let Some(global) = best_by_priority(&external, &rules) {
            if let Some(stream) = streams.get(global) {
                result.selected = Some(stream.clone());
                result.sub_index = stream.index.unwrap_or(sub_index);
            }
        } else {
            result.selected = None;
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(
        index: i64,
        external: bool,
        title: &str,
        display: &str,
    ) -> MediaStream {
        MediaStream {
            stream_type: "Subtitle".to_owned(),
            index: Some(index),
            is_external: external,
            title: Some(title.to_owned()),
            display_title: display.to_owned(),
            ..MediaStream::default()
        }
    }

    fn video() -> MediaStream {
        MediaStream {
            stream_type: "Video".to_owned(),
            index: Some(0),
            ..MediaStream::default()
        }
    }

    fn priority() -> Vec<String> {
        ["中英", "简", "chi"]
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn unspecified_picks_embedded_by_priority() {
        // streams: video(0), sub eng(1), sub simplified-Chinese(2)
        let streams = vec![
            video(),
            sub(1, false, "", "English"),
            sub(2, false, "", "简体中文"),
        ];
        let r = subtitle_checker(&streams, -1, false, &priority());
        // Embedded simplified-Chinese subtitle matches; 2nd embedded one -> sid 2.
        assert_eq!(r.sub_inner_idx, 2);
        assert!(r.selected.is_none());
    }

    #[test]
    fn unspecified_picks_external_by_priority() {
        let streams = vec![
            video(),
            sub(1, true, "", "English"),
            sub(2, true, "", "中英双语"),
        ];
        let r = subtitle_checker(&streams, -1, false, &priority());
        // External present -> embedded branch skipped; external bilingual chosen.
        assert_eq!(r.sub_inner_idx, 0);
        assert_eq!(r.selected.map(|s| s.index), Some(Some(2)));
        assert_eq!(r.sub_index, 2);
    }

    #[test]
    fn explicit_embedded_selection_sets_sid() {
        let streams = vec![
            video(),
            sub(1, false, "", "English"),
            sub(2, false, "", "简体中文"),
        ];
        let r = subtitle_checker(&streams, 2, false, &priority());
        // Stream at global index 2 is the 2nd embedded subtitle -> sid 2.
        assert_eq!(r.sub_inner_idx, 2);
    }

    #[test]
    fn explicit_external_dropped_in_disk_mode() {
        let streams = vec![video(), sub(1, true, "", "中英")];
        let r = subtitle_checker(&streams, 1, true, &priority());
        assert!(r.selected.is_none());
        assert_eq!(r.sub_inner_idx, 0);
    }

    #[test]
    fn external_without_index_but_delivery_url_is_selected() {
        // Index null + valid DeliveryUrl: loadable verbatim, must
        // not be filtered out (regression from the Index guard).
        let mut ext = sub(0, true, "", "中英双语");
        ext.index = None;
        ext.codec = Some("ass".to_owned());
        ext.delivery_url =
            Some("/emby/Videos/1/1/Subtitles/2/0/Stream.ass".to_owned());
        let streams = vec![video(), ext, sub(2, false, "", "简体中文")];
        let r = subtitle_checker(&streams, -1, false, &priority());
        assert!(r.selected.is_some());
        assert_eq!(
            r.selected.and_then(|s| s.delivery_url),
            Some("/emby/Videos/1/1/Subtitles/2/0/Stream.ass".to_owned())
        );
    }

    #[test]
    fn external_without_index_or_usable_delivery_degrades() {
        // No Index and no usable DeliveryUrl (absent, empty, or a
        // sup bitmap track whose delivery URL is not loadable):
        // excluded, embedded fallback still applies.
        for (codec, delivery) in [
            (Some("ass"), None),
            (Some("ass"), Some("")),
            (
                Some("sup"),
                Some("/emby/Videos/1/1/Subtitles/2/0/Stream.sup"),
            ),
        ] {
            let mut ext = sub(0, true, "", "中英双语");
            ext.index = None;
            ext.codec = codec.map(ToOwned::to_owned);
            ext.delivery_url = delivery.map(ToOwned::to_owned);
            let streams = vec![video(), ext, sub(2, false, "", "简体中文")];
            let r = subtitle_checker(&streams, -1, false, &priority());
            assert!(r.selected.is_none(), "codec={codec:?}");
            assert_eq!(r.sub_inner_idx, 1, "codec={codec:?}");
        }
    }

    #[test]
    fn external_negative_index_is_missing_sentinel() {
        // Index -1 is a missing-index sentinel, not an address:
        // with a DeliveryUrl it loads via that; without one it is
        // excluded and the embedded fallback applies. Index 0
        // stays a valid address.
        let mut ext = sub(-1, true, "", "中英双语");
        ext.codec = Some("ass".to_owned());
        ext.delivery_url =
            Some("/emby/Videos/1/1/Subtitles/2/0/Stream.ass".to_owned());
        let streams = vec![video(), ext, sub(2, false, "", "简体中文")];
        let r = subtitle_checker(&streams, -1, false, &priority());
        assert!(r.selected.is_some());

        let ext = sub(-1, true, "", "中英双语");
        let streams = vec![video(), ext, sub(2, false, "", "简体中文")];
        let r = subtitle_checker(&streams, -1, false, &priority());
        assert!(r.selected.is_none());
        assert_eq!(r.sub_inner_idx, 1);

        let streams = vec![video(), sub(0, true, "", "中英双语")];
        let r = subtitle_checker(&streams, -1, false, &priority());
        assert_eq!(r.selected.map(|s| s.index), Some(Some(0)));
    }

    #[test]
    fn priority_tie_broken_by_subsequent_keyword_case_insensitively() {
        // Both tracks hit the first rule (keyword case differs from
        // the lowercased key); only the simplified one also hits
        // the second rule, so it wins despite coming later.
        let streams = vec![
            video(),
            sub(1, true, "[繁日]SweetSub", "Chinese Traditional"),
            sub(2, true, "[简日]SweetSub", "Chinese Simplified"),
        ];
        let prio = vec!["SweetSub".to_owned(), "简".to_owned()];
        let r = subtitle_checker(&streams, -1, false, &prio);
        assert_eq!(r.selected.map(|s| s.index), Some(Some(2)));
    }

    #[test]
    fn tie_on_fansub_breaks_by_secondary_keyword_order() {
        let streams = vec![
            video(),
            sub(2, true, "[繁日]喵萌奶茶屋", "Chinese Traditional (ASS)"),
            sub(3, true, "[简日]喵萌奶茶屋", "Chinese Simplified (ASS)"),
        ];
        let prio: Vec<String> = ["喵萌", "简日", "繁日", "简"]
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        let sel = subtitle_checker(&streams, -1, false, &prio);
        assert_eq!(sel.sub_index, 3);
        assert_eq!(
            sel.selected.as_ref().and_then(|s| s.title.as_deref()),
            Some("[简日]喵萌奶茶屋")
        );
    }

    #[test]
    fn tie_on_fansub_prefers_track_with_secondary_hit_over_none() {
        let streams = vec![
            video(),
            sub(2, true, "[繁日]喵萌奶茶屋", "Chinese Traditional (ASS)"),
            sub(3, true, "[简日]喵萌奶茶屋", "Chinese Simplified (ASS)"),
        ];
        let prio: Vec<String> =
            ["喵萌", "简"].into_iter().map(ToOwned::to_owned).collect();
        let sel = subtitle_checker(&streams, -1, false, &prio);
        assert_eq!(sel.sub_index, 3);
    }

    #[test]
    fn higher_primary_priority_still_beats_secondary_tiebreaker() {
        let streams = vec![
            video(),
            sub(2, true, "[简日]喵萌奶茶屋", "Chinese Simplified (ASS)"),
            sub(3, true, "[繁日]千夏字幕组", "Chinese Traditional (ASS)"),
        ];
        let prio: Vec<String> = ["千夏", "喵萌", "简"]
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        let sel = subtitle_checker(&streams, -1, false, &prio);
        assert_eq!(sel.sub_index, 3);
    }

    #[test]
    fn exact_tie_preserves_original_stream_order() {
        // Index order reversed against array order: exact ties
        // keep array position, not the smaller stream Index.
        let streams = vec![
            video(),
            sub(5, true, "[简日]喵萌奶茶屋 v1", "Chinese Simplified (ASS)"),
            sub(3, true, "[简日]喵萌奶茶屋 v2", "Chinese Simplified (ASS)"),
        ];
        let prio: Vec<String> =
            ["喵萌", "简"].into_iter().map(ToOwned::to_owned).collect();
        let sel = subtitle_checker(&streams, -1, false, &prio);
        assert_eq!(sel.sub_index, 5);
    }

    #[test]
    fn priority_matching_is_case_insensitive() {
        let streams = vec![
            video(),
            sub(2, true, "SweetSub [zh-Hant]", "Chinese Traditional (ASS)"),
            sub(3, true, "SweetSub [zh-Hans]", "Chinese Simplified (ASS)"),
        ];
        let prio: Vec<String> = ["SweetSub", "zh-Hans"]
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        let sel = subtitle_checker(&streams, -1, false, &prio);
        assert_eq!(sel.sub_index, 3);
    }

    #[test]
    fn explicit_synthetic_index_selects_stamped_track() {
        // The picked DeliveryUrl-only track is not the priority
        // winner; its stamped synthetic index must select it
        // exactly, not fall through to priority selection.
        let mut picked = sub(-1002, true, "", "English");
        picked.codec = Some("ass".to_owned());
        picked.delivery_url =
            Some("/emby/Videos/1/1/Subtitles/9/0/Stream.ass".to_owned());
        let streams = vec![video(), sub(1, true, "", "中英双语"), picked];
        let r = subtitle_checker(&streams, -1002, false, &priority());
        assert_eq!(r.selected.map(|s| s.index), Some(Some(-1002)));
        assert_eq!(r.sub_index, -1002);
    }

    #[test]
    fn unstamped_synthetic_index_falls_back_to_auto() {
        // No stream carries the synthetic stamp (it landed on
        // another version, or the DeliveryUrl differed): the
        // pick degrades to auto priority selection, not to
        // no subtitle.
        let streams = vec![video(), sub(1, true, "", "中英双语")];
        let r = subtitle_checker(&streams, -1002, false, &priority());
        assert_eq!(r.selected.map(|s| s.index), Some(Some(1)));
        assert_eq!(r.sub_index, 1);
        // With no addressable external, the embedded auto
        // fallback applies the same way.
        let streams = vec![video(), sub(2, false, "", "简体中文")];
        let r = subtitle_checker(&streams, -1002, false, &priority());
        assert!(r.selected.is_none());
        assert_eq!(r.sub_inner_idx, 1);
        assert_eq!(r.sub_index, -1);
    }

    #[test]
    fn no_matching_priority_selects_nothing() {
        let streams = vec![video(), sub(1, true, "", "Deutsch")];
        let r = subtitle_checker(&streams, -1, false, &priority());
        assert!(r.selected.is_none());
    }
}
