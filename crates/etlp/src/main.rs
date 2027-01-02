//! Binary entry point for `kiseki`.
//!
//! Startup sequence:
//! 1. Parse CLI args.
//! 2. If a subcommand is given, run it and exit.
//! 3. Load configuration.
//! 4. Init logging (level and masking from config).
//! 5. Build `AppState`.
//! 6. Optionally kill previous player instances.
//! 7. Start background loops and serve the axum HTTP server.

mod cli;

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser as _;
use tokio::net::TcpListener;
use tower::Layer as _;
use tower_http::normalize_path::NormalizePathLayer;
use tracing::{info, warn};

use etlp_config::{CONFIG_FILE_NAME, Config, ConfigError};
use etlp_download::{
    DEFAULT_MAX_CONCURRENT, DEFAULT_MAX_PER_DOMAIN, DownloadManager,
};
use etlp_logging::{LogRotation, Masker, init as init_logging};
use etlp_net::HttpClientBuilder;
use etlp_server::router::{
    MIN_HTTP_SERVER_TOKEN_LEN, http_server_token_acceptable, is_loopback_ip,
};
use etlp_server::{AppState, build_router_for_bind, platform};

use cli::{Cli, Commands};

#[tokio::main]
async fn main() {
    let mut cli = Cli::parse();

    // Losslessly migrate legacy non-portable `etlp` config/data directories
    // into `kiseki` before any directory creation, config load, or log open.
    platform::migrate_legacy_etlp_dirs();

    // Data directory priority: --data-dir flag > XDG / platform default > cwd.
    let data_dir = cli
        .data_dir
        .clone()
        .or_else(platform::data_dir)
        .unwrap_or_else(|| PathBuf::from("."));

    if let Some(cmd) = cli.command.take() {
        // Subcommands honour the same explicit --config-file /
        // --config-dir / --data-dir as server startup; ignoring
        // them here ran trakt-auth/bgm-mark against the default
        // config (or none, connecting directly) and wrote the
        // Trakt token to the default data dir.
        let ctx = subcommand_context(&cli, &data_dir, platform::config_dir());
        if let Err(e) = run_command(cmd, &ctx).await {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }

    // Resolve the config file, searching XDG dirs and generating a default only
    // when no config exists yet.
    let config_path = match resolve_config(&cli) {
        Ok(path) => path,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    };
    let config = match Config::load_file(&config_path) {
        Ok(c) => c,
        Err(e) => {
            let _ = init_logging(
                Masker::new(true),
                "info",
                None,
                LogRotation::default(),
            );
            eprintln!("failed to load config {}: {e}", config_path.display());
            std::process::exit(1);
        }
    };

    // Fail closed on an illegal enabled proxy before logging,
    // kill-process cleanup, or client construction: starting
    // anyway would silently connect directly (see
    // `ensure_adoptable_config`).
    if let Err(e) = ensure_adoptable_config(&config) {
        eprintln!(
            "refusing to start with config {}: {e}",
            config_path.display()
        );
        std::process::exit(1);
    }

    // `dev.mix_log = false` disables log masking; absent keeps the default true.
    let mix_log = config.dev.mix_log;
    let log_level = config.dev.log_level.clone();
    // Relocate any legacy flat-layout files into the log/ and cache/ dirs.
    let _ = std::fs::create_dir_all(&data_dir);
    platform::migrate_layout(&data_dir);
    let log_dir = platform::log_dir_in(&data_dir);
    let _ = std::fs::create_dir_all(&log_dir);
    // Use the configured log file, or default to log/kiseki.log.
    let log_file = config
        .dev
        .log_file
        .clone()
        .or_else(|| Some(log_dir.join("kiseki.log")));

    let rotation = LogRotation::from_mb(
        config.dev.log_max_size_mb,
        config.dev.log_max_files,
    );
    let masker = Masker::new(mix_log);
    // Redact the configured Bangumi / Trakt account names from on-disk logs
    // when masking is on, so a shared log never carries the user's identity —
    // whether it surfaces as a `user=` field, a `user_name=` field, or a
    // `users/<name>/…` URL path in a logged curl line.
    masker.add_user(&config.bangumi.username);
    masker.add_user(&config.trakt.user_name);
    let _ = init_logging(masker, &log_level, log_file.as_deref(), rotation);

    info!(
        "kiseki {} starting (config={})",
        env!("CARGO_PKG_VERSION"),
        config.path().display(),
    );

    if config.dev.kill_process_at_start {
        platform::kill::kill_player_processes();
    }

    let cert_verify = !config.dev.skip_certificate_verify;
    let http_client = match HttpClientBuilder::new()
        .proxy_http(config.dev.proxy_http.clone())
        .proxy_https(config.dev.proxy_https.clone())
        .proxy_enabled(config.dev.proxy_enabled)
        .cert_verify(cert_verify)
        .user_agent(None)
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("failed to build http client: {e}");
            std::process::exit(1);
        }
    };

    let cache_path = config
        .gui
        .server_cache_path
        .clone()
        .unwrap_or_else(|| data_dir.join("cache"));
    let speed_limit: u64 = config.gui.speed_limit_mb * 1024 * 1024;

    let dl_client = match etlp_net::build_media_download_client(
        config.dev.proxy_http.clone(),
        config.dev.proxy_https.clone(),
        config.dev.proxy_enabled,
        cert_verify,
    ) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("failed to build download client: {e}");
            std::process::exit(1);
        }
    };
    let dl_manager = DownloadManager::new(
        cache_path,
        speed_limit,
        DEFAULT_MAX_CONCURRENT,
        DEFAULT_MAX_PER_DOMAIN,
        dl_client,
    );
    dl_manager.start_update_db_loop(30);

    let port = resolve_port(&cli, &config);
    let http_token = config.dev.http_server_token.clone();
    // Fail closed before binding: a non-loopback bind guarded by a
    // short token would look protected while being trivially
    // guessable, so refuse to start until it is lengthened/removed.
    if let Err(e) = check_bind_token(cli.host, http_token.as_deref()) {
        warn!("{e}");
        eprintln!("error: {e}");
        std::process::exit(1);
    }
    let state =
        Arc::new(AppState::new(config, dl_manager, http_client, data_dir));

    // Recover orphaned player sessions exactly once per process, after the
    // shared state exists and before serving requests.
    let recover_state = state.clone();
    tokio::spawn(async move {
        etlp_server::routes::play::recover_active_sessions(recover_state).await;
    });

    // `cli.host` is a parsed IP literal (clap rejects anything else),
    // so there is no silent fallback to loopback here.
    let addr = SocketAddr::new(cli.host, port);

    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("failed to bind {addr}: {e}");
            std::process::exit(1);
        }
    };

    if is_loopback_ip(addr.ip()) {
        if http_token.as_deref().is_some_and(|t| !t.trim().is_empty()) {
            // The token does not guard loopback peers — including a
            // reverse proxy/tunnel forwarding from loopback, whose
            // clients would all inherit full local trust unchecked.
            warn!(
                "binding loopback {addr} with dev.http_server_token set: \
                 the token only guards /send_media_file here; loopback \
                 peers (including any reverse proxy/tunnel forwarding \
                 to this port) are trusted without it — do not expose \
                 this port through a proxy/tunnel unless the proxy \
                 authenticates every client itself"
            );
        }
    } else if http_server_token_acceptable(http_token.as_deref()) {
        warn!(
            "binding non-loopback {addr} over plain HTTP: remote peers \
             must present dev.http_server_token (Authorization: Bearer \
             or ?token=) for every route except the health probe; the \
             token and payloads cross the network unencrypted, so use \
             this only on a trusted LAN/VPN"
        );
    } else {
        warn!(
            "binding non-loopback {addr} without dev.http_server_token: \
             remote peers will be rejected (health probe excepted); \
             set dev.http_server_token (at least \
             {MIN_HTTP_SERVER_TOKEN_LEN} characters, ideally a long \
             random value) to allow authenticated remote access over \
             plain HTTP on a trusted LAN/VPN"
        );
    }
    info!("serving at http://{addr}");

    let router = build_router_for_bind(state, addr.ip());
    // NormalizePathLayer must wrap the entire Router as the outermost service
    // so it strips trailing slashes BEFORE axum's routing logic runs.
    // Router::layer() only wraps matched route handlers, so it cannot affect
    // routing decisions; this external wrapping is the correct placement.
    let app = NormalizePathLayer::trim_trailing_slash().layer(router);
    if let Err(e) = axum::serve(
        listener,
        axum::ServiceExt::<axum::http::Request<axum::body::Body>>::into_make_service_with_connect_info::<std::net::SocketAddr>(app),
    ).await {
        eprintln!("server error: {e}");
        std::process::exit(1);
    }
}

