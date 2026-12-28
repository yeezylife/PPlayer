//! The normalized playback context.
//!
//! `PlaybackData` is the Rust counterpart of the Python `data` dict produced by
//! `data_parser`. Python copies this dict per playlist episode and overrides a
//! few keys, so the same struct also represents a playlist entry; the
//! playlist-only fields are grouped at the end and default to empty.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{IntroMarkers, MediaChapter, Server, Subtitle};

/// Fraction of a media item's runtime required to treat playback as complete.
pub const PLAYBACK_COMPLETION_RATIO: f64 = 0.9;

/// Playback completion threshold expressed as a percentage.
pub const PLAYBACK_COMPLETION_PERCENT: f64 = PLAYBACK_COMPLETION_RATIO * 100.0;

fn default_completion_percent() -> f64 {
    PLAYBACK_COMPLETION_PERCENT
}

/// A full playback context for one media item.
///
/// Connection/identity fields drive progress write-back; media fields drive
/// player launch; the trailing playlist fields are populated when the item is
/// part of a playlist.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlaybackData {
    // ---- server / connection ----
    pub server: Server,
    pub scheme: String,
    pub netloc: String,
    pub api_key: String,
    /// Emby/Jellyfin device id.
    #[serde(default)]
    pub device_id: String,
    /// Plex client identifier.
    #[serde(default)]
    pub client_id: Option<String>,
    pub play_session_id: String,
    /// Extra request headers (Jellyfin auth / realtime reporting).
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub user_id: String,
    #[serde(default)]
    pub server_version: String,

    // ---- item identity ----
    pub item_id: String,
    #[serde(default)]
    pub media_source_id: String,
    /// Plex rating key (item id equivalent).
    #[serde(default)]
    pub rating_key: Option<String>,

    // ---- media / paths ----
    #[serde(default)]
    pub file_path: String,
    #[serde(default)]
    pub source_path: String,
    #[serde(default)]
    pub basename: String,
    #[serde(default)]
    pub media_basename: String,
    #[serde(default)]
    pub stream_url: String,
    #[serde(default)]
    pub media_path: String,
    #[serde(default)]
    pub media_title: String,
    #[serde(default)]
    pub fake_name: String,

    // ---- playback position / size ----
    #[serde(default)]
    pub start_sec: i64,
    #[serde(default)]
    pub total_sec: i64,
    #[serde(default)]
    pub position: f64,
    #[serde(default)]
    pub size: i64,
    /// Playback completion threshold percentage (default 90.0).
    #[serde(default = "default_completion_percent")]
    pub completion_percent: f64,
    /// Optional seconds to pull back when saving incomplete resume progress
    /// (default 0 = exact stop position).
    #[serde(default)]
    pub resume_rewind_sec: i64,

    // ---- mode flags ----
    #[serde(default)]
    pub mount_disk_mode: bool,
    #[serde(default)]
    pub is_multiple_episodes: bool,
    #[serde(default)]
    pub is_strm: bool,
    #[serde(default)]
    pub strm_direct: bool,
    #[serde(default)]
    pub is_http_source: bool,
    #[serde(default)]
    pub is_http_direct_strm: bool,

    // ---- subtitle / intro ----
    #[serde(default)]
    pub sub: Subtitle,
    /// Embedded audio track index to select (mpv --aid).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_inner_index: Option<i64>,
    #[serde(default)]
    pub intro: IntroMarkers,
    #[serde(default)]
    pub chapters: Vec<MediaChapter>,

    // ---- sync metadata (Trakt / Bangumi) ----
    /// Emby/Jellyfin item type ("Episode", "Movie", …). Used for sync routing.
    #[serde(default)]
    pub item_type: String,
    /// External provider IDs keyed by provider name ("Imdb", "Tmdb", "Tvdb",
    /// "Bangumi", …). Populated from the server response; empty for Plex items
    /// that do not supply Guid metadata.
    #[serde(default)]
    pub provider_ids: BTreeMap<String, String>,
    /// Emby/Jellyfin series ID — needed by Bangumi sync to correlate subjects.
    #[serde(default)]
    pub series_id: String,
    /// Emby/Jellyfin season ID; lets the mid-playback tail
    /// check refresh the same roster cache the detail page
    /// reads. Empty for movies / Plex / old sessions.
    #[serde(default)]
    pub season_id: String,
    /// Series display name (e.g. "Re:Zero"). Bangumi title-search keyword.
    #[serde(default)]
    pub series_name: String,
    /// Native-language title (Japanese for most anime). Preferred Bangumi
    /// search keyword when present, as it matches bgm's primary `name` field.
    #[serde(default)]
    pub original_title: String,
    /// Clean item display name (`Name`) reported by the media server. For a
    /// movie this is the localised film title; for an episode it is the single
    /// episode's title. Bangumi movie resolution uses it instead of the
    /// player-facing `media_title`, which carries year/quality/filename noise.
    #[serde(default)]
    pub item_name: String,
    /// Season number (`ParentIndexNumber`); drives walking bgm's sequel chain
    /// to the subject that represents this season.
    #[serde(default)]
    pub season_number: Option<i64>,
    /// Air date (`YYYY-MM-DD`) used to disambiguate the matched bgm episode.
    #[serde(default)]
    pub premiere_date: Option<String>,
    /// Genre tags; gate Bangumi title search to anime only.
    #[serde(default)]
    pub genres: Vec<String>,

    // ---- playlist-only (populated for playlist entries) ----
    /// Playlist position used for ordering (the Python `order` key).
    #[serde(default)]
    pub order: Option<i64>,
    /// Episode index number within the season.
    #[serde(default)]
    pub index: Option<i64>,
    /// Marks the currently playing entry in the playlist.
    #[serde(default)]
    pub is_start_file: bool,
    /// Cached resolved redirect URL for this entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_url: Option<String>,
    /// Final reported stop second for this entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_sec: Option<i64>,
}

