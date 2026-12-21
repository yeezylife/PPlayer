//! JSON DTOs for the Emby/Jellyfin API responses.
//!
//! Only the fields etlp actually consumes are modeled; everything else is
//! ignored by serde. Field names use the server's PascalCase via `rename`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Deserializes a field that may be absent OR explicitly `null` in JSON.
/// Both cases produce `T::default()`; a present value must still match
/// `T` exactly (inner `null` elements are not filtered).
fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// A chapter / marker entry returned by Emby/Jellyfin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Chapter {
    #[serde(rename = "Name", default)]
    pub name: Option<String>,
    #[serde(rename = "MarkerType", default)]
    pub marker_type: Option<String>,
    #[serde(rename = "StartPositionTicks", default)]
    pub start_position_ticks: Option<i64>,
}

/// One media stream (video / audio / subtitle) inside a media source.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct MediaStream {
    #[serde(
        rename = "Type",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub stream_type: String,
    #[serde(rename = "Index", default)]
    pub index: Option<i64>,
    #[serde(
        rename = "IsExternal",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub is_external: bool,
    #[serde(rename = "Title", default)]
    pub title: Option<String>,
    #[serde(
        rename = "DisplayTitle",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub display_title: String,
    #[serde(rename = "Codec", default)]
    pub codec: Option<String>,
    #[serde(rename = "DeliveryUrl", default)]
    pub delivery_url: Option<String>,
    #[serde(rename = "Path", default)]
    pub path: Option<String>,
}

impl MediaStream {
    /// The server-provided `DeliveryUrl` when it looks loadable
    /// directly: after trimming, a server-relative path (single
    /// leading `/`, not protocol-relative `//` or an absolute
    /// URL, which consumers would glue onto the server origin),
    /// and not a `sup` bitmap track (those must go through the
    /// `/Subtitles/{index}/Stream` endpoint instead). Single
    /// definition shared by subtitle selection and every URL
    /// builder; consumers still differ in whether they prefer
    /// this URL or the Index URL when both exist.
    #[must_use]
    pub fn usable_delivery_url(&self) -> Option<&str> {
        let url = self.delivery_url.as_deref()?.trim();
        let is_sup = self
            .codec
            .as_deref()
            .is_some_and(|c| c.trim().eq_ignore_ascii_case("sup"));
        (url.starts_with('/') && !url.starts_with("//") && !is_sup)
            .then_some(url)
    }

    /// Whether this stream is a subtitle track.
    #[must_use]
    pub fn is_subtitle(&self) -> bool {
        self.stream_type == "Subtitle"
    }

    /// The raw `"{title},{display_title}"` text used for priority
    /// matching. Case folding is left to `PriorityRules` (`new`
    /// folds the rules, `orders` folds the input), so callers
    /// must not pre-lowercase this.
    #[must_use]
    pub fn priority_title(&self) -> String {
        let title = self.title.as_deref().unwrap_or("");
        format!("{title},{}", self.display_title)
    }
}

/// One playable version (media source) of an item.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct MediaSource {
    #[serde(
        rename = "Id",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub id: String,
    #[serde(
        rename = "Name",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub name: String,
    #[serde(
        rename = "Path",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub path: String,
    #[serde(rename = "Container", default)]
    pub container: Option<String>,
    #[serde(rename = "VideoType", default)]
    pub video_type: Option<String>,
    #[serde(rename = "RunTimeTicks", default)]
    pub run_time_ticks: Option<i64>,
    #[serde(rename = "Size", default)]
    pub size: Option<i64>,
    #[serde(rename = "DirectStreamUrl", default)]
    pub direct_stream_url: Option<String>,
    #[serde(rename = "TranscodingUrl", default)]
    pub transcoding_url: Option<String>,
    #[serde(rename = "SupportsDirectPlay", default)]
    pub supports_direct_play: Option<bool>,
    #[serde(rename = "SupportsDirectStream", default)]
    pub supports_direct_stream: Option<bool>,
    /// Present when the source belongs to a different item (multi-version).
    #[serde(rename = "ItemId", default)]
    pub item_id: Option<String>,
    #[serde(
        rename = "MediaStreams",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub media_streams: Vec<MediaStream>,
}