/// Refuse a non-loopback bind whose configured token is present but
/// too short to guard remote access. No token at all is allowed (the
/// guard then rejects every remote peer), as is any token on a
/// loopback bind (it only guards `/send_media_file` there).
fn check_bind_token(
    bind_ip: IpAddr,
    token: Option<&str>,
) -> Result<(), String> {
    let configured = token.is_some_and(|t| !t.trim().is_empty());
    if !is_loopback_ip(bind_ip)
        && configured
        && !http_server_token_acceptable(token)
    {
        return Err(format!(
            "refusing to bind non-loopback {bind_ip}: \
             dev.http_server_token is shorter than \
             {MIN_HTTP_SERVER_TOKEN_LEN} characters; set a long random \
             token (or remove it to reject all remote peers)"
        ));
    }
    Ok(())
}

/// Fail closed before adopting `config` for any network traffic:
/// an illegal *enabled* proxy (hand-edited; the GUI write paths
/// reject it, but `Config::load_*` stays permissive so the GUI can
/// repair it) would otherwise make every client silently connect
/// directly instead of through the proxy the user enabled. A
/// disabled proxy's retained addresses are inert.
fn ensure_adoptable_config(config: &Config) -> Result<(), String> {
    etlp_config::validate_enabled_proxy_config(config).map_err(|e| {
        format!(
            "{e}; fix dev.proxy_http/dev.proxy_https or set \
             dev.proxy_enabled = false"
        )
    })
}

/// Locate the config file, searching XDG dirs and generating a default only
/// when the selected directory has no config yet. Parse/IO errors surface via
/// the subsequent load instead of being overwritten or silently ignored.
fn resolve_config(cli: &Cli) -> Result<PathBuf, String> {
    // Explicit --config-file / --config-dir flags take priority.
    if let Some(file) = &cli.config_file {
        return Ok(file.clone());
    }
    if let Some(dir) = &cli.config_dir {
        return resolve_config_in_dir(dir);
    }

    // Search XDG / platform config dir.
    if let Some(cfg_dir) = platform::config_dir() {
        return resolve_config_in_dir(&cfg_dir);
    }

    // Last resort: current directory.
    Ok(PathBuf::from(CONFIG_FILE_NAME))
}

/// Resolve `config.toml` inside `dir`, creating a default only when absent.
///
/// Existing files that fail to read or parse are returned as their path so the
/// caller's load reports the real error without touching the original file.
fn resolve_config_in_dir(dir: &std::path::Path) -> Result<PathBuf, String> {
    match Config::load_from_dir(dir) {
        Ok(c) => Ok(c.path().to_path_buf()),
        Err(ConfigError::NotFound(_)) => {
            let default = dir.join(CONFIG_FILE_NAME);
            Config::write_default(&default).map_err(|e| {
                format!(
                    "could not write default config {}: {e}",
                    default.display()
                )
            })?;
            eprintln!(
                "no config found; created default at {}",
                default.display()
            );
            Ok(default)
        }
        Err(_) => Ok(dir.join(CONFIG_FILE_NAME)),
    }
}

/// Resolve the listen port: explicit `--port` wins, otherwise the configured
/// `[server].listen_port` (already clamped to a valid `u16` range at load).
fn resolve_port(cli: &Cli, config: &Config) -> u16 {
    cli.port.unwrap_or_else(|| {
        u16::try_from(config.server.listen_port).unwrap_or(58_000)
    })
}

