//! Utility route handlers: miss-runtime start-sec, Trakt OAuth callback,
//! folder-open, and local media-file playback.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Json;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::info;

use crate::platform::{open_folder, open_media_file};
use crate::state::SharedState;

// ── /miss_runtime_start_sec ────────────────────────────────────────────────────

/// Query parameters for `GET /miss_runtime_start_sec`.
#[derive(Debug, Deserialize)]
pub struct MissRuntimeQuery {
    /// Media server hostname (part of the cache key).
    #[serde(default)]
    pub netloc: String,
    /// Item identifier.
    #[serde(default)]
    pub item_id: String,
    /// If present, **store** this value; if absent, **retrieve** it.
    #[serde(default)]
    pub stop_sec: Option<String>,
}

/// Response for a start-sec retrieval.
#[derive(Debug, Serialize)]
pub struct StartSecResponse {
    pub start_sec: i64,
}

/// `GET /miss_runtime_start_sec`
///
/// - With `?stop_sec=N`: stores `N` as the resume position for
///   `"{netloc}-{item_id}"`. Returns `{"msg": "ok"}`.
/// - Without `stop_sec`: returns `{"start_sec": N}` (0 when not set).
pub async fn miss_runtime_start_sec(
    State(state): State<SharedState>,
    Query(q): Query<MissRuntimeQuery>,
) -> (StatusCode, Json<Value>) {
    let key = format!("{}-{}", q.netloc, q.item_id);

    if let Some(sec_str) = q.stop_sec {
        let parsed: i64 =
            sec_str.trim().parse::<f64>().map(|f| f as i64).unwrap_or(0);
        match state.miss_runtime.write() {
            Ok(mut map) => {
                map.insert(key.clone(), parsed);
                info!("miss_runtime: stored resume position ({parsed}s)");
            }
            Err(e) => {
                tracing::warn!("miss_runtime write lock poisoned: {e}");
            }
        }
        (StatusCode::OK, Json(json!({"msg": "ok"})))
    } else {
        let start_sec = state
            .miss_runtime
            .read()
            .ok()
            .and_then(|m| m.get(&key).copied())
            .unwrap_or(0);
        info!("miss_runtime: retrieved resume position ({start_sec}s)");
        (StatusCode::OK, Json(json!({"start_sec": start_sec})))
    }
}

// ── /trakt_auth ────────────────────────────────────────────────────────────────

/// Query parameters for `GET /trakt_auth`.
#[derive(Debug, Deserialize)]
pub struct TraktAuthQuery {
    /// OAuth authorisation code returned by Trakt after user approval.
    #[serde(default)]
    pub code: Option<String>,
    /// Single-use CSRF `state` paired with an in-memory PKCE `code_verifier`.
    #[serde(default)]
    pub state: Option<String>,
}

/// `GET /trakt_auth` – OAuth redirect callback for Trakt.
///
/// PKCE (`S256`) flow only (`?code=…&state=…`): `state` is always required
/// and single-use, so a web page cannot inject an attacker `code` via an
/// `<img>` tag against this localhost callback and overwrite the saved
/// token — regardless of whether a `client_secret` is configured (secret
/// holders use the Device Flow, which never hits this route). Always
/// returns 200 so the browser page loads cleanly regardless of outcome.
pub async fn trakt_auth(
    State(state): State<SharedState>,
    Query(q): Query<TraktAuthQuery>,
) -> (StatusCode, String) {
    trakt_auth_with_base_url(state, q, etlp_sync::TraktApi::DEFAULT_BASE_URL)
        .await
}

