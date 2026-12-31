//! HTTP Range streaming for local media files.
//!
//! `GET /send_media_file`: validates a token, checks the file extension, and
//! serves the file with proper `Content-Range` / 206 Partial Content support.

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;
use tracing::{info, warn};

use crate::state::SharedState;

/// Query parameters for `GET /send_media_file`.
#[derive(Debug, Deserialize)]
pub struct SendMediaQuery {
    /// Security token matching `dev.http_server_token` in the config.
    #[serde(default)]
    pub token: String,
    /// URL-encoded absolute path to the local file.
    pub file_path: String,
}

/// `GET /send_media_file` – serve a local media or subtitle file with HTTP
/// Range support.
///
/// Returns:
/// - 403 if the token does not match the config.
/// - 400 if the file extension is not a recognised media/subtitle type.
/// - 404 if the file does not exist.
/// - 206 Partial Content for ranged requests.
/// - 200 for full-file requests.
pub async fn send_media_file(
    State(state): State<SharedState>,
    Query(params): Query<SendMediaQuery>,
    headers: HeaderMap,
) -> Response {
    let server_token = match state.config.read() {
        Ok(cfg) => cfg.dev.http_server_token.clone().unwrap_or_default(),
        Err(e) => {
            warn!("send_media_file: config lock poisoned: {e}");
            return StatusCode::FORBIDDEN.into_response();
        }
    };

    // Fail closed: an unset/blank `dev.http_server_token` must never turn into
    // an empty-token match that exposes arbitrary local media files.
    if server_token.trim().is_empty() {
        warn!(
            "send_media_file: rejected request because dev.http_server_token is not configured"
        );
        return StatusCode::FORBIDDEN.into_response();
    }
    if params.token != server_token {
        warn!("send_media_file: rejected request with invalid token");
        return StatusCode::FORBIDDEN.into_response();
    }

    let path = &params.file_path;

    if !has_valid_extension(path) {
        warn!("send_media_file: unsupported extension for {path:?}");
        return StatusCode::BAD_REQUEST.into_response();
    }

    // Open on the blocking pool: a media path on a hung
    // SMB/NFS/FUSE mount can block open/stat for tens of
    // seconds, and a synchronous open in the async handler
    // would park a runtime worker per request until the
    // local service stalls. The size comes from the opened
    // handle, so Content-Length always describes the file
    // actually being streamed (no stat/open swap window).
    // A FIFO/device at a media path is not servable media:
    // the regular-file open rejects it (local deviation:
    // non-regular-file closure).
    let owned_path = path.to_owned();
    let opened = tokio::task::spawn_blocking(move || {
        let file =
            etlp_core::open_regular_file(std::path::Path::new(&owned_path))?;
        let size = file.metadata()?.len();
        Ok::<_, std::io::Error>((file, size))
    })
    .await;
    let (file, file_size) = match opened {
        Ok(Ok(pair)) => pair,
        Ok(Err(e))
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData
            ) =>
        {
            return (StatusCode::NOT_FOUND, "File not found").into_response();
        }
        Ok(Err(e)) => {
            warn!("send_media_file: open failed: {e}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        Err(e) => {
            warn!("send_media_file: open task failed: {e}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let file = tokio::fs::File::from_std(file);

    let range_header = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    match range_header {
        Some(range) => serve_range(file, file_size, &range).await,
        None => serve_full(file, file_size),
    }
}

/// Serve the full file with a 200 response.
fn serve_full(file: tokio::fs::File, file_size: u64) -> Response {
    info!("send_media_file: full size={file_size}");
    let stream = ReaderStream::new(file);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, file_size)
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Parse a `Range: bytes=START-END` header and serve the slice.
async fn serve_range(
    mut file: tokio::fs::File,
    file_size: u64,
    range: &str,
) -> Response {
    let (start, end) = parse_range(range, file_size);

    if start >= file_size || end >= file_size || start > end {
        let range_str = format!("bytes */{file_size}");
        return Response::builder()
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&range_str)
                    .unwrap_or_else(|_| HeaderValue::from_static("bytes */*")),
            )
            .body(Body::empty())
            .unwrap_or_else(|_| {
                StatusCode::RANGE_NOT_SATISFIABLE.into_response()
            });
    }

    let byte_count = end - start + 1;
    info!("send_media_file: range {start}-{end}/{file_size}");

    if let Err(e) = file.seek(std::io::SeekFrom::Start(start)).await {
        warn!("send_media_file: seek failed: {e}");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }

    let limited = file.take(byte_count);
    let stream = ReaderStream::new(limited);
    let range_str = format!("bytes {start}-{end}/{file_size}");
    Response::builder()
        .status(StatusCode::PARTIAL_CONTENT)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&range_str)
                .unwrap_or_else(|_| HeaderValue::from_static("bytes 0-0/0")),
        )
        .header(header::CONTENT_LENGTH, byte_count)
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Parse a `bytes=START-END` range header, filling in defaults from `file_size`.
///
/// Returns `(start, end)` where both are inclusive byte offsets.
fn parse_range(header: &str, file_size: u64) -> (u64, u64) {
    let stripped = match header.strip_prefix("bytes=") {
        Some(s) => s,
        None => return (0, file_size.saturating_sub(1)),
    };
    let (start_str, end_str) = match stripped.split_once('-') {
        Some(pair) => pair,
        None => return (0, file_size.saturating_sub(1)),
    };
    let start: u64 = start_str.trim().parse().unwrap_or(0);
    let end: u64 = if end_str.trim().is_empty() {
        file_size.saturating_sub(1)
    } else {
        end_str
            .trim()
            .parse()
            .unwrap_or(file_size.saturating_sub(1))
    };
    (start, end)
}