/// Where a network subcommand reads its config from.
///
/// An explicit `--config-file` names the one file that must
/// load; an explicit `--config-dir` is the sole search
/// directory. Only with neither flag does the default search
/// (platform config dir, then the working directory) apply.
/// Falling through from an explicit source to a default one
/// would silently adopt — or, when the default is missing,
/// drop — proxy settings the user never pointed at.
#[derive(Debug, PartialEq, Eq)]
enum SubcommandConfigSource {
    ExplicitFile(PathBuf),
    ExplicitDir(PathBuf),
    SearchDirs(Vec<PathBuf>),
}

/// Resolved paths shared by every subcommand: its config
/// source and the data directory (Trakt token home), resolved
/// exactly as for server startup so a token written by
/// `trakt-auth` is the one the server later reads.
#[derive(Debug, PartialEq, Eq)]
struct SubcommandContext {
    config: SubcommandConfigSource,
    data_dir: PathBuf,
}

fn subcommand_context(
    cli: &Cli,
    data_dir: &std::path::Path,
    platform_config_dir: Option<PathBuf>,
) -> SubcommandContext {
    let config = if let Some(file) = &cli.config_file {
        SubcommandConfigSource::ExplicitFile(file.clone())
    } else if let Some(dir) = &cli.config_dir {
        SubcommandConfigSource::ExplicitDir(dir.clone())
    } else {
        // Default search, identical for both subcommands:
        // platform config dir first, then the working
        // directory (bgm-mark previously skipped the latter,
        // so a proxy config sitting in the cwd was ignored
        // and the sync connected directly).
        let mut dirs =
            vec![platform_config_dir.unwrap_or_else(|| PathBuf::from("."))];
        let cwd = PathBuf::from(".");
        if !dirs.contains(&cwd) {
            dirs.push(cwd);
        }
        SubcommandConfigSource::SearchDirs(dirs)
    };
    SubcommandContext {
        config,
        data_dir: data_dir.to_path_buf(),
    }
}

async fn run_command(
    cmd: Commands,
    ctx: &SubcommandContext,
) -> Result<(), Box<dyn std::error::Error>> {
    match cmd {
        Commands::TraktAuth => run_trakt_auth(ctx).await,
        Commands::BgmMarkPlayed {
            subject_id,
            ep,
            token,
        } => run_bgm_mark_played(ctx, subject_id, ep, token).await,
    }
}

/// Wrap a Device Flow failure with PKCE guidance when the app has no
/// client secret: Trakt may reject secret-less apps at either the
/// device-code request or the token poll, and both should point the
/// user at the GUI PKCE authorization instead of a raw API error.
fn trakt_device_flow_error<E: std::error::Error + 'static>(
    e: E,
    client_secret: &str,
) -> Box<dyn std::error::Error> {
    if client_secret.is_empty() {
        format!(
            "Trakt Device Flow failed without client_secret ({e}). \
             For new PKCE-only Trakt apps without a client secret, please \
             authorize via the GUI (Trakt settings -> Refresh authorization) \
             while the local service is running."
        )
        .into()
    } else {
        Box::new(e)
    }
}

/// Run one Device Flow step, wrapping a failure with the PKCE
/// guidance when the app has no client secret. Both steps
/// (device-code request and token poll) route through here so
/// neither can regress to a raw API error; the wiring is pinned by
/// `device_flow_both_steps_route_through_wrapper` below.
async fn device_flow_step<T, E: std::error::Error + 'static>(
    step: impl std::future::Future<Output = Result<T, E>>,
    client_secret: &str,
) -> Result<T, Box<dyn std::error::Error>> {
    step.await
        .map_err(|e| trakt_device_flow_error(e, client_secret))
}

/// Load the config for a network subcommand from `source`,
/// with the same three-state distinction as the GUI's
/// `EarlyConfig`: loaded, genuinely missing everywhere
/// (`Ok(None)` — env/flag-supplied credentials may still run),
/// or present but unloadable. The last must fail closed:
/// collapsing it into "missing" (the old `.ok()`) silently ran
/// with a default direct connection, bypassing whatever proxy
/// the unloadable config had enabled, and falling through to a
/// later search directory would do the same. Only a genuinely
/// missing config continues the search: `NotFound` alone is not
/// proof of absence, because `load_from_dir` also classifies a
/// dangling `config.toml` symlink as missing (right for
/// fresh-install materialisation, which seeds the target) —
/// in the default search that silently fell through to a later
/// directory's config, or to none, dropping the intended
/// proxy exactly like the explicit-dir case below. The
/// `NotFound` arm therefore re-checks for a link at the path
/// ([`ensure_config_genuinely_absent`]) before continuing.
///
/// An explicit `--config-file` is stricter, mirroring server
/// startup: the named file must exist and load. A missing
/// explicit file is a path mistake, not "no config anywhere",
/// and running on env credentials instead would connect
/// directly past whatever proxy the intended file held. An
/// explicit `--config-dir` that exists but holds no config
/// stays `Ok(None)`, mirroring the server materialising a
/// proxy-free default there; an explicit dir that does not
/// exist (or is a dangling symlink / not a directory, or
/// holds a dangling `config.toml` symlink) is a path mistake
/// like a missing explicit file and fails closed — silently
/// treating it as "no config" would connect directly past
/// whatever proxy the intended directory held.
fn load_subcommand_config(
    source: &SubcommandConfigSource,
) -> Result<Option<Config>, String> {
    let dirs = match source {
        SubcommandConfigSource::ExplicitFile(file) => {
            return Config::load_file(file).map(Some).map_err(|e| {
                format!(
                    "refusing to run: {e}; fix the --config-file \
                     path (or remove the flag) instead of connecting \
                     directly without its proxy settings"
                )
            });
        }
        SubcommandConfigSource::ExplicitDir(dir) => {
            return load_explicit_config_dir(dir);
        }
        SubcommandConfigSource::SearchDirs(dirs) => dirs,
    };
    for dir in dirs {
        match Config::load_from_dir(dir) {
            Ok(config) => return Ok(Some(config)),
            Err(ConfigError::NotFound(_)) => {
                ensure_config_genuinely_absent(dir, |detail| {
                    format!(
                        "refusing to run: {detail}; fix the config \
                         (or remove it) instead of connecting \
                         directly without its proxy settings"
                    )
                })?;
            }
            Err(e) => {
                return Err(format!(
                    "refusing to run: {e}; fix the config (or remove \
                     it) instead of connecting directly without its \
                     proxy settings"
                ));
            }
        }
    }
    Ok(None)
}