async fn trakt_auth_with_base_url(
    state: SharedState,
    q: TraktAuthQuery,
    base_url: &str,
) -> (StatusCode, String) {
    let Some(code) = q.code.as_deref().map(str::trim).filter(|s| !s.is_empty())
    else {
        return (StatusCode::OK, "Kiseki: trakt auth – no code".to_owned());
    };
    info!("trakt_auth: exchanging code");

    let (
        client_id,
        client_id_is_custom,
        client_secret,
        token_path,
        trakt_proxy,
    ) = {
        let cfg = match state.config.read() {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("trakt_auth: config lock poisoned: {e}");
                return (
                    StatusCode::OK,
                    "Kiseki: trakt auth – config error".to_owned(),
                );
            }
        };
        // Prefer a user-configured Client ID, falling back to the built-in
        // public one compiled into official builds. The effective secret is
        // dropped when the built-in ID is in use, so a leftover secret from
        // a personal app is never sent alongside it.
        let id = cfg
            .trakt
            .effective_client_id()
            .unwrap_or_default()
            .to_owned();
        let is_custom = cfg.trakt.using_custom_client_id();
        let secret = cfg.trakt.effective_client_secret().to_owned();
        let path = state.working_dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        let proxy = etlp_sync::SyncProxy::new(
            cfg.dev.proxy_http.clone(),
            cfg.dev.proxy_https.clone(),
            cfg.dev.proxy_enabled,
        );
        (id, is_custom, secret, path, proxy)
    };

    if client_id.is_empty() {
        tracing::warn!("trakt_auth: [trakt] client_id missing");
        return (
            StatusCode::OK,
            "Kiseki: trakt auth – credentials not configured".to_owned(),
        );
    }

    let Some(raw_state) = q.state.as_deref() else {
        tracing::warn!("trakt_auth: rejected callback without state");
        return (
            StatusCode::OK,
            "Kiseki: trakt auth – missing state".to_owned(),
        );
    };
    let trimmed_state = raw_state.trim();
    let pending = if trimmed_state.is_empty() {
        None
    } else {
        state.take_trakt_pkce(trimmed_state)
    };
    let Some(pending_pkce) = pending else {
        tracing::warn!(
            "trakt_auth: rejected invalid, expired, or replayed state"
        );
        return (
            StatusCode::OK,
            "Kiseki: trakt auth – invalid or expired state".to_owned(),
        );
    };

    match etlp_sync::TraktApi::new(
        &client_id,
        &client_secret,
        "",
        &token_path,
        base_url,
        trakt_proxy,
    ) {
        Ok(api) => {
            let mut api = api.with_custom_client_id(client_id_is_custom);
            let result = api
                .exchange_code_with_pkce(
                    code,
                    &pending_pkce.redirect_uri,
                    &pending_pkce.code_verifier,
                )
                .await;
            match result {
                Ok(_) => {
                    info!("trakt_auth: token saved");
                    (StatusCode::OK, "Kiseki: trakt auth success".to_owned())
                }
                Err(e) => {
                    tracing::warn!("trakt_auth: token exchange failed: {e}");
                    (
                        StatusCode::OK,
                        "Kiseki: trakt auth – exchange failed".to_owned(),
                    )
                }
            }
        }
        Err(e) => {
            tracing::warn!("trakt_auth: TraktApi::new failed: {e}");
            (
                StatusCode::OK,
                "Kiseki: trakt auth – init failed".to_owned(),
            )
        }
    }
}

// ── /openFolder ───────────────────────────────────────────────────────────────

/// JSON body for `POST /openFolder`.
#[derive(Debug, Deserialize)]
pub struct OpenFolderBody {
    /// Absolute path to the directory (or file inside it) to open.
    #[serde(default, alias = "full_path")]
    pub file_path: String,
}

const EXECUTABLE_BUNDLE_EXT: &[&str] = &[
    "app", "workflow", "action", "scptd", "pkg", "mpkg", "bundle", "plugin",
    "prefpane", "xpc",
];

/// True only for an existing directory with a macOS executable-bundle
/// extension, and only on macOS: elsewhere a `.app`/`.pkg` name is an
/// ordinary directory or file. Regular files never match, so opening
/// the parent of e.g. `installer.pkg` stays allowed.
fn is_executable_bundle_dir(path: &std::path::Path, macos: bool) -> bool {
    macos
        && path.is_dir()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| {
                let lower = ext.to_ascii_lowercase();
                EXECUTABLE_BUNDLE_EXT.contains(&lower.as_str())
            })
}

