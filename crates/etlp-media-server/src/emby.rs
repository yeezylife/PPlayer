//! Thin Emby/Jellyfin API client.
//!
//! Covers the endpoints used during playback: `PlaybackInfo` (used to backfill
//! strm runtime) and the "continue watching" Resume list. Authentication is via
//! the `X-Emby-Token` query parameter, which Emby accepts for these endpoints.

use etlp_net::{HttpClient, NetError, auth_headers, wire_device_id};

use crate::dto::{Item, ItemList, PlaybackInfo};

/// A lightweight Emby client bound to one server + credentials.
#[derive(Debug, Clone)]
pub struct EmbyClient {
    http: HttpClient,
    host: String,
    api_key: String,
    user_id: String,
    device_id: String,
}

impl EmbyClient {
    /// Create a client. `host` should be the server origin (the Python code
    /// strips any trailing `/web/index...`); a trailing slash is trimmed.
    #[must_use]
    pub fn new(
        http: HttpClient,
        host: impl Into<String>,
        api_key: impl Into<String>,
        user_id: impl Into<String>,
    ) -> Self {
        let host = host.into().trim_end_matches('/').to_owned();
        Self {
            http,
            host,
            api_key: api_key.into(),
            user_id: user_id.into(),
            device_id: String::new(),
        }
    }

    #[must_use]
    pub fn with_device_id(mut self, device_id: impl Into<String>) -> Self {
        self.device_id = device_id.into();
        self
    }

    fn headers(&self) -> Vec<(String, String)> {
        auth_headers(
            &self.device_id,
            Some(self.user_id.as_str()),
            Some(self.api_key.as_str()),
        )
    }

    fn url(&self, path: &str) -> String {
        format!("{}/emby/{path}", self.host)
    }

    /// `Items/{item_id}/PlaybackInfo` — fetch the (possibly backfilled) media
    /// sources for an item.
    pub async fn playback_info(
        &self,
        item_id: &str,
    ) -> Result<PlaybackInfo, NetError> {
        let url = self.url(&format!("Items/{item_id}/PlaybackInfo"));
        self.http
            .get_json_with_headers(
                &url,
                &[("X-Emby-Token", self.api_key.as_str())],
                &self.headers(),
            )
            .await
    }

    /// `Shows/{show_id}/Episodes` — the episodes of a season.
    ///
    /// Mirrors `list_episodes`: `show_id` is the season id (falling back to the
    /// series id when the season is unknown), and `season_id` is passed as a
    /// query filter only when it is known.
    /// When `include_alternate` is `true` the `AlternateMediaSources` field is
    /// requested, making the server collapse every version of an episode into a
    /// single item (parse with [`crate::alternate::assemble_episodes_alt`]).
    /// When `false` the legacy shape (one item per version) is returned.
    pub async fn episodes(
        &self,
        show_id: &str,
        season_id: Option<&str>,
        include_alternate: bool,
    ) -> Result<ItemList, NetError> {
        let url = self.url(&format!("Shows/{show_id}/Episodes"));
        let fields = if include_alternate {
            "MediaSources,AlternateMediaSources,Path,ProviderIds,Chapters"
        } else {
            "MediaSources,Path,ProviderIds,Chapters"
        };
        let mut params =
            vec![("Fields", fields), ("X-Emby-Token", self.api_key.as_str())];
        if let Some(season_id) = season_id {
            params.push(("SeasonId", season_id));
        }
        self.http
            .get_json_with_headers(&url, &params, &self.headers())
            .await
    }