/// Load from an explicit `--config-dir`: the directory itself
/// must exist and be a directory (a dangling symlink fails
/// `metadata`, a regular file fails `is_dir`). Inside it, a
/// genuinely absent `config.toml` stays `Ok(None)`; a dangling
/// `config.toml` symlink is present-but-unloadable, not absent
/// (`load_from_dir` alone classifies it `Missing`, which is
/// right for fresh-install materialisation but would silently
/// drop the intended proxy here).
fn load_explicit_config_dir(
    dir: &std::path::Path,
) -> Result<Option<Config>, String> {
    let refuse = |detail: String| {
        format!(
            "refusing to run: {detail}; fix the --config-dir \
             path (or remove the flag) instead of connecting \
             directly without its proxy settings"
        )
    };
    match std::fs::metadata(dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(refuse(format!(
                "--config-dir {} is not a directory",
                dir.display()
            )));
        }
        Err(e) => {
            return Err(refuse(format!(
                "--config-dir {} cannot be used: {e}",
                dir.display()
            )));
        }
    }
    match Config::load_from_dir(dir) {
        Ok(config) => Ok(Some(config)),
        Err(ConfigError::NotFound(_)) => {
            ensure_config_genuinely_absent(dir, refuse).map(|()| None)
        }
        Err(e) => Err(format!(
            "refusing to run: {e}; fix the config (or remove \
             it) instead of connecting directly without its \
             proxy settings"
        )),
    }
}

/// After a `NotFound` load, prove the config is genuinely
/// absent rather than a dangling symlink (which `load_from_dir`
/// classifies as missing for fresh-install materialisation):
/// a link at the canonical path is present-but-unloadable and
/// must fail closed, and a path that cannot even be checked
/// must not read as absent either.
fn ensure_config_genuinely_absent(
    dir: &std::path::Path,
    refuse: impl Fn(String) -> String,
) -> Result<(), String> {
    // Shared with the GUI's `EarlyConfig`: a dangling link at
    // `config.toml`, at `dir`, or at any ancestor of `dir` is
    // present-but-unloadable, never absent — in the default
    // search a dangling directory link otherwise fell through
    // to a later directory's config (or none), dropping the
    // intended proxy exactly like a dangling file link.
    etlp_config::config_absent_without_dangling_link(dir).map_err(|path| {
        refuse(format!(
            "config path {} is a dangling symlink or cannot be checked",
            path.display()
        ))
    })
}

/// Trigger Trakt Device Flow: display the user_code and poll for the token.
async fn run_trakt_auth(
    ctx: &SubcommandContext,
) -> Result<(), Box<dyn std::error::Error>> {
    use etlp_sync::TraktApi;

    let config = load_subcommand_config(&ctx.config)?;
    // The device flow below runs through the configured proxy:
    // an illegal enabled proxy must fail closed here too, not
    // silently go direct.
    if let Some(config) = &config {
        ensure_adoptable_config(config)?;
    }

    // Client ID precedence: explicit `TRAKT_CLIENT_ID` env var for CLI usage
    // first, then the effective configured/built-in value from `[trakt]`.
    let client_id = std::env::var("TRAKT_CLIENT_ID")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            config
                .as_ref()
                .and_then(|c| c.trakt.effective_client_id())
                .map(str::to_owned)
        })
        .ok_or(
            "trakt client_id required (set TRAKT_CLIENT_ID env var, \
             [trakt].client_id in config, or use a build with the built-in \
             Kiseki Client ID)",
        )?;

    // A `client_secret` only belongs to a personal application: never forward
    // one alongside the built-in public Kiseki `Client ID`.
    let using_builtin_client_id = etlp_config::TRAKT_BUILTIN_CLIENT_ID
        .map(str::trim)
        .is_some_and(|builtin| builtin == client_id);
    let client_secret = if using_builtin_client_id {
        String::new()
    } else {
        config
            .as_ref()
            .map(|c| c.trakt.effective_client_secret().to_owned())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::var("TRAKT_CLIENT_SECRET")
                    .ok()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_default()
    };

    // Legacy `[trakt].user_name`, forwarded for backwards compatibility only:
    // history lookups target the authorized account (`users/me/...`), so an
    // empty value is perfectly valid.
    let user_name = config
        .as_ref()
        .map(|c| c.trakt.user_name.clone())
        .unwrap_or_default();

    let sync_proxy = config
        .as_ref()
        .map(|c| {
            etlp_sync::SyncProxy::new(
                c.dev.proxy_http.clone(),
                c.dev.proxy_https.clone(),
                c.dev.proxy_enabled,
            )
        })
        .unwrap_or_default();

    // The token lives in the resolved data dir (explicit
    // --data-dir included) — the same directory the server
    // reads it from. Create it up front and fail before the
    // device flow, not after authorization succeeds.
    let token_dir = &ctx.data_dir;
    std::fs::create_dir_all(token_dir).map_err(|e| {
        format!("could not create data dir {}: {e}", token_dir.display())
    })?;
    let token_path = token_dir.join(TraktApi::TOKEN_FILE_NAME);
    // Env/config-supplied ID is the user's own app; only the
    // compile-time built-in ID counts as non-custom (legacy
    // unbound tokens stay usable under the former, never the
    // latter).
    let mut api = TraktApi::new(
        &client_id,
        &client_secret,
        &user_name,
        &token_path,
        TraktApi::DEFAULT_BASE_URL,
        sync_proxy,
    )?
    .with_custom_client_id(!using_builtin_client_id);

    let code_resp =
        device_flow_step(api.request_device_code(), &client_secret).await?;
    // Server-supplied URL: only Trakt's own https hosts may be
    // printed as the place to type the code or opened; anything
    // else falls back to the default activation page.
    let verification_url =
        TraktApi::validated_verification_url(&code_resp.verification_url);
    println!(
        "Visit {} and enter code: {}",
        verification_url, code_resp.user_code
    );

    // Automatically open the verification URL in the system's default browser.
    let _ = platform::open_url(&verification_url);
    println!("Waiting for authorization in browser...");

    let token = device_flow_step(
        api.poll_device_token(
            &code_resp.device_code,
            code_resp.interval,
            code_resp.expires_in,
        ),
        &client_secret,
    )
    .await?;
    api.save_token(&token).await?;
    println!(
        "Trakt authentication successful. Token saved to {}",
        token_path.display()
    );
    Ok(())
}