/// `POST /openFolder` – open an existing local directory in the platform file manager.
///
/// Translates server paths via configured `[path_map]` rules first, then
/// rejects macOS executable bundle directories (e.g. `.app`, `.workflow`) so
/// `open` can never launch an application bundle. If `file_path` points to an
/// existing regular file, its existing parent directory is opened instead.
pub async fn open_folder_route(
    State(state): State<SharedState>,
    Json(body): Json<OpenFolderBody>,
) -> StatusCode {
    let trimmed = body.file_path.trim();
    if trimmed.is_empty() {
        tracing::warn!("open_folder: rejected empty file_path");
        return StatusCode::BAD_REQUEST;
    }

    let path_pairs = match state.config.read() {
        Ok(cfg) => cfg.path_translation_pairs(),
        Err(e) => {
            tracing::warn!("open_folder: config lock poisoned: {e}");
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
    };
    let translated = etlp_media_server::translate_path(trimmed, &path_pairs);
    let translated = translated.trim();
    if translated.is_empty() {
        tracing::warn!(
            file_path = ?body.file_path,
            "open_folder: rejected empty translated file_path"
        );
        return StatusCode::BAD_REQUEST;
    }

    // Post-translation platform validation, mirroring /playMediaFile:
    // an unmapped `/srv/media` must not be read as a Windows
    // root-relative path. Pre-translation input stays unchecked here so
    // Linux source paths still reach path_map.
    if validate_translated_media_path(translated, cfg!(windows)).is_err() {
        tracing::warn!(
            file_path = ?body.file_path,
            translated = ?translated,
            "open_folder: rejected invalid translated file_path"
        );
        return StatusCode::BAD_REQUEST;
    }

    let path = std::path::Path::new(translated);
    // Canonicalize for the bundle check so a symlink with an innocuous
    // name cannot hide an executable bundle target. The original path is
    // still what gets opened (canonical Windows paths carry a `\\?\`
    // prefix explorer may reject).
    let canonical = std::fs::canonicalize(path).ok();
    let macos = cfg!(target_os = "macos");
    if is_executable_bundle_dir(path, macos)
        || canonical
            .as_deref()
            .is_some_and(|c| is_executable_bundle_dir(c, macos))
    {
        tracing::warn!(
            file_path = ?body.file_path,
            translated = ?translated,
            "open_folder: rejected executable bundle directory"
        );
        return StatusCode::BAD_REQUEST;
    }

    let dir_to_open = if path.is_dir() {
        Some(path)
    } else if path.is_file() {
        path.parent().filter(|p| {
            p.is_dir()
                && !is_executable_bundle_dir(p, macos)
                && !std::fs::canonicalize(p)
                    .is_ok_and(|c| is_executable_bundle_dir(&c, macos))
        })
    } else {
        None
    };

    let Some(dir) = dir_to_open else {
        tracing::warn!(
            file_path = ?body.file_path,
            translated = ?translated,
            "open_folder: rejected non-existent or non-directory path"
        );
        return StatusCode::BAD_REQUEST;
    };

    let Some(dir_str) = dir.to_str() else {
        return StatusCode::BAD_REQUEST;
    };
    if dir_str.trim().starts_with('-') {
        tracing::warn!(
            file_path = ?body.file_path,
            "open_folder: rejected leading-dash directory"
        );
        return StatusCode::BAD_REQUEST;
    }

    if let Err(e) = open_folder(dir_str) {
        tracing::warn!("open_folder: {e}");
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    StatusCode::OK
}

// ── /playMediaFile ─────────────────────────────────────────────────────────────

/// JSON body for `POST /playMediaFile`.
#[derive(Debug, Deserialize)]
pub struct PlayMediaFileBody {
    /// Absolute path to the media file.
    #[serde(default)]
    pub file_path: String,
    /// Deprecated: ignored for security; the configured player from app config
    /// is always used instead of a caller-supplied executable path.
    #[serde(default)]
    pub player_path: String,
}

/// Post-translation media path validation, mirroring `open_media_file`
/// so a rejected path maps to 400 here instead of a spawn-time 500. On
/// Windows this also rejects `/xxx` option forms (UNC `//nas/...` still
/// passes). `windows` is a parameter so the Windows branch is testable
/// on any platform. Never apply this before path_map translation: a
/// Linux source path like `/mnt/disk1/movie.mkv` is a legitimate input
/// on Windows precisely because translation rewrites it.
fn validate_translated_media_path(
    path: &str,
    windows: bool,
) -> std::io::Result<()> {
    if windows {
        etlp_player::executable::validate_windows_media_path(path)
    } else {
        etlp_player::executable::validate_media_path(path)
    }
}

/// Resolve a `/playMediaFile` request to the `(player, file)` pair that
/// would be spawned: the configured player (dev override first, then
/// `emby.player`; the caller-supplied `player_path` is never consulted)
/// and the path_map-translated, validated local video file.
///
/// Pure decision logic split from the route so tests can assert the
/// selected player directly instead of only observing a 200.
fn resolve_play_media_target(
    body: &PlayMediaFileBody,
    dev_player_path: Option<&str>,
    emby_player: &str,
    path_pairs: &[(String, String)],
    windows: bool,
) -> Result<(String, String), StatusCode> {
    let trimmed_file = body.file_path.trim();
    // Pre-translation: platform-independent checks only. A `/mnt/...`
    // source path must survive to translation on Windows.
    if etlp_player::executable::validate_media_path(trimmed_file).is_err() {
        tracing::warn!(
            file_path = ?body.file_path,
            "play_media_file: rejected invalid file_path"
        );
        return Err(StatusCode::BAD_REQUEST);
    }

    if !body.player_path.trim().is_empty() {
        tracing::warn!(
            "play_media_file: ignoring caller-supplied player_path; using configured player"
        );
    }

    let configured_player = dev_player_path
        .filter(|p| !p.trim().is_empty())
        .unwrap_or(emby_player);

    let translated =
        etlp_media_server::translate_path(trimmed_file, path_pairs);
    let translated = translated.trim();
    if validate_translated_media_path(translated, windows).is_err()
        || !crate::routes::media::has_video_extension(translated)
    {
        tracing::warn!(
            file_path = ?body.file_path,
            translated = ?translated,
            "play_media_file: rejected invalid or non-video translated file_path"
        );
        return Err(StatusCode::BAD_REQUEST);
    }

    let resolved_player =
        etlp_player::resolve_player_executable(configured_player.trim());
    if resolved_player.is_empty() {
        tracing::warn!("play_media_file: no configured player executable");
        return Err(StatusCode::BAD_REQUEST);
    }

    // Local files only: a URL or a missing path is not playable here and
    // must not make the configured player fetch arbitrary remote content.
    if !std::path::Path::new(translated).is_file() {
        tracing::warn!(
            file_path = ?body.file_path,
            translated = ?translated,
            "play_media_file: rejected non-existent or non-local file_path"
        );
        return Err(StatusCode::BAD_REQUEST);
    }

    Ok((resolved_player, translated.to_owned()))
}

/// `POST /playMediaFile` – open a local media file with the configured player.
///
/// Translates server paths via configured `[path_map]` rules, rejects non-video
/// extensions and leading-`-` paths, and always ignores any caller-supplied
/// `player_path` in favor of the executable configured in `state.config`.
pub async fn play_media_file(
    State(state): State<SharedState>,
    Json(body): Json<PlayMediaFileBody>,
) -> StatusCode {
    // Validate before reading config so an invalid path is a 400 even if
    // the config lock is poisoned, matching the pre-refactor order.
    if etlp_player::executable::validate_media_path(body.file_path.trim())
        .is_err()
    {
        tracing::warn!(
            file_path = ?body.file_path,
            "play_media_file: rejected invalid file_path"
        );
        return StatusCode::BAD_REQUEST;
    }
    let (dev_player_path, emby_player, path_pairs) = match state.config.read() {
        Ok(cfg) => (
            cfg.dev.player_path.clone(),
            cfg.emby.player.clone(),
            cfg.path_translation_pairs(),
        ),
        Err(e) => {
            tracing::warn!("play_media_file: config lock poisoned: {e}");
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
    };

    let (player, file) = match resolve_play_media_target(
        &body,
        dev_player_path.as_deref(),
        &emby_player,
        &path_pairs,
        cfg!(windows),
    ) {
        Ok(target) => target,
        Err(status) => return status,
    };

    if let Err(e) = open_media_file(&file, &player) {
        tracing::warn!("play_media_file: {e}");
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    StatusCode::OK
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use tower::ServiceExt as _;

    use super::{
        PlayMediaFileBody, is_executable_bundle_dir, resolve_play_media_target,
    };
    use crate::router::build_router;
    use crate::state::test_helpers::test_state;

    #[tokio::test]
    async fn miss_runtime_store_and_retrieve() {
        let (state, _dir) = test_state();
        let app = build_router(state.clone());

        // Store
        let req = Request::builder()
            .method(Method::GET)
            .uri(
                "/miss_runtime_start_sec\
                 ?netloc=emby%3A8096&item_id=42&stop_sec=300",
            )
            .body(Body::empty())
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        // Retrieve – share the same Arc<AppState> so the store is visible.
        let app2 = build_router(state);
        let req2 = Request::builder()
            .method(Method::GET)
            .uri("/miss_runtime_start_sec?netloc=emby%3A8096&item_id=42")
            .body(Body::empty())
            .unwrap();
        let res2 = app2.oneshot(req2).await.unwrap();
        assert_eq!(res2.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res2.into_body(), usize::MAX)
            .await
            .unwrap();
        let val: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(val.get("start_sec"), Some(&serde_json::json!(300)));
    }

    #[tokio::test]
    async fn miss_runtime_returns_zero_for_unknown_key() {
        let (state, _dir) = test_state();
        let app = build_router(state);
        let req = Request::builder()
            .method(Method::GET)
            .uri("/miss_runtime_start_sec?netloc=x&item_id=999")
            .body(Body::empty())
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let val: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(val.get("start_sec"), Some(&serde_json::json!(0)));
    }

    #[tokio::test]
    async fn trakt_auth_no_code_returns_200() {
        let (state, _dir) = test_state();
        let app = build_router(state);
        let req = Request::builder()
            .method(Method::GET)
            .uri("/trakt_auth")
            .body(Body::empty())
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn trakt_auth_pkce_valid_state_exchanges_and_rejects_replay() {
        use wiremock::matchers::{body_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(body_json(serde_json::json!({
                "code": "good_code",
                "client_id": "pkce_cid",
                "redirect_uri": "http://localhost:58000/trakt_auth",
                "grant_type": "authorization_code",
                "code_verifier": "verifier_xyz",
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "access_token": "tok_pkce",
                    "token_type": "Bearer",
                    "expires_in": 86_400,
                    "refresh_token": "ref_pkce",
                    "created_at": 1_700_000_000,
                }),
            ))
            .expect(1)
            .mount(&mock_server)
            .await;

        let (state, _dir) = test_state();
        {
            let mut cfg = state.config.write().unwrap();
            cfg.trakt.client_id = "pkce_cid".into();
            cfg.trakt.client_secret.clear();
        }
        state.register_trakt_pkce(
            "state_once",
            "verifier_xyz",
            "http://localhost:58000/trakt_auth",
        );

        let (status, body) = super::trakt_auth_with_base_url(
            state.clone(),
            super::TraktAuthQuery {
                code: Some("good_code".into()),
                state: Some("state_once".into()),
            },
            &mock_server.uri(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "Kiseki: trakt auth success");

        let token_path =
            state.working_dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        assert!(token_path.exists());
        let saved = std::fs::read_to_string(&token_path).unwrap();
        assert!(saved.contains("tok_pkce"));

        // Replay of the exact same state must fail closed without calling /oauth/token.
        let (status2, body2) = super::trakt_auth_with_base_url(
            state,
            super::TraktAuthQuery {
                code: Some("good_code".into()),
                state: Some("state_once".into()),
            },
            &mock_server.uri(),
        )
        .await;
        assert_eq!(status2, StatusCode::OK);
        assert!(body2.contains("invalid or expired state"));
    }

    #[tokio::test]
    async fn trakt_auth_rejects_unknown_or_missing_state_without_secret() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock_server)
            .await;

        let (state, _dir) = test_state();
        {
            let mut cfg = state.config.write().unwrap();
            cfg.trakt.client_id = "pkce_cid".into();
            cfg.trakt.client_secret = "   ".into();
        }

        // Unknown state
        let (_, body1) = super::trakt_auth_with_base_url(
            state.clone(),
            super::TraktAuthQuery {
                code: Some("c1".into()),
                state: Some("unknown".into()),
            },
            &mock_server.uri(),
        )
        .await;
        assert!(body1.contains("invalid or expired state"));

        // Empty state string
        let (_, body2) = super::trakt_auth_with_base_url(
            state.clone(),
            super::TraktAuthQuery {
                code: Some("c1".into()),
                state: Some(String::new()),
            },
            &mock_server.uri(),
        )
        .await;
        assert!(body2.contains("invalid or expired state"));

        // Missing state with empty client_secret
        let (_, body3) = super::trakt_auth_with_base_url(
            state.clone(),
            super::TraktAuthQuery {
                code: Some("c1".into()),
                state: None,
            },
            &mock_server.uri(),
        )
        .await;
        assert!(body3.contains("missing state"));

        let token_path =
            state.working_dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        assert!(!token_path.exists());
    }

    #[tokio::test]
    async fn trakt_auth_rejects_missing_state_even_with_secret() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // CSRF: a state-less callback must never exchange, even when a
        // client_secret is configured — otherwise any web page could
        // inject an attacker code via <img src="http://localhost:…/
        // trakt_auth?code=…"> and overwrite the saved token.
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock_server)
            .await;

        let (state, _dir) = test_state();
        {
            let mut cfg = state.config.write().unwrap();
            cfg.trakt.client_id = "legacy_cid".into();
            cfg.trakt.client_secret = "legacy_csec".into();
        }

        let (status, body) = super::trakt_auth_with_base_url(
            state.clone(),
            super::TraktAuthQuery {
                code: Some("attacker_code".into()),
                state: None,
            },
            &mock_server.uri(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("missing state"));
        let token_path =
            state.working_dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        assert!(!token_path.exists());
    }

    #[tokio::test]
    async fn health_check_returns_200() {
        let (state, _dir) = test_state();
        let app = build_router(state);
        let req = Request::builder()
            .method(Method::GET)
            .uri("/")
            .body(Body::empty())
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn open_folder_returns_200() {
        let (state, dir) = test_state();
        let app = build_router(state);
        let body =
            serde_json::json!({"file_path": dir.path().to_string_lossy()});
        let req = Request::builder()
            .method(Method::POST)
            .uri("/openFolder")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn open_folder_rejects_executable_bundle_directories() {
        let (state, dir) = test_state();
        let fake_app = dir.path().join("Payload.app");
        std::fs::create_dir_all(&fake_app).unwrap();
        let app = build_router(state);
        let body = serde_json::json!({
            "file_path": fake_app.to_string_lossy()
        });
        let req = Request::builder()
            .method(Method::POST)
            .uri("/openFolder")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        // Bundle rejection is macOS-only; elsewhere `.app` is an
        // ordinary directory name.
        let expected = if cfg!(target_os = "macos") {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::OK
        };
        assert_eq!(res.status(), expected);
    }

    #[tokio::test]
    async fn open_folder_rejects_nonexistent_and_urls() {
        for bad in [
            "",
            "https://evil.example/payload",
            "/nonexistent-etlp-dir-123456/evil.exe",
        ] {
            let (state, _dir) = test_state();
            let app = build_router(state);
            let body = serde_json::json!({"file_path": bad});
            let req = Request::builder()
                .method(Method::POST)
                .uri("/openFolder")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap();
            let res = app.oneshot(req).await.unwrap();
            assert_eq!(
                res.status(),
                StatusCode::BAD_REQUEST,
                "expected 400 for {bad:?}"
            );
        }
    }

    #[tokio::test]
    async fn play_media_file_returns_200() {
        let (state, dir) = test_state();
        let movie = dir.path().join("test.mkv");
        std::fs::write(&movie, b"").unwrap();
        let app = build_router(state);
        let body = serde_json::json!({
            "file_path": movie.to_string_lossy(),
            "player_path": "powershell.exe"
        });
        let req = Request::builder()
            .method(Method::POST)
            .uri("/playMediaFile")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn open_folder_accepts_full_path_alias_and_translates_path() {
        let (state, dir) = test_state();
        let movie_dir = dir.path().join("movie");
        std::fs::create_dir_all(&movie_dir).unwrap();
        std::fs::write(movie_dir.join("ep1.mkv"), b"").unwrap();
        state.config.write().unwrap().path_map.push(
            etlp_config::PathMapEntry {
                src: "/srv/media".to_owned(),
                dst: dir.path().to_string_lossy().into_owned(),
            },
        );

        let app = build_router(state);
        let body = serde_json::json!({
            "full_path": "/srv/media/movie/ep1.mkv"
        });
        let req = Request::builder()
            .method(Method::POST)
            .uri("/openFolder")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn play_media_file_translates_path_and_revalidates_after_mapping() {
        let (state, _dir) = test_state();
        state.config.write().unwrap().path_map.push(
            etlp_config::PathMapEntry {
                src: "/srv/media".to_owned(),
                dst: "-injected".to_owned(),
            },
        );
        let app = build_router(state);
        let body = serde_json::json!({
            "file_path": "/srv/media/movie.mkv"
        });
        let req = Request::builder()
            .method(Method::POST)
            .uri("/playMediaFile")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn play_media_file_rejects_non_video_and_leading_dash_paths() {
        for bad_path in [
            "",
            "/tmp/evil.exe",
            "/tmp/evil.ps1",
            "/tmp/notes.txt",
            "https://evil.example/x.mkv",
            "/tmp/nonexistent-etlp-test.mkv",
            "mkv",
            "--script=/tmp/evil.mkv",
            ":foo.mkv",
        ] {
            let (state, _dir) = test_state();
            let app = build_router(state);
            let body = serde_json::json!({
                "file_path": bad_path,
                "player_path": "calc.exe"
            });
            let req = Request::builder()
                .method(Method::POST)
                .uri("/playMediaFile")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap();
            let res = app.oneshot(req).await.unwrap();
            assert_eq!(
                res.status(),
                StatusCode::BAD_REQUEST,
                "expected 400 for {bad_path:?}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn open_folder_rejects_symlink_to_executable_bundle() {
        let (state, dir) = test_state();
        let fake_app = dir.path().join("Payload.app");
        std::fs::create_dir_all(&fake_app).unwrap();
        let link = dir.path().join("innocuous");
        std::os::unix::fs::symlink(&fake_app, &link).unwrap();
        let app = build_router(state);
        let body = serde_json::json!({
            "file_path": link.to_string_lossy()
        });
        let req = Request::builder()
            .method(Method::POST)
            .uri("/openFolder")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        let expected = if cfg!(target_os = "macos") {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::OK
        };
        assert_eq!(res.status(), expected);
    }

    #[test]
    fn executable_bundle_dir_requires_macos_directory() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("Payload.app");
        std::fs::create_dir_all(&app_dir).unwrap();
        assert!(is_executable_bundle_dir(&app_dir, true));
        assert!(!is_executable_bundle_dir(&app_dir, false));
        // A regular file with a bundle extension is not a bundle dir,
        // so its parent folder can still be opened.
        let pkg_file = dir.path().join("installer.pkg");
        std::fs::write(&pkg_file, b"").unwrap();
        assert!(!is_executable_bundle_dir(&pkg_file, true));
    }

    #[test]
    fn resolve_play_media_target_ignores_caller_player_path() {
        let dir = tempfile::tempdir().unwrap();
        let movie = dir.path().join("ep1.mkv");
        std::fs::write(&movie, b"").unwrap();
        let body = PlayMediaFileBody {
            file_path: movie.to_string_lossy().into_owned(),
            player_path: "powershell.exe".to_owned(),
        };
        let (player, file) =
            resolve_play_media_target(&body, None, "/usr/bin/mpv", &[], false)
                .expect("target resolves");
        assert_eq!(player, "/usr/bin/mpv");
        assert_eq!(file, movie.to_string_lossy());
        // Dev override wins over emby.player; caller path still ignored.
        let (player, _) = resolve_play_media_target(
            &body,
            Some("/opt/custom-player"),
            "/usr/bin/mpv",
            &[],
            false,
        )
        .expect("target resolves");
        assert_eq!(player, "/opt/custom-player");
        // No configured player at all is a 400, never the caller's exe.
        assert_eq!(
            resolve_play_media_target(&body, Some("  "), "", &[], false),
            Err(StatusCode::BAD_REQUEST)
        );
    }

    #[test]
    fn resolve_play_media_target_windows_translates_linux_source_path() {
        // Regression: on Windows a `/mnt/...` or `/srv/...` source path
        // must reach path_map translation instead of being rejected as a
        // `/xxx` player option before translation.
        let dir = tempfile::tempdir().unwrap();
        let movie = dir.path().join("ep1.mkv");
        std::fs::write(&movie, b"").unwrap();
        let body = PlayMediaFileBody {
            file_path: "/srv/media/ep1.mkv".to_owned(),
            player_path: String::new(),
        };
        // Destination must pass Windows validation on any host: on POSIX
        // runners a UNC-form `//tmp/...` does, and still resolves to the
        // temp file; on Windows the plain `C:\...` tempdir path does.
        let dst = if cfg!(windows) {
            dir.path().to_string_lossy().into_owned()
        } else {
            format!("/{}", dir.path().to_string_lossy())
        };
        let pairs = vec![("/srv/media".to_owned(), dst.clone())];
        let (player, file) =
            resolve_play_media_target(&body, None, "mpv.exe", &pairs, true)
                .expect("linux source path translates on windows");
        assert_eq!(player, "mpv.exe");
        assert_eq!(file, format!("{dst}/ep1.mkv"));
        // Without a mapping, the untranslated `/srv/...` path is still
        // rejected on Windows as an option form.
        assert_eq!(
            resolve_play_media_target(&body, None, "mpv.exe", &[], true),
            Err(StatusCode::BAD_REQUEST)
        );
    }
}