/// A library item (episode / movie / video).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Item {
    #[serde(
        rename = "Id",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub id: String,
    #[serde(rename = "Name", default)]
    pub name: Option<String>,
    #[serde(rename = "Path", default)]
    pub path: Option<String>,
    #[serde(rename = "Type", default)]
    pub item_type: Option<String>,
    #[serde(rename = "IndexNumber", default)]
    pub index_number: Option<i64>,
    #[serde(rename = "ParentIndexNumber", default)]
    pub parent_index_number: Option<i64>,
    #[serde(rename = "IndexNumberEnd", default)]
    pub index_number_end: Option<i64>,
    #[serde(rename = "SeriesId", default)]
    pub series_id: Option<String>,
    #[serde(rename = "SeasonId", default)]
    pub season_id: Option<String>,
    #[serde(rename = "SeriesName", default)]
    pub series_name: Option<String>,
    /// Native-language title (e.g. the Japanese title for anime). For a movie
    /// this is the film's native title; for an episode it is the single
    /// episode's native title (not the series name). Used as a Bangumi search
    /// keyword on the movie path only.
    #[serde(rename = "OriginalTitle", default)]
    pub original_title: Option<String>,
    /// Genre tags reported by the server; used to gate Bangumi title search to
    /// anime only.
    #[serde(
        rename = "Genres",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub genres: Vec<String>,
    #[serde(rename = "ProductionYear", default)]
    pub production_year: Option<i64>,
    #[serde(rename = "ServerId", default)]
    pub server_id: Option<String>,
    #[serde(rename = "PremiereDate", default)]
    pub premiere_date: Option<String>,
    #[serde(rename = "RunTimeTicks", default)]
    pub run_time_ticks: Option<i64>,
    #[serde(
        rename = "MediaSources",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub media_sources: Vec<MediaSource>,
    #[serde(
        rename = "Chapters",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub chapters: Vec<Chapter>,
    #[serde(
        rename = "ProviderIds",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub provider_ids: BTreeMap<String, String>,
    /// Per-user playback state; only populated when the request carries a
    /// `UserId` and requests the `UserData` field. Used to backfill earlier
    /// episodes the user already watched in the media-server client.
    #[serde(rename = "UserData", default)]
    pub user_data: Option<UserData>,
}

/// Per-user item state returned in the `UserData` field.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct UserData {
    /// Whether the user has marked the item as played/watched.
    #[serde(
        rename = "Played",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub played: bool,
}

/// Response of `Items/{id}/PlaybackInfo`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct PlaybackInfo {
    #[serde(rename = "PlaySessionId", default)]
    pub play_session_id: Option<String>,
    #[serde(
        rename = "MediaSources",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub media_sources: Vec<MediaSource>,
}