const VIDEO_EXT: &[&str] = &[
    "webm", "mkv", "flv", "vob", "ogv", "ogg", "gifv", "mng", "mov", "avi",
    "qt", "wmv", "yuv", "rm", "asf", "amv", "mp4", "m4p", "m4v", "mpg", "mp2",
    "mpeg", "mpe", "mpv", "svi", "3gp", "3g2", "mxf", "roq", "nsv", "f4v",
    "f4p", "f4a", "f4b", "mod", "rrc",
];

const SUB_EXT: &[&str] = &[
    "srt", "sub", "ass", "ssa", "vtt", "sbv", "smi", "sami", "mpl", "txt",
    "dks", "pjs", "stl", "usf", "cdg", "idx", "ttml",
];

pub(crate) fn has_video_extension(path: &str) -> bool {
    let Some(ext) = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
    else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    VIDEO_EXT.contains(&lower.as_str())
}

fn has_valid_extension(path: &str) -> bool {
    let Some(ext) = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
    else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    VIDEO_EXT.contains(&lower.as_str()) || SUB_EXT.contains(&lower.as_str())
}

trait IntoResponseExt {
    fn into_response(self) -> Response;
}

impl IntoResponseExt for StatusCode {
    fn into_response(self) -> Response {
        axum::response::IntoResponse::into_response(self)
    }
}

impl IntoResponseExt for (StatusCode, &'static str) {
    fn into_response(self) -> Response {
        axum::response::IntoResponse::into_response(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_range_full_range() {
        assert_eq!(parse_range("bytes=0-99", 200), (0, 99));
    }

    #[test]
    fn parse_range_open_end() {
        assert_eq!(parse_range("bytes=100-", 200), (100, 199));
    }

    #[test]
    fn parse_range_open_start() {
        // "bytes=-" is technically invalid; we fall back gracefully.
        assert_eq!(parse_range("bytes=-", 200), (0, 199));
    }

    #[test]
    fn parse_range_no_prefix_falls_back() {
        assert_eq!(parse_range("invalid", 200), (0, 199));
    }

    #[test]
    fn has_valid_extension_video() {
        assert!(has_valid_extension("/media/film.mkv"));
        assert!(has_valid_extension("/media/clip.mp4"));
        assert!(!has_valid_extension("/media/doc.pdf"));
    }

    #[test]
    fn has_valid_extension_subtitle() {
        assert!(has_valid_extension("/subs/track.srt"));
        assert!(has_valid_extension("/subs/track.ass"));
    }

    #[test]
    fn has_valid_extension_case_insensitive() {
        assert!(has_valid_extension("/media/FILM.MKV"));
    }

    #[tokio::test]
    async fn send_media_file_wrong_token_returns_403() {
        use axum::http::{Method, Request};
        use tower::ServiceExt as _;

        use crate::router::build_router;
        use crate::state::test_helpers::test_state;

        let (state, _dir) = test_state();
        let app = build_router(state);
        let req = Request::builder()
            .method(Method::GET)
            .uri("/send_media_file?token=wrong&file_path=/tmp/x.mkv")
            .body(axum::body::Body::empty())
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn send_media_file_unset_token_fails_closed() {
        use axum::http::{Method, Request};
        use tower::ServiceExt as _;

        use crate::router::build_router;
        use crate::state::test_helpers::test_state;

        let (state, _dir) = test_state();
        let app = build_router(state);
        for uri in [
            "/send_media_file?file_path=/tmp/x.mkv",
            "/send_media_file?token=&file_path=/tmp/x.mkv",
        ] {
            let req = Request::builder()
                .method(Method::GET)
                .uri(uri)
                .body(axum::body::Body::empty())
                .unwrap();
            let res = app.clone().oneshot(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::FORBIDDEN, "uri={uri}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn send_media_file_fifo_path_returns_404_without_blocking() {
        use axum::http::{Method, Request};
        use tower::ServiceExt as _;

        use crate::router::build_router;
        use crate::state::test_helpers::test_state;

        let dir = tempfile::tempdir().expect("tempdir");
        let fifo = dir.path().join("movie.mkv");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("run mkfifo");
        assert!(status.success());

        let (state, _dir) = test_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.dev.http_server_token = Some("secret".into());
        }
        let app = build_router(state);
        let uri = format!(
            "/send_media_file?token=secret&file_path={}",
            fifo.display()
        );
        let req = Request::builder()
            .method(Method::GET)
            .uri(uri)
            .body(axum::body::Body::empty())
            .unwrap();
        let res = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            app.oneshot(req),
        )
        .await
        .expect("FIFO media path must not block")
        .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn send_media_file_configured_token_required() {
        use axum::http::{Method, Request};
        use tower::ServiceExt as _;

        use crate::router::build_router;
        use crate::state::test_helpers::test_state;

        let (state, _dir) = test_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.dev.http_server_token = Some("secret".into());
        }
        let app = build_router(state);

        let unauthorized = Request::builder()
            .method(Method::GET)
            .uri("/send_media_file?file_path=/tmp/x.mkv")
            .body(axum::body::Body::empty())
            .unwrap();
        let res = app.clone().oneshot(unauthorized).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        // Matching token passes auth and reaches the file lookup (404 here).
        let authorized = Request::builder()
            .method(Method::GET)
            .uri("/send_media_file?token=secret&file_path=/tmp/x.mkv")
            .body(axum::body::Body::empty())
            .unwrap();
        let res = app.oneshot(authorized).await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }
}
