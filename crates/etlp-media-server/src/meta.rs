//! Title, intro-marker, and chapter derivation.
//!
//! * [`emby_title`]: pretty display title for movies and episodes.
//! * [`intro_markers`]: extract opening start/end seconds from chapter markers.
//! * [`parse_chapters`]: normalize all Emby/Jellyfin chapter & marker entries
//!   into mpv-ready chapters.

use etlp_core::{IntroMarkers, MediaChapter};

use crate::dto::Item;

/// Tick values are 100ns; `10^7` ticks per second.
const TICKS_PER_SEC: i64 = 10_000_000;
const TICKS_PER_SEC_F64: f64 = 10_000_000.0;
/// Adjacent chapters within this threshold (seconds) are deduplicated,
/// preferring entries with an explicit structured `MarkerType`.
const CHAPTER_DEDUP_EPSILON_SEC: f64 = 0.5;

/// Build the Emby display title.
///
/// * Movie (no `SeasonId`): `Name` or `Name (Year)`.
/// * Episode missing index numbers: `Series - Name`.
/// * Episode: `Series S{p}:E{i} - Name`, with an `-E{end}` range when present.
#[must_use]
pub fn emby_title(item: &Item) -> String {
    let name = item.name.as_deref().unwrap_or("");
    // Movie: no season id.
    if item.season_id.is_none() {
        return match item.production_year {
            Some(year) => format!("{name} ({year})"),
            None => name.to_owned(),
        };
    }
    let series = item.series_name.as_deref().unwrap_or("");
    let (Some(parent), Some(index)) =
        (item.parent_index_number, item.index_number)
    else {
        return format!("{series} - {name}");
    };
    match item.index_number_end {
        Some(end) => format!("{series} S{parent}:E{index}-{end} - {name}"),
        None => format!("{series} S{parent}:E{index} - {name}"),
    }
}

/// Whether a tick value should be ignored: it ends in nine zeros (a "round"
/// placeholder), matching the Python `str(ticks).endswith('000000000')`.
fn is_placeholder_ticks(ticks: i64) -> bool {
    ticks.to_string().ends_with("000000000")
}

/// Extract intro (opening) markers from the item's chapters.
///
/// Considers the first five chapters, keeps those with a marker type that are
/// neither placeholder ticks nor a zero-position generic `Chapter`, and only
/// yields markers when one or two such chapters remain.
#[must_use]
pub fn intro_markers(item: &Item) -> IntroMarkers {
    let mut result = IntroMarkers::default();
    let candidates: Vec<(&str, i64)> = item
        .chapters
        .iter()
        .take(5)
        .filter_map(|c| {
            let marker = c.marker_type.as_deref()?;
            let ticks = c.start_position_ticks?;
            if ticks < 0 || is_placeholder_ticks(ticks) {
                return None;
            }
            if ticks == 0 && marker == "Chapter" {
                return None;
            }
            Some((marker, ticks))
        })
        .collect();

    if candidates.is_empty() || candidates.len() > 2 {
        return result;
    }
    for (marker, ticks) in candidates {
        match marker {
            "IntroStart" => {
                result.start = Some(ticks / TICKS_PER_SEC);
            }
            "IntroEnd" => {
                result.end = Some(ticks / TICKS_PER_SEC);
            }
            _ => {}
        }
    }
    result
}

/// Clean noisy Emby chapter title suffixes (e.g. `#DB` from intro/chapter DB
/// plugins) and trim surrounding whitespace.
fn clean_chapter_name(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    let without_suffix = trimmed
        .strip_suffix("#DB")
        .or_else(|| trimmed.strip_suffix("#db"))
        .unwrap_or(trimmed)
        .trim();
    (!without_suffix.is_empty()).then(|| without_suffix.to_owned())
}