/// Response of an item list endpoint (e.g. Resume, Episodes).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct ItemList {
    #[serde(
        rename = "Items",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub items: Vec<Item>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_source_null_path_deserializes_to_empty_string()
    -> Result<(), serde_json::Error> {
        let json = r#"{"Id": "src1", "Name": "Source", "Path": null}"#;
        let ms: MediaSource = serde_json::from_str(json)?;
        assert_eq!(ms.path, "");
        Ok(())
    }

    #[test]
    fn null_string_and_collection_fields_do_not_fail_whole_response()
    -> Result<(), serde_json::Error> {
        // Emby returns null (not just absent) for untitled streams
        // and empty collections; that must not fail PlaybackInfo.
        let json = r#"{
            "PlaySessionId": null,
            "MediaSources": [{
                "Id": null, "Name": null, "Path": null,
                "MediaStreams": [{
                    "Type": null, "Index": null, "IsExternal": null,
                    "DisplayTitle": null
                }]
            }]
        }"#;
        let info: PlaybackInfo = serde_json::from_str(json)?;
        let source = info.media_sources.first().expect("source");
        assert_eq!(source.id, "");
        assert_eq!(source.name, "");
        let stream = source.media_streams.first().expect("stream");
        assert_eq!(stream.display_title, "");
        assert!(!stream.is_external);

        let json = r#"{"Items": [{"Id": null, "Genres": null,
            "ProviderIds": null, "MediaSources": null,
            "UserData": {"Played": null}}]}"#;
        let list: ItemList = serde_json::from_str(json)?;
        let item = list.items.first().expect("item");
        assert_eq!(item.id, "");
        assert!(item.genres.is_empty());
        assert!(item.provider_ids.is_empty());
        assert!(item.media_sources.is_empty());
        assert!(!item.user_data.as_ref().expect("ud").played);

        let list: ItemList = serde_json::from_str(r#"{"Items": null}"#)?;
        assert!(list.items.is_empty());

        // Pin the wiring on the two collection fields the PlaybackInfo
        // path actually consumes (not just same-named Item fields).
        let info: PlaybackInfo =
            serde_json::from_str(r#"{"MediaSources": null}"#)?;
        assert!(info.media_sources.is_empty());
        let source: MediaSource =
            serde_json::from_str(r#"{"MediaStreams": null}"#)?;
        assert!(source.media_streams.is_empty());

        // Inner null elements are NOT filtered: only the outer field
        // may be null. A null genre / provider value is a type error,
        // same as a null element in Items/MediaStreams.
        assert!(
            serde_json::from_str::<Item>(r#"{"Genres": ["a", null]}"#).is_err()
        );
        assert!(
            serde_json::from_str::<Item>(r#"{"ProviderIds": {"Imdb": null}}"#)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn usable_delivery_url_requires_server_relative_path() {
        let stream = |codec: Option<&str>, url: Option<&str>| MediaStream {
            codec: codec.map(ToOwned::to_owned),
            delivery_url: url.map(ToOwned::to_owned),
            ..MediaStream::default()
        };
        // Normal server-relative path, token query kept verbatim;
        // surrounding whitespace is trimmed.
        assert_eq!(
            stream(
                Some("ass"),
                Some(" /emby/Videos/1/1/Subtitles/2/0/Stream.ass?api_key=t ")
            )
            .usable_delivery_url(),
            Some("/emby/Videos/1/1/Subtitles/2/0/Stream.ass?api_key=t")
        );
        // Shapes consumers would glue onto the origin: rejected.
        for url in [
            "",
            "   ",
            "emby/Videos/1/Stream.ass",
            "//cdn.example/Stream.ass",
            "https://cdn.example/Stream.ass",
        ] {
            assert_eq!(
                stream(Some("ass"), Some(url)).usable_delivery_url(),
                None,
                "url={url:?}"
            );
        }
        assert_eq!(stream(Some("ass"), None).usable_delivery_url(), None);
        // sup bitmap tracks are never directly loadable, any casing.
        for codec in ["sup", "SUP", " sup "] {
            assert_eq!(
                stream(Some(codec), Some("/emby/Stream.sup"))
                    .usable_delivery_url(),
                None,
                "codec={codec:?}"
            );
        }
    }

    #[test]
    fn item_null_chapters_deserializes_to_empty_vec()
    -> Result<(), serde_json::Error> {
        let json = r#"{"Id": "ep1", "Chapters": null}"#;
        let item: Item = serde_json::from_str(json)?;
        assert!(item.chapters.is_empty());
        Ok(())
    }

    #[test]
    fn chapter_tolerates_missing_and_null_fields()
    -> Result<(), serde_json::Error> {
        let json = r#"{
            "Id": "ep2",
            "Chapters": [
                {"Name": null, "MarkerType": null, "StartPositionTicks": null},
                {"Name": "Part A", "StartPositionTicks": 1230000000},
                {"MarkerType": "CreditsStart", "StartPositionTicks": 24668560000}
            ]
        }"#;
        let item: Item = serde_json::from_str(json)?;
        assert_eq!(item.chapters.len(), 3);
        assert_eq!(
            item.chapters.first().and_then(|c| c.start_position_ticks),
            None
        );
        assert_eq!(
            item.chapters.get(1).and_then(|c| c.name.as_deref()),
            Some("Part A")
        );
        assert_eq!(
            item.chapters.get(2).and_then(|c| c.marker_type.as_deref()),
            Some("CreditsStart")
        );
        Ok(())
    }
}