    /// `Shows/{show_id}/Episodes` with per-user watched status.
    ///
    /// Like [`Self::episodes`] but bound to the client's `user_id` and requesting
    /// the `UserData` field, so each returned item carries its `played` flag.
    /// Used to backfill earlier episodes the user already watched in the
    /// media-server client before third-party sync was enabled.
    pub async fn episodes_with_status(
        &self,
        show_id: &str,
        season_id: Option<&str>,
    ) -> Result<ItemList, NetError> {
        let url = self.url(&format!("Shows/{show_id}/Episodes"));
        let mut params = vec![
            ("Fields", "ProviderIds,PremiereDate,UserData"),
            ("UserId", self.user_id.as_str()),
            ("X-Emby-Token", self.api_key.as_str()),
        ];
        if let Some(season_id) = season_id {
            params.push(("SeasonId", season_id));
        }
        self.http
            .get_json_with_headers(&url, &params, &self.headers())
            .await
    }

    /// `Users/{user_id}/Items/{item_id}` — fetch a single item's metadata.
    ///
    /// Requests the `ProviderIds` and `PremiereDate` fields. Provider ids let an
    /// episode be reported to Trakt by show ids + season/episode number (the
    /// match Trakt resolves most reliably); a series item's `PremiereDate` is
    /// the show's first air date, used as the Bangumi search floor. Reading it
    /// from the series item (rather than an S01E01 episode) is robust even when
    /// season 1 is not in the library. The returned [`Item`] carries
    /// empty/None values when the server supplies none.
    pub async fn item(&self, item_id: &str) -> Result<Item, NetError> {
        let url = self.url(&format!("Users/{}/Items/{item_id}", self.user_id));
        self.http
            .get_json_with_headers(
                &url,
                &[
                    ("Fields", "ProviderIds,PremiereDate,Chapters"),
                    ("X-Emby-Token", self.api_key.as_str()),
                ],
                &self.headers(),
            )
            .await
    }

    /// Build the direct-stream URL for an item.
    ///
    /// `container` defaults to `"mkv"` when absent. If `media_source_id` is
    /// provided, it is appended as `MediaSourceId=`. The device id uses
    /// the same wire form as the auth header when one is set.
    #[must_use]
    pub fn stream_url_for_item(
        &self,
        item_id: &str,
        container: Option<&str>,
        media_source_id: Option<&str>,
    ) -> String {
        let ext = container.unwrap_or("mkv");
        let base = format!(
            "{}/emby/Videos/{item_id}/stream.{ext}?api_key={}&Static=true",
            self.host, self.api_key
        );
        let base = if self.device_id.is_empty() {
            base
        } else {
            format!("{base}&DeviceId={}", wire_device_id(&self.device_id))
        };
        match media_source_id {
            Some(id) if !id.is_empty() => format!("{base}&MediaSourceId={id}"),
            _ => base,
        }
    }

    /// `Users/{user_id}/Items/Resume` — the "continue watching" list.
    pub async fn resume_items(&self) -> Result<ItemList, NetError> {
        let url = self.url(&format!("Users/{}/Items/Resume", self.user_id));
        self.http
            .get_json_with_headers(
                &url,
                &[
                    ("Fields", "MediaStreams,PremiereDate,Path"),
                    ("MediaTypes", "Video"),
                    ("Limit", "12"),
                    ("X-Emby-Token", self.api_key.as_str()),
                ],
                &self.headers(),
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[tokio::test]
    async fn playback_info_parses_media_sources() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/emby/Items/55/PlaybackInfo"))
            .and(query_param("X-Emby-Token", "KEY"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "PlaySessionId": "ps-1",
                    "MediaSources": [
                        {"Id": "src1", "Name": "v1", "Path": "/m/a.mkv",
                         "RunTimeTicks": 12_000_000_000_i64}
                    ]
                }),
            ))
            .mount(&server)
            .await;