/// Mark an episode as watched on bgm.tv.
async fn run_bgm_mark_played(
    ctx: &SubcommandContext,
    subject_id: u64,
    ep: u32,
    token_override: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    use etlp_sync::{
        BangumiApi, new_bgm_read_cache, sync_episode_by_bangumi_id,
    };

    let config = load_subcommand_config(&ctx.config)?;
    // Same fail-closed adoption as the server/Trakt paths; the
    // sync below also honours the configured proxy instead of
    // always connecting directly.
    if let Some(config) = &config {
        ensure_adoptable_config(config)?;
    }
    let token = token_override
        .or_else(|| {
            config
                .as_ref()
                .map(|c| c.bangumi.access_token.clone())
                .filter(|t| !t.is_empty())
        })
        .ok_or("bangumi access_token required (--token or config)")?;

    let (username, private) = config
        .as_ref()
        .map(|c| (c.bangumi.username.clone(), c.bangumi.private))
        .unwrap_or_else(|| (String::new(), true));

    let api = BangumiApi::new(
        username,
        &token,
        private,
        BangumiApi::DEFAULT_BASE_URL,
        new_bgm_read_cache(),
        config
            .as_ref()
            .map(|c| {
                etlp_sync::SyncProxy::new(
                    c.dev.proxy_http.clone(),
                    c.dev.proxy_https.clone(),
                    c.dev.proxy_enabled,
                )
            })
            .unwrap_or_default(),
    )?;
    sync_episode_by_bangumi_id(&api, subject_id, &[ep]).await?;
    println!("bgm.tv: episode {ep} of subject {subject_id} marked as watched.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn io_err(msg: &str) -> std::io::Error {
        std::io::Error::other(msg.to_owned())
    }

    fn search_source(dirs: Vec<PathBuf>) -> SubcommandConfigSource {
        SubcommandConfigSource::SearchDirs(dirs)
    }

    fn ctx_searching(dir: &std::path::Path) -> SubcommandContext {
        SubcommandContext {
            config: search_source(vec![dir.to_path_buf()]),
            data_dir: dir.to_path_buf(),
        }
    }

    #[test]
    fn adoptable_config_rejects_illegal_enabled_proxy_only() {
        let mut config = Config::with_defaults(PathBuf::from("config.toml"));
        config.dev.proxy_http =
            Some("socks5://user:secret@127.0.0.1:1080".to_owned());
        // Disabled: inert, CLI may start.
        config.dev.proxy_enabled = false;
        assert!(ensure_adoptable_config(&config).is_ok());
        // Enabled: fail closed, naming the key and the repair,
        // never echoing the credential-bearing value.
        config.dev.proxy_enabled = true;
        let err = ensure_adoptable_config(&config)
            .expect_err("illegal enabled proxy must refuse adoption");
        assert!(err.contains("dev.proxy_http"), "{err}");
        assert!(err.contains("proxy_enabled = false"), "{err}");
        assert!(!err.contains("secret"), "{err}");
        // Legal enabled proxy adopts.
        config.dev.proxy_http = Some("http://127.0.0.1:7890".to_owned());
        assert!(ensure_adoptable_config(&config).is_ok());
    }

    #[test]
    fn adoptable_check_wired_into_startup_and_subcommands() {
        // Wiring pin: server startup, trakt-auth, and bgm-mark
        // must each run the fail-closed check before adopting
        // the config (3 call sites + the definition).
        let src = include_str!("main.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap();
        assert_eq!(
            prod.matches("ensure_adoptable_config(").count(),
            4,
            "expected startup + trakt-auth + bgm-mark call sites"
        );
        assert!(prod.contains("refusing to start with config"));
    }

    #[test]
    fn subcommand_config_missing_everywhere_is_none() {
        let dir = temp_dir("subcmd-config-missing");
        let config = load_subcommand_config(&search_source(vec![dir.clone()]))
            .expect("genuinely missing config is not an error");
        assert!(config.is_none());
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn subcommand_config_invalid_aborts_instead_of_falling_through() {
        // Regression pin: a present-but-unloadable config in the
        // first search directory must not fall through to a valid
        // config later in the search (or to "missing", which ran
        // with a default direct connection bypassing the proxy).
        let broken = temp_dir("subcmd-config-broken");
        std::fs::write(broken.join("config.toml"), "[dev]\nproxy_enabled = ")
            .expect("write broken config");
        let valid = temp_dir("subcmd-config-valid");
        std::fs::write(
            valid.join("config.toml"),
            "[dev]\nproxy_enabled = true\n\
             proxy_http = \"http://127.0.0.1:7890\"\n",
        )
        .expect("write valid config");

        let err = load_subcommand_config(&search_source(vec![
            broken.clone(),
            valid.clone(),
        ]))
        .expect_err("unloadable config must fail closed");
        assert!(err.contains("refusing to run"), "{err}");
        assert!(
            err.contains(&broken.join("config.toml").display().to_string()),
            "{err}"
        );

        // Missing first, valid second: the search still proceeds
        // and adopts the found config (proxy included).
        let missing = temp_dir("subcmd-config-search-missing");
        let config = load_subcommand_config(&search_source(vec![
            missing.clone(),
            valid.clone(),
        ]))
        .expect("search past a missing config")
        .expect("valid config found");
        assert!(config.dev.proxy_enabled);
        assert_eq!(
            config.dev.proxy_http.as_deref(),
            Some("http://127.0.0.1:7890")
        );

        // Missing first, unloadable second: still fail closed,
        // never "missing everywhere".
        let err = load_subcommand_config(&search_source(vec![
            missing.clone(),
            broken.clone(),
        ]))
        .expect_err("unloadable later config must fail closed");
        assert!(err.contains("refusing to run"), "{err}");

        for dir in [broken, valid, missing] {
            std::fs::remove_dir_all(&dir).expect("cleanup");
        }
    }

    #[test]
    fn subcommand_config_non_regular_file_is_unloadable_not_missing() {
        let dir = temp_dir("subcmd-config-dir-shape");
        std::fs::create_dir(dir.join("config.toml"))
            .expect("create config.toml directory");
        let err = load_subcommand_config(&search_source(vec![dir.clone()]))
            .expect_err("directory at config path must fail closed");
        assert!(err.contains("refusing to run"), "{err}");
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[tokio::test]
    async fn subcommands_refuse_unloadable_config_before_connecting() {
        // Even with credentials supplied out-of-band (bgm --token,
        // trakt env/built-in client id), an unloadable config
        // must error out instead of connecting directly without
        // its proxy settings.
        let dir = temp_dir("subcmd-config-refuse");
        std::fs::write(dir.join("config.toml"), "[dev]\nproxy_enabled = ")
            .expect("write broken config");

        let ctx = ctx_searching(&dir);
        let err =
            run_bgm_mark_played(&ctx, 1, 1, Some("token-override".to_owned()))
                .await
                .expect_err("bgm-mark must refuse an unloadable config");
        assert!(err.to_string().contains("refusing to run"), "{err}");

        let err = run_trakt_auth(&ctx)
            .await
            .expect_err("trakt-auth must refuse an unloadable config");
        assert!(err.to_string().contains("refusing to run"), "{err}");

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn subcommand_config_load_wired_into_both_subcommands() {
        // Wiring pin: trakt-auth and bgm-mark must each load via
        // the fail-closed helper (definition + 2 call sites); a
        // bare `.ok()` collapse at either site turns this red.
        let src = include_str!("main.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap();
        assert_eq!(
            prod.matches("load_subcommand_config(").count(),
            3,
            "expected definition + trakt-auth + bgm-mark call sites"
        );
        assert!(!prod.contains("load_from_dir(dir).ok()"));
    }

    #[test]
    fn subcommand_context_honours_explicit_config_and_data_dir() {
        // Regression pin (P2-2): `kiseki --config-file X
        // trakt-auth` used to ignore X (and --data-dir for
        // the token), loading the default config or none and
        // connecting directly past X's proxy.
        let platform = PathBuf::from("/platform/config");
        let data = PathBuf::from("/resolved/data");

        let cli = Cli::try_parse_from([
            "kiseki",
            "--config-file",
            "/elsewhere/custom.toml",
            "--config-dir",
            "/elsewhere/dir",
            "--data-dir",
            "/resolved/data",
            "trakt-auth",
        ])
        .expect("parse cli");
        let ctx = subcommand_context(&cli, &data, Some(platform.clone()));
        assert_eq!(
            ctx.config,
            SubcommandConfigSource::ExplicitFile(PathBuf::from(
                "/elsewhere/custom.toml"
            )),
            "--config-file beats --config-dir, as at server startup"
        );
        assert_eq!(ctx.data_dir, data);

        // Explicit --config-dir is the sole search directory:
        // no fall-through to the platform dir or cwd.
        let cli = Cli::try_parse_from([
            "kiseki",
            "--config-dir",
            "/elsewhere/dir",
            "bgm-mark-played",
            "--subject-id",
            "1",
            "--ep",
            "1",
        ])
        .expect("parse cli");
        let ctx = subcommand_context(&cli, &data, Some(platform.clone()));
        assert_eq!(
            ctx.config,
            SubcommandConfigSource::ExplicitDir(PathBuf::from(
                "/elsewhere/dir"
            ))
        );

        // No explicit flags: platform dir, then cwd — the
        // same default search for both subcommands.
        let cli =
            Cli::try_parse_from(["kiseki", "trakt-auth"]).expect("parse cli");
        let ctx = subcommand_context(&cli, &data, Some(platform.clone()));
        assert_eq!(
            ctx.config,
            search_source(vec![platform, PathBuf::from(".")])
        );
        let ctx = subcommand_context(&cli, &data, None);
        assert_eq!(ctx.config, search_source(vec![PathBuf::from(".")]));
    }

    #[test]
    fn explicit_config_file_missing_or_unloadable_fails_closed() {
        let dir = temp_dir("subcmd-explicit-file");
        // Missing explicit file: a path mistake, never
        // "missing everywhere" env fallback.
        let missing = dir.join("nope.toml");
        let err = load_subcommand_config(
            &SubcommandConfigSource::ExplicitFile(missing),
        )
        .expect_err("missing explicit --config-file must fail closed");
        assert!(err.contains("refusing to run"), "{err}");
        assert!(err.contains("--config-file"), "{err}");

        // Present but unloadable explicit file: same.
        let broken = dir.join("broken.toml");
        std::fs::write(&broken, "[dev]\nproxy_enabled = ")
            .expect("write broken config");
        let err = load_subcommand_config(
            &SubcommandConfigSource::ExplicitFile(broken),
        )
        .expect_err("unloadable explicit --config-file must fail closed");
        assert!(err.contains("refusing to run"), "{err}");

        // A directory at the explicit path is unloadable,
        // not missing.
        let err = load_subcommand_config(
            &SubcommandConfigSource::ExplicitFile(dir.clone()),
        )
        .expect_err("directory as --config-file must fail closed");
        assert!(err.contains("refusing to run"), "{err}");

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[tokio::test]
    async fn subcommands_adopt_explicit_config_file_proxy() {
        // The explicit file's illegal enabled proxy must be
        // seen (and refused) by both subcommands even with
        // out-of-band credentials: before the fix the file
        // was never read, so both connected directly.
        let dir = temp_dir("subcmd-explicit-proxy");
        let file = dir.join("custom.toml");
        std::fs::write(
            &file,
            "[dev]\nproxy_enabled = true\n\
             proxy_http = \"socks5://127.0.0.1:1080\"\n",
        )
        .expect("write explicit config");
        let ctx = SubcommandContext {
            config: SubcommandConfigSource::ExplicitFile(file),
            data_dir: dir.join("data"),
        };

        let err =
            run_bgm_mark_played(&ctx, 1, 1, Some("token-override".to_owned()))
                .await
                .expect_err("bgm-mark must refuse the explicit illegal proxy");
        assert!(err.to_string().contains("dev.proxy_http"), "{err}");

        let err = run_trakt_auth(&ctx)
            .await
            .expect_err("trakt-auth must refuse the explicit illegal proxy");
        assert!(err.to_string().contains("dev.proxy_http"), "{err}");

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn explicit_config_dir_missing_config_stays_none() {
        // Truly missing inside an existing explicit dir keeps
        // the env/flag fallback (the server would materialise
        // a proxy-free default there) — but only that dir is
        // consulted, per the context pin above.
        let dir = temp_dir("subcmd-explicit-dir-missing");
        let config = load_subcommand_config(
            &SubcommandConfigSource::ExplicitDir(dir.clone()),
        )
        .expect("missing config in explicit dir is not an error");
        assert!(config.is_none());
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn explicit_config_dir_bad_path_fails_closed() {
        // A mistyped --config-dir must not collapse into
        // "no config anywhere" env fallback connecting
        // directly past the intended proxy — the same shape
        // already refused for --config-file.
        let dir = temp_dir("subcmd-explicit-dir-bad");

        // Nonexistent directory.
        let err = load_subcommand_config(&SubcommandConfigSource::ExplicitDir(
            dir.join("nope"),
        ))
        .expect_err("nonexistent explicit --config-dir must fail closed");
        assert!(err.contains("refusing to run"), "{err}");
        assert!(err.contains("--config-dir"), "{err}");

        // A regular file is not a directory.
        let file = dir.join("file.toml");
        std::fs::write(&file, "").expect("write file");
        let err =
            load_subcommand_config(&SubcommandConfigSource::ExplicitDir(file))
                .expect_err("file as --config-dir must fail closed");
        assert!(err.contains("refusing to run"), "{err}");

        // Present but unloadable config inside: same.
        std::fs::write(dir.join("config.toml"), "[dev]\nproxy_enabled = ")
            .expect("write broken config");
        let err = load_subcommand_config(&SubcommandConfigSource::ExplicitDir(
            dir.clone(),
        ))
        .expect_err("unloadable config in explicit dir must fail closed");
        assert!(err.contains("refusing to run"), "{err}");
        std::fs::remove_file(dir.join("config.toml")).expect("cleanup");

        // A valid config inside loads (and its proxy is seen).
        std::fs::write(
            dir.join("config.toml"),
            "[dev]\nproxy_enabled = true\n\
             proxy_http = \"http://127.0.0.1:7890\"\n",
        )
        .expect("write valid config");
        let config = load_subcommand_config(
            &SubcommandConfigSource::ExplicitDir(dir.clone()),
        )
        .expect("valid config in explicit dir loads")
        .expect("config present");
        assert!(config.dev.proxy_enabled);

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn explicit_config_dir_dangling_symlinks_fail_closed() {
        let dir = temp_dir("subcmd-explicit-dir-dangling");

        // Dangling symlink as the directory itself.
        let link = dir.join("link-dir");
        std::os::unix::fs::symlink(dir.join("gone"), &link)
            .expect("symlink dir");
        let err =
            load_subcommand_config(&SubcommandConfigSource::ExplicitDir(link))
                .expect_err("dangling --config-dir symlink must fail closed");
        assert!(err.contains("refusing to run"), "{err}");

        // Dangling config.toml symlink inside a real dir:
        // present-but-unloadable, not genuinely missing.
        std::os::unix::fs::symlink(
            dir.join("gone.toml"),
            dir.join("config.toml"),
        )
        .expect("symlink config");
        let err = load_subcommand_config(&SubcommandConfigSource::ExplicitDir(
            dir.clone(),
        ))
        .expect_err("dangling config.toml symlink must fail closed");
        assert!(err.contains("refusing to run"), "{err}");

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn default_search_dangling_config_symlink_fails_closed() {
        // The default search must not treat a dangling
        // config.toml symlink as missing: falling through to a
        // later directory's config (or to none) silently drops
        // the proxy the linked config held, exactly like the
        // explicit --config-dir case above.
        let dangling = temp_dir("subcmd-search-dangling");
        std::os::unix::fs::symlink(
            dangling.join("gone.toml"),
            dangling.join("config.toml"),
        )
        .expect("symlink config");
        let valid = temp_dir("subcmd-search-dangling-valid");
        std::fs::write(
            valid.join("config.toml"),
            "[dev]\nproxy_enabled = true\n\
             proxy_http = \"http://127.0.0.1:7890\"\n",
        )
        .expect("write valid config");

        let err = load_subcommand_config(&search_source(vec![
            dangling.clone(),
            valid.clone(),
        ]))
        .expect_err("dangling symlink must not fall through to cwd config");
        assert!(err.contains("refusing to run"), "{err}");
        assert!(err.contains("dangling symlink"), "{err}");

        // Alone in the search it is an error, never Ok(None)
        // direct-connect fallback.
        let err =
            load_subcommand_config(&search_source(vec![dangling.clone()]))
                .expect_err("dangling symlink alone must fail closed");
        assert!(err.contains("refusing to run"), "{err}");

        // A dangling config-*directory* symlink in the search
        // fails closed the same way: the joined config path
        // does not exist, so without the ancestor re-check the
        // search fell through to the valid directory (or to
        // none, connecting directly).
        let link_parent = temp_dir("subcmd-search-dangling-dir");
        let link = link_parent.join("link-dir");
        std::os::unix::fs::symlink(link_parent.join("gone"), &link)
            .expect("symlink dir");
        let err =
            load_subcommand_config(&search_source(vec![link, valid.clone()]))
                .expect_err("dangling dir symlink must not fall through");
        assert!(err.contains("refusing to run"), "{err}");
        assert!(err.contains("dangling symlink"), "{err}");

        for dir in [dangling, valid, link_parent] {
            std::fs::remove_dir_all(&dir).expect("cleanup");
        }
    }

    #[tokio::test]
    async fn subcommands_refuse_nonexistent_explicit_config_dir() {
        // Even with out-of-band credentials, a mistyped
        // --config-dir errors before any connection instead
        // of running direct without the intended proxy.
        let dir = temp_dir("subcmd-explicit-dir-refuse");
        let ctx = SubcommandContext {
            config: SubcommandConfigSource::ExplicitDir(dir.join("nope")),
            data_dir: dir.join("data"),
        };
        let err =
            run_bgm_mark_played(&ctx, 1, 1, Some("token-override".to_owned()))
                .await
                .expect_err("bgm-mark must refuse a nonexistent explicit dir");
        assert!(err.to_string().contains("refusing to run"), "{err}");
        let err = run_trakt_auth(&ctx)
            .await
            .expect_err("trakt-auth must refuse a nonexistent explicit dir");
        assert!(err.to_string().contains("refusing to run"), "{err}");
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn bind_token_check_fails_closed_only_for_short_token_remote_bind() {
        let remote: IpAddr = "0.0.0.0".parse().expect("ip");
        let loopback: IpAddr = "127.0.0.1".parse().expect("ip");
        let mapped_loopback: IpAddr = "::ffff:127.0.0.1".parse().expect("ip");
        // Short token + non-loopback bind: refuse, naming the floor
        // but never the token value.
        let err = check_bind_token(remote, Some("s3cret"))
            .expect_err("short token must be refused");
        assert!(err.contains("16"), "{err}");
        assert!(!err.contains("s3cret"), "{err}");
        // No token (remote peers rejected by the guard), an acceptable
        // token, and any token on loopback binds all start fine.
        assert!(check_bind_token(remote, None).is_ok());
        assert!(check_bind_token(remote, Some("  ")).is_ok());
        assert!(check_bind_token(remote, Some("0123456789abcdef")).is_ok());
        assert!(check_bind_token(loopback, Some("s3cret")).is_ok());
        assert!(check_bind_token(mapped_loopback, Some("s3cret")).is_ok());
    }

    #[tokio::test]
    async fn device_flow_step_empty_secret_adds_pkce_guidance() {
        // Both steps (device-code request, token poll) share this
        // wrapper; a failure at either must carry the guidance.
        let err = device_flow_step(
            async { Err::<(), _>(io_err("401 unauthorized")) },
            "",
        )
        .await
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("401 unauthorized"), "{msg}");
        assert!(msg.contains("without client_secret"), "{msg}");
        assert!(msg.contains("authorize via the GUI"), "{msg}");
    }

    #[tokio::test]
    async fn device_flow_step_with_secret_passes_error_through() {
        let err = device_flow_step(
            async { Err::<(), _>(io_err("401 unauthorized")) },
            "s3cret",
        )
        .await
        .unwrap_err();
        assert_eq!(err.to_string(), "401 unauthorized");
    }

    #[tokio::test]
    async fn device_flow_step_success_passes_value_through() {
        let v = device_flow_step(async { Ok::<_, std::io::Error>(42) }, "")
            .await
            .unwrap();
        assert_eq!(v, 42);
    }

    #[test]
    fn device_flow_both_steps_route_through_wrapper() {
        // Wiring pin (v7 review P2): removing the wrapper from either
        // step in run_trakt_auth must turn this red. Count call sites
        // in the non-test source: request + poll = 2 (the definition
        // is generic, so it does not match the call pattern).
        let src = include_str!("main.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap();
        assert_eq!(
            prod.matches("device_flow_step(").count(),
            2,
            "expected both Device Flow steps wrapped"
        );
        assert!(prod.contains("device_flow_step(api.request_device_code()"));
        assert!(prod.contains("api.poll_device_token("));
    }

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir()
            .join(format!("kiseki-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn explicit_config_file_is_returned_without_creating_it() {
        let dir = temp_dir("config-file");
        let path = dir.join("custom.toml");
        let cli = Cli::try_parse_from([
            "kiseki",
            "--config-file",
            path.to_str().expect("utf8 path"),
        ])
        .expect("parse cli");
        assert_eq!(resolve_config(&cli), Ok(path.clone()));
        assert!(!path.exists());
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn explicit_missing_config_dir_creates_default() {
        let dir = temp_dir("config-dir-missing");
        let cli = Cli::try_parse_from([
            "kiseki",
            "--config-dir",
            dir.to_str().expect("utf8 path"),
        ])
        .expect("parse cli");
        let resolved = resolve_config(&cli).expect("resolve");
        assert_eq!(resolved, dir.join("config.toml"));
        assert!(Config::load_file(&resolved).is_ok());
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn explicit_invalid_config_dir_surfaces_path_without_overwrite() {
        let dir = temp_dir("config-dir-invalid");
        let path = dir.join("config.toml");
        let original = "[emby]\nplayer = ";
        std::fs::write(&path, original).expect("write invalid config");
        let cli = Cli::try_parse_from([
            "kiseki",
            "--config-dir",
            dir.to_str().expect("utf8 path"),
        ])
        .expect("parse cli");
        let resolved = resolve_config(&cli).expect("resolve");
        assert_eq!(resolved, path);
        assert_eq!(
            std::fs::read_to_string(&path).expect("read config"),
            original
        );
        assert!(matches!(
            Config::load_file(&path),
            Err(ConfigError::Parse { .. })
        ));
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn port_prefers_explicit_cli_value_over_config() {
        let mut config = Config::with_defaults(PathBuf::from("config.toml"));
        config.server.listen_port = 58_123;
        let cli = Cli::try_parse_from(["kiseki"]).expect("parse cli");
        assert_eq!(resolve_port(&cli, &config), 58_123);

        let cli = Cli::try_parse_from(["kiseki", "--port", "1234"])
            .expect("parse cli");
        assert_eq!(resolve_port(&cli, &config), 1234);
    }
}