/// Normalize Emby/Jellyfin `Chapters` into sorted, deduplicated mpv-ready
/// chapters.
///
/// Supports structured `MarkerType` values (`IntroStart`, `IntroEnd`,
/// `CreditsStart`, `CreditsEnd`) as well as regular `Chapter` / untyped
/// entries. Entries missing `StartPositionTicks` or with negative timestamps
/// are discarded. Entries within 0.5 seconds of each other are deduplicated,
/// preferring those with an explicit structured `MarkerType`.
#[must_use]
pub fn parse_chapters(item: &Item) -> Vec<MediaChapter> {
    struct RawChapter {
        title: Option<String>,
        time: f64,
        is_marker: bool,
    }

    let mut entries: Vec<RawChapter> = item
        .chapters
        .iter()
        .filter_map(|c| {
            let ticks = c.start_position_ticks?;
            if ticks < 0 {
                return None;
            }
            let time = ticks as f64 / TICKS_PER_SEC_F64;
            if !time.is_finite() {
                return None;
            }
            let (title, is_marker) = match c.marker_type.as_deref() {
                Some("IntroStart") => (Some("Opening".to_owned()), true),
                Some("IntroEnd") => (Some("Main".to_owned()), true),
                Some("CreditsStart") => (Some("Credits".to_owned()), true),
                Some("CreditsEnd") => (Some("Post-Credits".to_owned()), true),
                _ => (clean_chapter_name(c.name.as_deref()), false),
            };
            Some(RawChapter {
                title,
                time,
                is_marker,
            })
        })
        .collect();

    // Sort ascending by time; when timestamps tie, structured markers win.
    entries.sort_by(|a, b| {
        a.time
            .total_cmp(&b.time)
            .then_with(|| b.is_marker.cmp(&a.is_marker))
    });

    let mut deduped: Vec<RawChapter> = Vec::with_capacity(entries.len());
    for entry in entries {
        if let Some(last) = deduped.last_mut()
            && (entry.time - last.time).abs() < CHAPTER_DEDUP_EPSILON_SEC
        {
            if entry.is_marker && !last.is_marker {
                *last = entry;
            }
            continue;
        }
        deduped.push(entry);
    }

    deduped
        .into_iter()
        .enumerate()
        .map(|(idx, entry)| MediaChapter {
            title: entry
                .title
                .unwrap_or_else(|| format!("Chapter {}", idx + 1)),
            time: entry.time,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::Chapter;

    fn chapter(marker: &str, ticks: i64) -> Chapter {
        Chapter {
            name: None,
            marker_type: Some(marker.to_owned()),
            start_position_ticks: Some(ticks),
        }
    }

    #[test]
    fn movie_title_with_and_without_year() {
        let mut m = Item {
            name: Some("Inception".into()),
            ..Item::default()
        };
        assert_eq!(emby_title(&m), "Inception");
        m.production_year = Some(2010);
        assert_eq!(emby_title(&m), "Inception (2010)");
    }

    #[test]
    fn episode_title_with_index() {
        let item = Item {
            name: Some("The Beginning".into()),
            season_id: Some("s1".into()),
            series_name: Some("Show".into()),
            parent_index_number: Some(1),
            index_number: Some(3),
            ..Item::default()
        };
        assert_eq!(emby_title(&item), "Show S1:E3 - The Beginning");
    }

    #[test]
    fn episode_title_with_range_and_missing_index() {
        let mut item = Item {
            name: Some("Two-parter".into()),
            season_id: Some("s1".into()),
            series_name: Some("Show".into()),
            parent_index_number: Some(1),
            index_number: Some(3),
            index_number_end: Some(4),
            ..Item::default()
        };
        assert_eq!(emby_title(&item), "Show S1:E3-4 - Two-parter");
        item.index_number = None;
        assert_eq!(emby_title(&item), "Show - Two-parter");
    }

    #[test]
    fn intro_markers_extracted_from_two_chapters() {
        let item = Item {
            chapters: vec![
                chapter("IntroStart", 0),
                chapter("IntroEnd", 900_000_000),
            ],
            ..Item::default()
        };
        let intro = intro_markers(&item);
        assert_eq!(intro.start, Some(0));
        assert_eq!(intro.end, Some(90));
    }

    #[test]
    fn placeholder_ticks_and_too_many_chapters_ignored() {
        // Nine-zero ticks are filtered out.
        let item = Item {
            chapters: vec![chapter("IntroEnd", 9_000_000_000)],
            ..Item::default()
        };
        assert_eq!(intro_markers(&item), IntroMarkers::default());

        // More than two valid chapters -> nothing.
        let busy = Item {
            chapters: vec![
                chapter("IntroStart", 100_000_001),
                chapter("IntroEnd", 900_000_001),
                chapter("Other", 950_000_001),
            ],
            ..Item::default()
        };
        assert_eq!(intro_markers(&busy), IntroMarkers::default());
    }

    #[test]
    fn parse_chapters_handles_markers_regular_sorting_and_ticks() {
        let item = Item {
            chapters: vec![
                Chapter {
                    name: Some("Credits#DB".into()),
                    marker_type: Some("CreditsStart".into()),
                    start_position_ticks: Some(24_668_560_000),
                },
                Chapter {
                    name: Some("Part 1#DB".into()),
                    marker_type: Some("Chapter".into()),
                    start_position_ticks: Some(0),
                },
                Chapter {
                    name: Some("Intro Start".into()),
                    marker_type: Some("IntroStart".into()),
                    start_position_ticks: Some(900_000_000),
                },
                Chapter {
                    name: Some("Intro End".into()),
                    marker_type: Some("IntroEnd".into()),
                    start_position_ticks: Some(1_800_000_000),
                },
                Chapter {
                    name: None,
                    marker_type: None,
                    start_position_ticks: Some(12_000_000_000),
                },
                Chapter {
                    name: Some("After".into()),
                    marker_type: Some("CreditsEnd".into()),
                    start_position_ticks: Some(25_500_000_000),
                },
            ],
            ..Item::default()
        };

        let chapters = parse_chapters(&item);
        assert_eq!(
            chapters,
            vec![
                MediaChapter {
                    title: "Part 1".into(),
                    time: 0.0,
                },
                MediaChapter {
                    title: "Opening".into(),
                    time: 90.0,
                },
                MediaChapter {
                    title: "Main".into(),
                    time: 180.0,
                },
                MediaChapter {
                    title: "Chapter 4".into(),
                    time: 1200.0,
                },
                MediaChapter {
                    title: "Credits".into(),
                    time: 2466.856,
                },
                MediaChapter {
                    title: "Post-Credits".into(),
                    time: 2550.0,
                },
            ]
        );
    }

    #[test]
    fn parse_chapters_filters_invalid_and_deduplicates_preferring_markers() {
        let item = Item {
            chapters: vec![
                // Missing ticks -> ignored
                Chapter {
                    name: Some("NoTime".into()),
                    marker_type: Some("Chapter".into()),
                    start_position_ticks: None,
                },
                // Negative ticks -> ignored
                Chapter {
                    name: Some("Neg".into()),
                    marker_type: Some("Chapter".into()),
                    start_position_ticks: Some(-10_000_000),
                },
                // Regular chapter at 89.8s, IntroStart at 90.0s -> keep IntroStart
                Chapter {
                    name: Some("OP".into()),
                    marker_type: Some("Chapter".into()),
                    start_position_ticks: Some(898_000_000),
                },
                Chapter {
                    name: Some("IntroStart".into()),
                    marker_type: Some("IntroStart".into()),
                    start_position_ticks: Some(900_000_000),
                },
                // CreditsStart at 1200.0s, regular at 1200.3s -> keep CreditsStart
                Chapter {
                    name: None,
                    marker_type: Some("CreditsStart".into()),
                    start_position_ticks: Some(12_000_000_000),
                },
                Chapter {
                    name: Some("ED".into()),
                    marker_type: None,
                    start_position_ticks: Some(12_003_000_000),
                },
            ],
            ..Item::default()
        };

        let chapters = parse_chapters(&item);
        assert_eq!(
            chapters,
            vec![
                MediaChapter {
                    title: "Opening".into(),
                    time: 90.0,
                },
                MediaChapter {
                    title: "Credits".into(),
                    time: 1200.0,
                },
            ]
        );
    }
}