impl PlaybackData {
    /// The runtime is missing when Emby/Jellyfin could not report it; the
    /// Python sentinel is `total_sec == 86400` (24h). Plex uses a different
    /// large sentinel and is excluded.
    #[must_use]
    pub fn runtime_missing(&self) -> bool {
        self.server != Server::Plex && self.total_sec == 86_400
    }

    /// Watched fraction in `[0, 1]`, guarding against a zero runtime.
    #[must_use]
    pub fn progress_fraction(&self, stop_sec: i64) -> f64 {
        if self.total_sec <= 0 {
            0.0
        } else {
            stop_sec as f64 / self.total_sec as f64
        }
    }

    /// Watched percentage in `[0, 100]`, guarding against a zero runtime.
    #[must_use]
    pub fn progress_percent(&self, stop_sec: i64) -> f64 {
        (self.progress_fraction(stop_sec) * 100.0).clamp(0.0, 100.0)
    }

    /// Watched percentage threshold required to treat playback as complete.
    /// Falls back to [`PLAYBACK_COMPLETION_PERCENT`] when unconfigured or <= 0.
    #[must_use]
    pub fn completion_threshold(&self) -> f64 {
        if self.completion_percent > 0.0 {
            self.completion_percent
        } else {
            PLAYBACK_COMPLETION_PERCENT
        }
    }

    /// Watched percentage in `[0, 100]` evaluated against an explicit total duration.
    #[must_use]
    pub fn progress_percent_duration(
        &self,
        stop_sec: i64,
        total_sec: i64,
    ) -> f64 {
        if total_sec <= 0 {
            0.0
        } else {
            ((stop_sec as f64 / total_sec as f64) * 100.0).clamp(0.0, 100.0)
        }
    }

    /// Whether `stop_sec` reaches the completion threshold evaluated against an explicit total duration.
    #[must_use]
    pub fn is_complete_at_duration(
        &self,
        stop_sec: i64,
        total_sec: i64,
    ) -> bool {
        self.progress_percent_duration(stop_sec, total_sec) + 1e-9
            >= self.completion_threshold()
    }

    /// Whether `stop_sec` reaches the completion threshold.
    #[must_use]
    pub fn is_complete_at(&self, stop_sec: i64) -> bool {
        self.is_complete_at_duration(stop_sec, self.total_sec)
    }

    /// Whether a watched percentage reaches the completion threshold.
    #[must_use]
    pub fn is_complete_percent(&self, progress: f64) -> bool {
        progress + 1e-9 >= self.completion_threshold()
    }

    /// Whether a watched percentage reaches the default completion threshold.
    #[must_use]
    pub fn is_complete_percent_default(progress: f64) -> bool {
        progress + 1e-9 >= PLAYBACK_COMPLETION_PERCENT
    }
}

/// Active player session serialized to disk so a restarting etlp service can
/// reconnect to the still-running player process and finish tracking/sync.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveSession {
    pub session_id: usize,
    pub ipc_path: std::path::PathBuf,
    pub player_kind: crate::PlayerKind,
    pub data: PlaybackData,
    pub episode_list: Vec<PlaybackData>,
    pub ordered_episodes: Vec<PlaybackData>,
    pub disable_progress_report: bool,
    #[serde(default)]
    pub created_at: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_missing_only_for_emby_sentinel() {
        let mut d = PlaybackData {
            server: Server::Emby,
            total_sec: 86_400,
            ..PlaybackData::default()
        };
        assert!(d.runtime_missing());
        d.total_sec = 1200;
        assert!(!d.runtime_missing());
        d.server = Server::Plex;
        d.total_sec = 86_400;
        assert!(!d.runtime_missing());
    }

    #[test]
    fn progress_fraction_guards_zero_runtime() {
        let mut d = PlaybackData {
            total_sec: 0,
            ..PlaybackData::default()
        };
        assert!((d.progress_fraction(100) - 0.0).abs() < 1e-9);
        d.total_sec = 200;
        assert!((d.progress_fraction(100) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn completion_threshold_defaults_to_ninety_percent() {
        let d = PlaybackData {
            total_sec: 100,
            ..PlaybackData::default()
        };
        assert!(!d.is_complete_at(89));
        assert!(d.is_complete_at(90));
        assert_eq!(PLAYBACK_COMPLETION_PERCENT, 90.0);
        assert!(!d.is_complete_percent(89.9));
        assert!(d.is_complete_percent(90.0));
        assert!(!PlaybackData::is_complete_percent_default(89.9));
        assert!(PlaybackData::is_complete_percent_default(90.0));
    }

    #[test]
    fn custom_completion_threshold_is_respected() {
        let d = PlaybackData {
            total_sec: 100,
            completion_percent: 75.0,
            ..PlaybackData::default()
        };
        assert!(!d.is_complete_at(74));
        assert!(d.is_complete_at(75));
        assert!(!d.is_complete_percent(74.9));
        assert!(d.is_complete_percent(75.0));
    }

    #[test]
    fn serde_roundtrip_preserves_core_fields() {
        let d = PlaybackData {
            server: Server::Jellyfin,
            item_id: "42".into(),
            total_sec: 1200,
            order: Some(3),
            ..PlaybackData::default()
        };
        let json = serde_json::to_string(&d).unwrap_or_default();
        let back: PlaybackData =
            serde_json::from_str(&json).unwrap_or_default();
        assert_eq!(back.item_id, "42");
        assert_eq!(back.server, Server::Jellyfin);
        assert_eq!(back.order, Some(3));
    }
}