        let http = HttpClient::new().expect("client");
        let client = EmbyClient::new(http, server.uri(), "KEY", "U");
        let info = client.playback_info("55").await.expect("playback_info");
        assert_eq!(info.play_session_id.as_deref(), Some("ps-1"));
        assert_eq!(info.media_sources.len(), 1);
        let src = info.media_sources.first().expect("one source");
        assert_eq!(src.id, "src1");
        assert_eq!(src.run_time_ticks, Some(12_000_000_000));
    }

    #[tokio::test]
    async fn resume_items_parses_list() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/emby/Users/U/Items/Resume"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "Items": [
                        {"Id": "1", "Name": "Ep1", "Path": "/m/s01e01.mkv",
                         "IndexNumber": 1, "ParentIndexNumber": 1}
                    ]
                }),
            ))
            .mount(&server)
            .await;

        let http = HttpClient::new().expect("client");
        let client = EmbyClient::new(http, server.uri(), "KEY", "U");
        let list = client.resume_items().await.expect("resume");
        assert_eq!(list.items.len(), 1);
        let item = list.items.first().expect("one item");
        assert_eq!(item.id, "1");
        assert_eq!(item.index_number, Some(1));
    }

    #[tokio::test]
    async fn item_parses_provider_ids() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/emby/Users/U/Items/900"))
            .and(query_param("X-Emby-Token", "KEY"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "Id": "900",
                    "Type": "Series",
                    "PremiereDate": "2011-04-17T00:00:00.0000000Z",
                    "ProviderIds": { "Tvdb": "121361", "Tmdb": "1399" }
                }),
            ))
            .mount(&server)
            .await;

        let http = HttpClient::new().expect("client");
        let client = EmbyClient::new(http, server.uri(), "KEY", "U");
        let item = client.item("900").await.expect("item");
        assert_eq!(
            item.provider_ids.get("Tvdb").map(String::as_str),
            Some("121361")
        );
        assert_eq!(
            item.provider_ids.get("Tmdb").map(String::as_str),
            Some("1399")
        );
        assert_eq!(
            item.premiere_date.as_deref(),
            Some("2011-04-17T00:00:00.0000000Z")
        );
    }

    #[tokio::test]
    async fn episodes_and_item_request_chapters_field() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/emby/Shows/S1/Episodes"))
            .and(query_param(
                "Fields",
                "MediaSources,AlternateMediaSources,Path,ProviderIds,Chapters",
            ))
            .and(query_param("X-Emby-Token", "KEY"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "Items": [{
                        "Id": "E1",
                        "Chapters": [
                            { "Name": "Intro Start", "MarkerType": "IntroStart", "StartPositionTicks": 900_000_000 }
                        ]
                    }]
                }),
            ))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/emby/Shows/S2/Episodes"))
            .and(query_param(
                "Fields",
                "MediaSources,Path,ProviderIds,Chapters",
            ))
            .and(query_param("X-Emby-Token", "KEY"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "Items": [] })),
            )
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/emby/Users/U/Items/E1"))
            .and(query_param("Fields", "ProviderIds,PremiereDate,Chapters"))
            .and(query_param("X-Emby-Token", "KEY"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "Id": "E1",
                    "Chapters": [
                        { "Name": "Credits", "MarkerType": "CreditsStart", "StartPositionTicks": 12_000_000_000_i64 }
                    ]
                }),
            ))
            .mount(&server)
            .await;

        let http = HttpClient::new().expect("client");
        let client = EmbyClient::new(http, server.uri(), "KEY", "U");

        let alt = client.episodes("S1", None, true).await.expect("alt");
        assert_eq!(alt.items.len(), 1);
        assert_eq!(alt.items.first().map(|i| i.chapters.len()), Some(1));

        let plain = client.episodes("S2", None, false).await.expect("plain");
        assert!(plain.items.is_empty());

        let item = client.item("E1").await.expect("item");
        assert_eq!(item.chapters.len(), 1);
    }

    #[test]
    fn host_trailing_slash_trimmed() {
        let http = HttpClient::new().expect("client");
        let client = EmbyClient::new(http, http_host(), "K", "U");
        assert_eq!(client.url("Items/1"), "https://h/emby/Items/1");
    }

    fn http_host() -> String {
        "https://h/".to_owned()
    }
}
