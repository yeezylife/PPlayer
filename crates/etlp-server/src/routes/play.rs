//! Main ToLocalPlayer route handlers.
//!
//! `POST /embyToLocalPlayer` and `POST /plexToLocalPlayer` are the primary
//! entry points called by the Tampermonkey userscript. Both respond with
//! HTTP 200 immediately and then drive the full play chain in a spawned task.

use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::response::Json;
use serde_json::{Value, json};
use tracing::{debug, info, warn};

use etlp_core::{PlaybackData, PlayerKind};
use etlp_media_server::{
    EmbyClient, EmbyParseConfig, ListContext, PlexParseConfig,
    PlexReceivedData, ReceivedData, assemble_episodes, assemble_episodes_alt,
    looks_like_legacy_shape, parse_received_data_emby,
    parse_received_data_plex, paths_equal,
};
use etlp_metrics::{PlayMetrics, Span};
use etlp_net::NetError;
use etlp_player::{
    DanDanConfig, DanDanHandle, LaunchArgs, LoadMode, LoadOptions, MpcHandle,
    MpvHandle, PlayerHandle, PlayerManager, PotHandle, SyncEntry, VlcHandle,
    resolve_player_executable,
};

use crate::state::SharedState;

/// Monotonically increasing session counter; each `run_player_chain` call gets
/// a unique ID so concurrent sessions write to distinct M3U8 files.
static SESSION_COUNTER: AtomicUsize = AtomicUsize::new(0);

// ── Public route handlers ─────────────────────────────────────────────────────

/// `POST /embyToLocalPlayer` – Emby and Jellyfin userscript entry point.
///
/// Responds 200 immediately; parsing and player launch run in a background
/// task so the browser is not left waiting.
pub async fn emby_to_local_player(
    State(state): State<SharedState>,
    payload: Result<Json<ReceivedData>, JsonRejection>,
) -> (StatusCode, Json<Value>) {
    let Json(received) = match payload {
        Ok(j) => j,
        Err(e) => {
            warn!("POST /embyToLocalPlayer: JSON parse failed — {e}");
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": e.to_string()})),
            );
        }
    };
    info!("POST /embyToLocalPlayer received");
    if received.show_task_manager {
        info!("show_task_manager requested (GUI not available)");
        return (
            StatusCode::OK,
            Json(json!({"msg": "task manager not available"})),
        );
    }

    reload_config(&state);

    let state2 = state.clone();
    tokio::spawn(async move {
        start_emby_play(state2, received).await;
    });

    (StatusCode::OK, Json(json!({"msg": "ok"})))
}

/// `POST /plexToLocalPlayer` – Plex userscript entry point.
pub async fn plex_to_local_player(
    State(state): State<SharedState>,
    Json(received): Json<PlexReceivedData>,
) -> (StatusCode, Json<Value>) {
    info!("POST /plexToLocalPlayer received");
    reload_config(&state);

    let state2 = state.clone();
    tokio::spawn(async move {
        start_plex_play(state2, received).await;
    });

    (StatusCode::OK, Json(json!({"msg": "ok"})))
}

// ── Config reload ─────────────────────────────────────────────────────────────

fn reload_config(state: &SharedState) {
    match state.config.write() {
        Ok(mut cfg) => match cfg.reload() {
            Ok(()) => debug!("config reloaded from {}", cfg.path().display()),
            Err(e) => warn!("config reload failed: {e}"),
        },
        Err(e) => warn!("config write lock poisoned: {e}"),
    }
}

// ── Player launch config ──────────────────────────────────────────────────────

struct LaunchCfg {
    player_exe: String,
    fullscreen: bool,
    disable_audio: bool,
    http_proxy: Option<String>,
    static_ipc: Option<String>,
    dandan: DanDanConfig,
    playlist_limit: usize,
    disable_progress_report: bool,
    completion_percent: f64,
    resume_rewind_sec: i64,
    chapters_priority: etlp_core::ChaptersPriority,
}

fn read_launch_cfg(state: &SharedState) -> Option<LaunchCfg> {
    let cfg = state.config.read().ok()?;
    let player = cfg.emby.player.clone();
    let player_exe = cfg
        .dev
        .player_path
        .clone()
        .unwrap_or_else(|| player.clone());
    let fullscreen = cfg.emby.fullscreen;
    let disable_audio = cfg.emby.disable_audio;
    // mpv only supports --http-proxy; use proxy_http.
    let http_proxy = if cfg.dev.proxy_enabled {
        cfg.dev.proxy_http.clone()
    } else {
        None
    };
    let static_ipc = cfg.dev.mpv_input_ipc_server.clone();
    let dandan = DanDanConfig {
        port: cfg.dandan.port,
        api_key: cfg.dandan.api_key.clone(),
    };
    let playlist_limit = match cfg.playlist.item_limit {
        0 => usize::MAX,
        n => n as usize,
    };
    let disable_progress_report = cfg.dev.disable_progress_report;
    let completion_percent = cfg.dev.completion_percent as f64;
    let resume_rewind_sec = cfg.dev.resume_rewind_sec as i64;
    let chapters_priority = cfg.dev.chapters_priority;
    Some(LaunchCfg {
        player_exe,
        fullscreen,
        disable_audio,
        http_proxy,
        static_ipc,
        dandan,
        playlist_limit,
        disable_progress_report,
        completion_percent,
        resume_rewind_sec,
        chapters_priority,
    })
}

// ── Core play chain ───────────────────────────────────────────────────────────

/// Episode list passed into [`run_player_chain`]: either already materialized
/// (Plex or non-mpv players) or still fetching concurrently in the background
/// (Emby + mpv family).
enum PendingPlaylist {
    Ready(Vec<PlaybackData>),
    InFlight(tokio::task::JoinHandle<(Option<Vec<PlaybackData>>, u128)>),
}

impl PendingPlaylist {
    fn abort(self) {
        if let Self::InFlight(handle) = self {
            handle.abort();
        }
    }

    async fn resolve(
        self,
        fallback: &PlaybackData,
        metrics: &mut PlayMetrics,
    ) -> Vec<PlaybackData> {
        let resolved = match self {
            Self::Ready(list) => Some(list),
            Self::InFlight(handle) => match handle.await {
                Ok((list, fetch_ms)) => {
                    metrics.episode_fetch_ms = Some(fetch_ms);
                    list
                }
                Err(e) => {
                    warn!("background episode_fetch task failed: {e}");
                    None
                }
            },
        };
        match resolved {
            Some(list) if !list.is_empty() => list,
            _ => vec![fallback.clone()],
        }
    }
}

/// Windowed view of an episode list from the currently playing episode on.
struct PlaylistWindow<'a> {
    after: &'a [PlaybackData],
    windowed: &'a [PlaybackData],
}

fn episode_matches_data(ep: &PlaybackData, data: &PlaybackData) -> bool {
    ep.item_id == data.item_id
        || (!data.media_source_id.is_empty()
            && ep.media_source_id == data.media_source_id)
        || (data.index.is_some() && ep.index == data.index)
        || (!data.file_path.is_empty()
            && paths_equal(&ep.file_path, &data.file_path))
}

fn find_current_episode_index(
    episode_list: &[PlaybackData],
    data: &PlaybackData,
) -> usize {
    episode_list
        .iter()
        .position(|e| episode_matches_data(e, data))
        .unwrap_or_else(|| {
            warn!(
                item_id = %data.item_id,
                media_source_id = %data.media_source_id,
                "current episode not found; defaulting cur_idx=0"
            );
            0
        })
}

/// Window the episode list from `cur_idx` onward, up to
/// `playlist_limit` entries. Earlier episodes are never
/// included: mpv starts on a one-entry playlist, and
/// inserting earlier episodes at index 0 before the initial
/// episode has opened shifts the numeric current position
/// onto them, so a resumed E02 ends up playing E01. The
/// playlist therefore starts at the current episode; there
/// is no playlist-prev to earlier episodes.
fn compute_playlist_window<'a>(
    episode_list: &'a [PlaybackData],
    cur_idx: usize,
    playlist_limit: usize,
) -> PlaylistWindow<'a> {
    if episode_list.is_empty() {
        return PlaylistWindow {
            after: &[],
            windowed: &[],
        };
    }
    let safe_cur = cur_idx.min(episode_list.len().saturating_sub(1));
    let window_end = safe_cur
        .saturating_add(playlist_limit)
        .min(episode_list.len());
    // Fallback is empty, never the full list: the window
    // must start at the current episode (see above).
    let windowed = episode_list.get(safe_cur..window_end).unwrap_or(&[]);
    let after = windowed.get(1..).unwrap_or(&[]);
    PlaylistWindow { after, windowed }
}

fn align_current_episode_entry(
    episode_list: &mut [PlaybackData],
    cur_idx: usize,
    data: &PlaybackData,
) {
    let Some(cur_ep) = episode_list.get_mut(cur_idx) else {
        return;
    };
    let mut merged = data.clone();
    merged.order = cur_ep.order;
    merged.is_start_file = true;
    // Only backfill missing metadata when `cur_ep` actually represents the same
    // episode; when `find_current_episode_index` fell back to index 0 for an
    // unmatched item (e.g. an unindexed special), copying slot 0's sync
    // metadata would contaminate Trakt/Bangumi sync.
    if episode_matches_data(cur_ep, data) {
        if merged.index.is_none() {
            merged.index = cur_ep.index;
        }
        if merged.season_number.is_none() {
            merged.season_number = cur_ep.season_number;
        }
        if merged.premiere_date.is_none() {
            merged.premiere_date = cur_ep.premiere_date.clone();
        }
        if merged.provider_ids.is_empty() {
            merged.provider_ids = cur_ep.provider_ids.clone();
        }
        if merged.total_sec <= 0 {
            merged.total_sec = cur_ep.total_sec;
        }
        if merged.chapters.is_empty() && !cur_ep.chapters.is_empty() {
            merged.chapters = cur_ep.chapters.clone();
        }
    }
    *cur_ep = merged;
}

fn is_same_initial_path(
    cur_path: &str,
    initial_media_path: &str,
    mount_disk_mode: bool,
) -> bool {
    cur_path == initial_media_path
        || (mount_disk_mode && paths_equal(cur_path, initial_media_path))
}

fn build_m3u8_content(episodes: &[PlaybackData]) -> String {
    let mut m3u8 = String::from("#EXTM3U\n");
    for ep in episodes {
        let title = ep.media_title.replace(['\n', '\r'], " ");
        m3u8.push_str(&format!("#EXTINF:-1,{title}\n{}\n", ep.media_path));
    }
    m3u8
}

/// Write `episodes` to `m3u8_path` and inject them into a running mpv instance
/// via `loadlist`. Returns `true` when injection succeeded (or was a no-op).
async fn inject_mpv_m3u8(
    client: &etlp_player::MpvClient,
    m3u8_path: &std::path::Path,
    episodes: &[PlaybackData],
    load_args: &[Value],
) -> bool {
    if episodes.is_empty() {
        return true;
    }
    let m3u8 = build_m3u8_content(episodes);
    if let Err(e) = std::fs::write(m3u8_path, &m3u8) {
        warn!(path = %m3u8_path.display(), "M3U8 write failed ({e})");
        return false;
    }
    let mut args = Vec::with_capacity(1 + load_args.len());
    args.push(json!(m3u8_path.display().to_string()));
    args.extend(load_args.iter().cloned());
    match client.command("loadlist", &args).await {
        Ok(_) => {
            debug!(
                path = %m3u8_path.display(),
                entries = episodes.len(),
                "M3U8 playlist injected via loadlist"
            );
            true
        }
        Err(e) => {
            warn!(path = %m3u8_path.display(), "loadlist failed ({e})");
            let _ = std::fs::remove_file(m3u8_path);
            false
        }
    }
}

async fn clear_mpv_start_props(
    client: &etlp_player::MpvClient,
    clear_osd_msg: bool,
) {
    let _ = client
        .command("set_property", &[json!("options/start"), json!("none")])
        .await;
    let _ = client
        .command("set_property", &[json!("start"), json!("none")])
        .await;
    if clear_osd_msg {
        let _ = client
            .command(
                "set_property",
                &[json!("options/osd-playing-msg"), json!("")],
            )
            .await;
        let _ = client
            .command("set_property", &[json!("osd-playing-msg"), json!("")])
            .await;
    }
}

/// Spawn the player, manage the playlist, run progress loops, and write
/// stop-time back to the media server.
///
/// `active_players` must be incremented by the caller before invoking; this
/// function always decrements it before returning.
/// `session_id` is generated by the caller and used for metrics correlation
/// and per-session M3U8 file naming.
async fn run_player_chain(
    state: SharedState,
    mut data: PlaybackData,
    pending_playlist: PendingPlaylist,
    session_id: usize,
    mut metrics: PlayMetrics,
) {
    let chain_start = std::time::Instant::now();
    let mut temp_m3u8_paths: Vec<std::path::PathBuf> = Vec::new();

    let mut cfg = match read_launch_cfg(&state) {
        Some(c) => c,
        None => {
            warn!("run_player_chain: config lock poisoned");
            metrics.total_ms = Some(chain_start.elapsed().as_millis());
            metrics.report();
            state.active_players.fetch_sub(1, Ordering::Release);
            return;
        }
    };

    data.completion_percent = cfg.completion_percent;
    data.resume_rewind_sec = cfg.resume_rewind_sec;

    // A macOS `.app` is a directory; spawning it fails with "Permission denied"
    // (os error 13). Unwrap such a bundle to the executable inside it (e.g.
    // /Applications/IINA.app → …/Contents/MacOS/iina-cli) before launch.
    let resolved_exe = resolve_player_executable(&cfg.player_exe);
    if resolved_exe != cfg.player_exe {
        info!(
            from = %cfg.player_exe,
            to = %resolved_exe,
            "resolved app bundle to executable"
        );
        cfg.player_exe = resolved_exe;
    }

    let kind = PlayerKind::detect_from_path(&cfg.player_exe)
        .unwrap_or(PlayerKind::Mpv);

    // Non-mpv players keep their synchronous pre-spawn playlist resolution.
    // mpv-family players spawn immediately with the current episode so the
    // window appears without waiting for the remote season episode list.
    let (mut pre_resolved_episodes, mut deferred_playlist) =
        if kind.is_mpv_family() {
            (None, Some(pending_playlist))
        } else {
            let mut eps = pending_playlist.resolve(&data, &mut metrics).await;
            for ep in &mut eps {
                ep.completion_percent = cfg.completion_percent;
                ep.resume_rewind_sec = cfg.resume_rewind_sec;
            }
            (Some(eps), None)
        };

    let play_multiple_at_spawn = pre_resolved_episodes
        .as_ref()
        .is_some_and(|eps| eps.len() > 1);
    debug!(
        player_kind = ?kind,
        exe = %cfg.player_exe,
        mount_disk_mode = data.mount_disk_mode,
        mpv_async_playlist = kind.is_mpv_family(),
        "launching player",
    );

    // For mpv-family: write a 1-entry M3U8 locally (<1ms, zero network wait)
    // so the initial episode immediately carries an `#EXTINF` title in the
    // playlist panel instead of showing the raw stream URL while buffering.
    let (launch_media_path, launch_playlist_start) = if kind.is_mpv_family() {
        let init_path = std::env::temp_dir()
            .join(format!("etlp_playlist_{session_id}_init.m3u8"));
        let init_m3u8 = build_m3u8_content(std::slice::from_ref(&data));
        match std::fs::write(&init_path, &init_m3u8) {
            Ok(()) => {
                let path_str = init_path.display().to_string();
                temp_m3u8_paths.push(init_path);
                (path_str, Some(0))
            }
            Err(e) => {
                warn!(
                    "initial single-entry M3U8 write failed ({e}); \
                     falling back to direct media path"
                );
                (data.media_path.clone(), None)
            }
        }
    } else {
        (data.media_path.clone(), None)
    };

    // `media_path` is the resolved play URL (HTTP stream or translated local path).
    //
    // Windows + mpv: the taskbar only yields to a fullscreen window when it
    // enters fullscreen while already owning the foreground. Launching with
    // `--fullscreen=yes` makes mpv go fullscreen before we can activate it, so
    // the taskbar stays on top until some later window reconfigure (often the
    // first video frame) or never. Instead, fullscreen is requested over IPC
    // right after the window has been raised to the foreground.
    let defer_fullscreen = cfg!(target_os = "windows")
        && cfg.fullscreen
        && kind == PlayerKind::Mpv;
    let args = LaunchArgs {
        exe: cfg.player_exe.clone(),
        media_path: launch_media_path,
        media_title: data.media_title.clone(),
        start_sec: (data.start_sec > 0).then_some(data.start_sec as f64),
        sub: data.sub.clone(),
        // For mpv-family we launch directly into the current episode without
        // `--pause` and inject the season playlist via IPC `loadlist` after
        // spawn, so `--start` applies immediately on stream open.
        is_multiple_episodes: !kind.is_mpv_family() && play_multiple_at_spawn,
        mount_disk_mode: data.mount_disk_mode,
        intro: data.intro,
        fullscreen: cfg.fullscreen && !defer_fullscreen,
        disable_audio: cfg.disable_audio,
        audio_inner_index: data.audio_inner_index,
        http_proxy: cfg.http_proxy.clone(),
        static_ipc: cfg.static_ipc.clone(),
        event_handler: None,
        playlist_start: launch_playlist_start,
        mpv_log_file: kind.is_mpv_family().then(|| {
            crate::platform::log_dir_in(&state.working_dir).join("mpv.log")
        }),
    };

    let spawn_span = Span::new("player_spawn").with_session(session_id);
    let handle_result: Result<PlayerHandle, String> = match kind {
        PlayerKind::Mpv | PlayerKind::Iina => MpvHandle::spawn(args)
            .await
            .map(PlayerHandle::Mpv)
            .map_err(|e| format!("{e}")),

        PlayerKind::Vlc => VlcHandle::spawn(&args)
            .await
            .map(PlayerHandle::Vlc)
            .map_err(|e| format!("{e}")),

        PlayerKind::Mpc => MpcHandle::spawn(&args)
            .await
            .map(PlayerHandle::Mpc)
            .map_err(|e| format!("{e}")),

        PlayerKind::PotPlayer => PotHandle::spawn(&args)
            .map(PlayerHandle::Pot)
            .map_err(|e| format!("{e}")),

        PlayerKind::DandanPlay => DanDanHandle::spawn(&args, &cfg.dandan)
            .await
            .map(PlayerHandle::DanDan)
            .map_err(|e| format!("{e}")),
    };

    metrics.player_spawn_ms = Some(spawn_span.finish());
    let handle = match handle_result {
        Ok(h) => h,
        Err(e) => {
            warn!("player spawn failed ({kind:?}): {e}");
            if let Some(pending) = deferred_playlist.take() {
                pending.abort();
            }
            for path in temp_m3u8_paths {
                let _ = std::fs::remove_file(path);
            }
            metrics.total_ms = Some(chain_start.elapsed().as_millis());
            metrics.report();
            state.active_players.fetch_sub(1, Ordering::Release);
            return;
        }
    };

    // Raise the freshly launched player window to the foreground. On Windows
    // a process spawned from a background service often lands behind the
    // caller or minimised; `activate_window_by_pid` is a no-op elsewhere.
    // Deferred fullscreen (see `defer_fullscreen`) is applied only after the
    // activation attempt so the window enters fullscreen as the foreground.
    let fullscreen_client = match &handle {
        PlayerHandle::Mpv(h) if defer_fullscreen => Some(h.client.clone()),
        _ => None,
    };
    let player_pid = handle.pid();
    if player_pid.is_some() || fullscreen_client.is_some() {
        tokio::spawn(async move {
            let activated = match player_pid {
                Some(pid) => crate::platform::activate_window_by_pid(pid).await,
                None => false,
            };
            if let Some(client) = fullscreen_client {
                match client
                    .command(
                        "set_property",
                        &[json!("fullscreen"), json!(true)],
                    )
                    .await
                {
                    Ok(_) => {
                        debug!(activated, "mpv: deferred fullscreen applied")
                    }
                    Err(e) => warn!("mpv: deferred fullscreen failed: {e}"),
                }
            }
        });
    }

    let mut mgr = PlayerManager::new(handle, data.clone());
    mgr.disable_progress_report = cfg.disable_progress_report;
    mgr.chapters_priority = cfg.chapters_priority;

    // Playback-latency metric (mpv family): measure how long after the stream
    // URL is handed to mpv (spawn + IPC connected) the media is actually loaded
    // and ready to render. `time-pos` is `null` until mpv has opened the file,
    // so its first non-null read marks playback-ready. Once the initial file is
    // open, clear `options/start` and `start` so subsequent playlist entries
    // begin from 0 without losing the initial CLI `--start` seek.
    if let PlayerHandle::Mpv(ref h) = mgr.handle {
        let client = h.client.clone();
        let sid = session_id;
        let spawn_ms = metrics.player_spawn_ms;
        let chain_start_for_task = chain_start;
        let spawn_done = std::time::Instant::now();
        let resume_sec = data.start_sec;
        // CLI `--start` is skipped only for iina + mount_disk_mode (see mpv.rs).
        let needs_ipc_seek =
            resume_sec > 0 && h.is_iina && data.mount_disk_mode;
        let initial_media_path = data.media_path.clone();
        let mount_disk_mode = data.mount_disk_mode;
        // Only clear `osd-playing-msg` when the fallback launch path passed
        // `--osd-playing-msg` on the CLI; leave user `mpv.conf` intact otherwise.
        let clear_osd_msg = launch_playlist_start.is_none();
        tokio::spawn(async move {
            let deadline = spawn_done + std::time::Duration::from_secs(60);
            loop {
                if std::time::Instant::now() > deadline {
                    debug!(
                        session_id = sid,
                        "playback_started: timed out waiting for first frame"
                    );
                    clear_mpv_start_props(&client, clear_osd_msg).await;
                    break;
                }
                if let Ok(Some(cur_path)) =
                    client.command("get_property", &[json!("path")]).await
                    && let Some(p) = cur_path.as_str()
                    && !p.is_empty()
                    && !is_same_initial_path(
                        p,
                        &initial_media_path,
                        mount_disk_mode,
                    )
                {
                    debug!(
                        session_id = sid,
                        "playback_started: playlist switched before initial frame; clearing start props"
                    );
                    clear_mpv_start_props(&client, clear_osd_msg).await;
                    break;
                }
                match client.command("get_property", &[json!("time-pos")]).await
                {
                    // First non-null position → media loaded and ready.
                    Ok(Some(ref v)) if !v.is_null() => {
                        let url_to_ready_ms = spawn_done.elapsed().as_millis();
                        let click_to_play_ms =
                            chain_start_for_task.elapsed().as_millis();
                        info!(
                            session_id = sid,
                            url_to_ready_ms,
                            click_to_play_ms,
                            player_spawn_ms = ?spawn_ms,
                            "playback_started"
                        );
                        if needs_ipc_seek {
                            let still_initial = client
                                .command("get_property", &[json!("path")])
                                .await
                                .ok()
                                .flatten()
                                .and_then(|val| val.as_str().map(str::to_owned))
                                .is_none_or(|p| {
                                    p.is_empty()
                                        || is_same_initial_path(
                                            &p,
                                            &initial_media_path,
                                            mount_disk_mode,
                                        )
                                });
                            if still_initial {
                                let _ = client
                                    .command(
                                        "seek",
                                        &[json!(resume_sec), json!("absolute")],
                                    )
                                    .await;
                            }
                        }
                        clear_mpv_start_props(&client, clear_osd_msg).await;
                        break;
                    }
                    // Loaded but position not yet available — keep polling.
                    Ok(_) => {
                        tokio::time::sleep(std::time::Duration::from_millis(
                            50,
                        ))
                        .await;
                    }
                    // IPC closed (player exited before playing).
                    Err(_) => break,
                }
            }
        });
    }

    // Resolve the deferred episode list now that mpv is already spawned and
    // loading the current episode. If mpv exits while the episode fetch is
    // still in flight, abort the fetch immediately so we can collect stop times
    // and write progress without waiting on a slow HTTP timeout.
    let mut player_exited_early = false;
    let mut episode_list: Vec<PlaybackData> = if let Some(eps) =
        pre_resolved_episodes.take()
    {
        eps
    } else if let Some(pending) = deferred_playlist.take() {
        let mut eps = match (&mgr.handle, pending) {
            (PlayerHandle::Mpv(h), PendingPlaylist::InFlight(mut handle)) => {
                let probe_client = h.client.clone();
                let exit_probe = async {
                    loop {
                        tokio::time::sleep(std::time::Duration::from_millis(
                            200,
                        ))
                        .await;
                        if probe_client
                            .command("get_property", &[json!("pid")])
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                };
                tokio::select! {
                    res = &mut handle => {
                        match res {
                            Ok((Some(list), fetch_ms)) if !list.is_empty() => {
                                metrics.episode_fetch_ms = Some(fetch_ms);
                                list
                            }
                            Ok((_, fetch_ms)) => {
                                metrics.episode_fetch_ms = Some(fetch_ms);
                                vec![data.clone()]
                            }
                            Err(e) => {
                                warn!("background episode_fetch task failed: {e}");
                                vec![data.clone()]
                            }
                        }
                    }
                    () = exit_probe => {
                        handle.abort();
                        player_exited_early = true;
                        debug!(
                            session_id,
                            "mpv exited while episode_fetch was in flight; aborting fetch"
                        );
                        vec![data.clone()]
                    }
                }
            }
            (_, pending) => pending.resolve(&data, &mut metrics).await,
        };
        for ep in &mut eps {
            ep.completion_percent = cfg.completion_percent;
            ep.resume_rewind_sec = cfg.resume_rewind_sec;
        }
        eps
    } else {
        vec![data.clone()]
    };
    let play_multiple = !player_exited_early && episode_list.len() > 1;

    // For mpv / iina: inject later episodes via temporary M3U8 + IPC
    // `loadlist append` so `#EXTINF` titles and season order are
    // preserved without blocking launch. Earlier episodes are not
    // injected (see compute_playlist_window).
    let ordered_episodes: Vec<PlaybackData> = if play_multiple
        && kind.is_mpv_family()
        && let PlayerHandle::Mpv(ref h) = mgr.handle
    {
        if let Ok(Some(ver)) = h
            .client
            .command("get_property", &[json!("mpv-version")])
            .await
        {
            debug!("mpv version: {ver}");
        }

        let cur_idx = find_current_episode_index(&episode_list, &data);
        // Align the current slot with the actually launched `data` entry so
        // `mgr.playlist`, `ordered_episodes`, and `ActiveSession` match the
        // initial 1-entry M3U8 (`#EXTINF` title and `media_path`) even when the
        // season-list endpoint produced a different title or static URL (e.g.
        // remote `.strm` with `TranscodingUrl`).
        align_current_episode_entry(&mut episode_list, cur_idx, &data);
        if data.chapters.is_empty()
            && let Some(cur_ep) = episode_list.get(cur_idx)
            && !cur_ep.chapters.is_empty()
        {
            data.chapters = cur_ep.chapters.clone();
            mgr.data.chapters = cur_ep.chapters.clone();
        }
        let win =
            compute_playlist_window(&episode_list, cur_idx, cfg.playlist_limit);
        let new_fmt = h.detect_new_loadfile_format().await;

        let m3u8_span = Span::new("m3u8_write").with_session(session_id);
        let after_path = std::env::temp_dir()
            .join(format!("etlp_playlist_{session_id}_after.m3u8"));
        if !win.after.is_empty() {
            let injected_after = inject_mpv_m3u8(
                &h.client,
                &after_path,
                win.after,
                &[json!("append")],
            )
            .await;
            if injected_after {
                temp_m3u8_paths.push(after_path);
            } else {
                for ep in win.after {
                    let opts = LoadOptions {
                        media_title: Some(ep.media_title.clone()),
                        ..LoadOptions::default()
                    };
                    if let Err(e) = h
                        .loadfile(
                            &ep.media_path,
                            LoadMode::Append,
                            &opts,
                            new_fmt,
                        )
                        .await
                    {
                        warn!("playlist append {:?}: {e}", ep.media_title);
                    }
                }
            }
        }

        metrics.m3u8_write_ms = Some(m3u8_span.finish());

        if let Ok(Some(cnt)) = h
            .client
            .command("get_property", &[json!("playlist-count")])
            .await
        {
            debug!("playlist-count: {cnt} (expected {})", win.windowed.len());
        }

        win.windowed.to_vec()
    } else {
        episode_list.clone()
    };

    // For VLC: the launch URL plays the current episode; enqueue every later
    // episode through the HTTP control interface so playback continues across
    // the season. VLC advances the playlist on its own and `--play-and-exit`
    // quits after the final item. Resume (`:start-time`) stays on the current
    // episode; later episodes start from the beginning.
    if play_multiple && let PlayerHandle::Vlc(ref h) = mgr.handle {
        let cur_idx = episode_list
            .iter()
            .position(|e| {
                e.item_id == data.item_id
                    || (!data.media_source_id.is_empty()
                        && e.media_source_id == data.media_source_id)
                    || (data.index.is_some() && e.index == data.index)
                    || (!data.file_path.is_empty()
                        && paths_equal(&e.file_path, &data.file_path))
            })
            .unwrap_or_else(|| {
                warn!(
                    item_id = %data.item_id,
                    "vlc: current episode not found; enqueueing from start"
                );
                0
            });
        let after: Vec<&PlaybackData> = episode_list
            .iter()
            .skip(cur_idx + 1)
            .take(cfg.playlist_limit)
            .collect();
        debug!(after_count = after.len(), "vlc: enqueueing later episodes");
        for ep in &after {
            if let Err(e) = h.playlist_add(&ep.media_path).await {
                warn!("vlc enqueue {:?}: {e}", ep.media_title);
            }
        }
    }

    // Register all episodes for progress tracking.
    mgr.set_ordered_playlist(ordered_episodes.clone());
    if !player_exited_early && let PlayerHandle::Mpv(ref h) = mgr.handle {
        let active_session = etlp_core::ActiveSession {
            session_id,
            ipc_path: h.ipc_path.clone(),
            player_kind: kind,
            data: data.clone(),
            episode_list: episode_list.clone(),
            ordered_episodes: ordered_episodes.clone(),
            disable_progress_report: mgr.disable_progress_report,
            created_at: Some(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
            ),
        };
        state.save_active_session(active_session);
    }
    for ep in &episode_list {
        mgr.register_playlist(ep.media_title.clone(), ep.clone());
    }

    let http = state.http_client();
    if !player_exited_early {
        // Cancel channel: the feedback loop sends each outgoing episode's
        // download task-id so the receiver can cancel in-progress downloads.
        let (cancel_tx, mut cancel_rx) =
            tokio::sync::mpsc::unbounded_channel::<String>();
        let state_dl = state.clone();
        tokio::spawn(async move {
            while let Some(id) = cancel_rx.recv().await {
                state_dl.dl_manager.lock().await.cancel_only(&id).await;
            }
        });
        mgr.start_loops(http.clone(), Some(cancel_tx));
    }
    mgr.collect_stop_times().await;
    mgr.write_progress(&http).await;
    // Progress writeback is complete: schedule the continue-watching
    // refresh now instead of after the (potentially slow) Trakt/Bangumi
    // sync below, so the delay is measured from the writeback. Only
    // Emby/Jellyfin trigger the local page's continue-watching refresh;
    // Plex exits must not refresh the active local server.
    if data.server.is_emby_like() {
        crate::routes::local::notify_playback_finished(&state);
    }

    let entries = mgr.completed_entries();
    // Mirror confirmed played marks into the local selector's
    // cached detail payloads so the episode list shows the
    // played check without refetching; zero server requests.
    crate::routes::local::apply_played_marks(&state, &entries);
    sync_trakt(&state, &entries).await;
    sync_bangumi(&state, &entries).await;
    state.remove_active_session(session_id);
    for path in temp_m3u8_paths {
        let _ = std::fs::remove_file(path);
    }

    metrics.total_ms = Some(chain_start.elapsed().as_millis());
    metrics.report();
    state.active_players.fetch_sub(1, Ordering::Release);
}

/// Attempt to reconnect to orphaned player sessions that were still running when
/// the previous etlp server process exited (e.g. during an application update).
pub async fn recover_active_sessions(state: SharedState) {
    let sessions: Vec<(usize, etlp_core::ActiveSession)> = {
        let Ok(map) = state.active_sessions.lock() else {
            return;
        };
        map.iter().map(|(&k, v)| (k, v.clone())).collect()
    };

    if sessions.is_empty() {
        return;
    }

    let max_id = sessions.iter().map(|(id, _)| *id).max().unwrap_or(0);
    SESSION_COUNTER.fetch_max(max_id + 1, Ordering::Relaxed);

    for (session_id, session) in sessions {
        if !session.player_kind.is_mpv_family() {
            state.remove_active_session(session_id);
            continue;
        }

        // Check if the pipe exists and connects.
        let mut connected_client = None;
        for _ in 0..3 {
            match etlp_player::MpvClient::connect(&session.ipc_path, None).await
            {
                Ok(c) => {
                    connected_client = Some(c);
                    break;
                }
                Err(_) => {
                    tokio::time::sleep(std::time::Duration::from_millis(100))
                        .await;
                }
            }
        }

        let Some(client) = connected_client else {
            debug!(
                session_id,
                path = %session.ipc_path.display(),
                "orphaned mpv session is not reachable, pruning"
            );
            state.remove_active_session(session_id);
            continue;
        };

        // Ping mpv via IPC to confirm responsiveness
        let pid_val = client
            .command("get_property", &[serde_json::json!("pid")])
            .await;
        if pid_val.is_err() {
            debug!(
                session_id,
                path = %session.ipc_path.display(),
                "orphaned mpv session did not respond to ping, pruning"
            );
            state.remove_active_session(session_id);
            continue;
        }

        info!(
            session_id,
            title = %session.data.media_title,
            ipc_path = %session.ipc_path.display(),
            "reconnected to orphaned mpv session from previous run"
        );

        state.active_players.fetch_add(1, Ordering::Release);

        let is_iina = session.player_kind == etlp_core::PlayerKind::Iina;
        let is_mpvnet = false;
        let handle = MpvHandle::from_client(
            client,
            is_iina,
            is_mpvnet,
            session.ipc_path.clone(),
        );
        let mut mgr =
            PlayerManager::new(PlayerHandle::Mpv(handle), session.data.clone());
        mgr.disable_progress_report = session.disable_progress_report;
        if let Some(cfg) = read_launch_cfg(&state) {
            mgr.chapters_priority = cfg.chapters_priority;
        }
        mgr.set_ordered_playlist(session.ordered_episodes.clone());
        for ep in &session.episode_list {
            mgr.register_playlist(ep.media_title.clone(), ep.clone());
        }

        let is_emby_like = session.data.server.is_emby_like();
        let state_clone = state.clone();
        tokio::spawn(async move {
            let (cancel_tx, mut cancel_rx) =
                tokio::sync::mpsc::unbounded_channel::<String>();
            let state_dl = state_clone.clone();
            tokio::spawn(async move {
                while let Some(id) = cancel_rx.recv().await {
                    state_dl.dl_manager.lock().await.cancel_only(&id).await;
                }
            });

            let http = state_clone.http_client();
            mgr.start_loops(http.clone(), Some(cancel_tx));
            mgr.collect_stop_times().await;
            mgr.write_progress(&http).await;
            if is_emby_like {
                crate::routes::local::notify_playback_finished(&state_clone);
            }

            let entries = mgr.completed_entries();
            crate::routes::local::apply_played_marks(&state_clone, &entries);
            sync_trakt(&state_clone, &entries).await;
            sync_bangumi(&state_clone, &entries).await;

            state_clone.active_players.fetch_sub(1, Ordering::Release);
            state_clone.remove_active_session(session_id);
        });
    }
}

// ── Emby / Jellyfin play ──────────────────────────────────────────────────────

pub(crate) async fn start_emby_play(
    state: SharedState,
    received: ReceivedData,
) {
    let session_id = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
    debug!(
        session_id,
        mount_disk_enable = %received.mount_disk_enable,
        playlist_info_len = received.extra_data.playlist_info.len(),
        episodes_info_len = received.extra_data.episodes_info.len(),
        "emby play chain starting",
    );
    let mut metrics = PlayMetrics::new(session_id);

    let (parse_cfg, redirect_cache) = {
        let cfg = match state.config.read() {
            Ok(c) => c,
            Err(e) => {
                warn!("config read lock poisoned: {e}");
                return;
            }
        };
        // Inbound payloads without a device id fall back to the
        // local persisted id inside the parser, so the
        // stream/subtitle URLs it builds and the later progress
        // reports agree on the device.
        (
            EmbyParseConfig::from_config(&cfg, state.device_id.clone()),
            state.redirect_cache.clone(),
        )
    };
    let parse_span = Span::new("emby_parse").with_session(session_id);
    let http_client = state.http_client();
    let mut data = match parse_received_data_emby(
        &received,
        &parse_cfg,
        &http_client,
        &redirect_cache,
    )
    .await
    {
        Ok(d) => d,
        Err(e) => {
            warn!("parse_received_data_emby: {e}");
            let _ = parse_span.finish();
            return;
        }
    };
    metrics.parse_ms = Some(parse_span.finish());

    // Defensive only: the parser already falls back to the same
    // persisted id, so this fires only if that fallback is ever
    // bypassed. Keep progress reports on the known device.
    if data.device_id.is_empty() {
        data.device_id = state.device_id.clone();
    }

    state.active_players.fetch_add(1, Ordering::AcqRel);
    info!(
        session_id,
        "starting play: server={} item_id={} file={:?}",
        data.server.as_str(),
        data.item_id,
        data.file_path,
    );

    let is_mpv_family = read_launch_cfg(&state)
        .map(|cfg| {
            let exe = resolve_player_executable(&cfg.player_exe);
            PlayerKind::detect_from_path(&exe)
                .unwrap_or(PlayerKind::Mpv)
                .is_mpv_family()
        })
        .unwrap_or(true);

    let pending_playlist = if is_mpv_family {
        let state_bg = state.clone();
        let data_bg = data.clone();
        let handle = tokio::spawn(async move {
            let fetch_span =
                Span::new("episode_fetch").with_session(session_id);
            let list =
                build_emby_playlist(&state_bg, &received, &data_bg, &parse_cfg)
                    .await;
            (list, fetch_span.finish())
        });
        PendingPlaylist::InFlight(handle)
    } else {
        let fetch_span = Span::new("episode_fetch").with_session(session_id);
        let episode_list =
            build_emby_playlist(&state, &received, &data, &parse_cfg)
                .await
                .unwrap_or_else(|| vec![data.clone()]);
        metrics.episode_fetch_ms = Some(fetch_span.finish());
        PendingPlaylist::Ready(episode_list)
    };

    run_player_chain(
        state.clone(),
        data,
        pending_playlist,
        session_id,
        metrics,
    )
    .await;
}

/// Fetch the season episode list from Emby and assemble the playlist.
///
/// Returns `None` when multi-episode is not applicable or the fetch fails,
/// allowing the caller to fall back to single-episode playback.
async fn build_emby_playlist(
    state: &SharedState,
    received: &ReceivedData,
    data: &PlaybackData,
    parse_cfg: &EmbyParseConfig,
) -> Option<Vec<PlaybackData>> {
    debug!(
        is_multiple_episodes = data.is_multiple_episodes,
        "build_emby_playlist: entry",
    );
    // Always attempt to build the playlist for series episodes regardless of
    // is_multiple_episodes — the userscript may set it false for the last
    // episode, but we still want the full season visible in the playlist panel.
    let main = &received.extra_data.main_ep_info;
    debug!(
        series_id = ?main.series_id,
        season_id = ?main.season_id,
        index_number = ?main.index_number,
        "build_emby_playlist: series ids",
    );
    let show_id = match main.series_id.as_deref().filter(|s| !s.is_empty()) {
        Some(id) => id,
        None => {
            debug!("build_emby_playlist: skip (series_id missing or empty)");
            return None;
        }
    };
    let season_id = main.season_id.as_deref();
    let base_url = format!("{}://{}", data.scheme, data.netloc);
    let emby = EmbyClient::new(
        state.http_client(),
        &base_url,
        &data.api_key,
        &data.user_id,
    )
    .with_device_id(data.device_id.clone());
    let ctx = ListContext {
        base: data,
        episodes_info: &received.extra_data.episodes_info,
        season_id: season_id.unwrap_or(""),
        playlist: !received.extra_data.playlist_info.is_empty(),
        config: parse_cfg,
    };
    // Local page already fetched (and cache-validated) the season
    // list; re-fetching it here would be a duplicate server request.
    if received.extra_data.gm_info.script_handler == "localBrowser" {
        let eps = &received.extra_data.episodes_info;
        let complete = !eps.is_empty()
            && eps.iter().all(|e| !e.media_sources.is_empty())
            && eps.iter().any(|e| {
                e.id == data.item_id
                    && e.media_sources
                        .iter()
                        .any(|src| src.id == data.media_source_id)
            });
        if complete {
            debug!("build_emby_playlist: using caller episode list");
            let list = if looks_like_legacy_shape(eps) {
                assemble_episodes(&ctx, eps)
            } else {
                assemble_episodes_alt(&ctx, eps)
            };
            if !list.is_empty() {
                return Some(list);
            }
        }
    }
    // Probe the AlternateMediaSources interface unless this server (`netloc`)
    // is already cached as legacy-only. A server that supports it returns the
    // collapsed shape (one item per episode, every version in MediaSources).
    // A server that ignores the field returns the legacy one-item-per-version
    // shape, so we cache `false` and fall back to the plain interface.
    // Transient network errors are not cached so a temporary outage never
    // permanently disables the collapsed endpoint.
    let cached_alt = state.alt_media_sources_supported(&data.netloc);
    let episodes = if cached_alt == Some(false) {
        debug!(
            netloc = %data.netloc,
            "build_emby_playlist: skipping AlternateMediaSources probe (cached legacy)"
        );
        let fetched = match emby.episodes(show_id, season_id, false).await {
            Ok(list) => list,
            Err(e) => {
                warn!("fetch episodes for {show_id}: {e}");
                return None;
            }
        };
        debug!(
            fetched_count = fetched.items.len(),
            "build_emby_playlist: using plain (cached legacy) shape",
        );
        assemble_episodes(&ctx, &fetched.items)
    } else {
        match emby.episodes(show_id, season_id, true).await {
            Ok(list)
                if !list.items.is_empty()
                    && !looks_like_legacy_shape(&list.items) =>
            {
                state.set_alt_media_sources_supported(&data.netloc, true);
                debug!(
                    fetched_count = list.items.len(),
                    "build_emby_playlist: using AlternateMediaSources shape",
                );
                assemble_episodes_alt(&ctx, &list.items)
            }
            probe => {
                match &probe {
                    Ok(list) if looks_like_legacy_shape(&list.items) => {
                        state.set_alt_media_sources_supported(
                            &data.netloc,
                            false,
                        );
                        debug!(
                            netloc = %data.netloc,
                            "AlternateMediaSources returned legacy shape; caching false"
                        );
                    }
                    Err(e) => {
                        debug!(
                            "AlternateMediaSources probe failed ({e}); using plain"
                        );
                    }
                    _ => {}
                }
                let fetched =
                    match emby.episodes(show_id, season_id, false).await {
                        Ok(list) => list,
                        Err(e) => {
                            warn!("fetch episodes for {show_id}: {e}");
                            return None;
                        }
                    };
                debug!(
                    fetched_count = fetched.items.len(),
                    "build_emby_playlist: using plain (legacy) shape",
                );
                assemble_episodes(&ctx, &fetched.items)
            }
        }
    };
    debug!(
        assembled_count = episodes.len(),
        "build_emby_playlist: assembled playlist",
    );
    if episodes.is_empty() {
        None
    } else {
        Some(episodes)
    }
}

// ── Plex play ─────────────────────────────────────────────────────────────────

async fn start_plex_play(state: SharedState, received: PlexReceivedData) {
    let session_id = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut metrics = PlayMetrics::new(session_id);

    let plex_cfg = {
        let cfg = match state.config.read() {
            Ok(c) => c,
            Err(e) => {
                warn!("config read lock poisoned: {e}");
                return;
            }
        };
        PlexParseConfig {
            force_disk_prefixes: cfg.dev.force_disk_mode_path.clone(),
            subtitle_priority: cfg.dev.subtitle_priority.clone(),
            path_pairs: cfg.path_translation_pairs(),
        }
    };

    let parse_span = Span::new("plex_parse").with_session(session_id);
    let items = match parse_received_data_plex(&received, &plex_cfg) {
        Ok(v) => v,
        Err(e) => {
            warn!("parse_received_data_plex: {e}");
            let _ = parse_span.finish();
            return;
        }
    };
    metrics.parse_ms = Some(parse_span.finish());

    let mut items_iter = items.into_iter();
    let Some(data) = items_iter.next() else {
        warn!("plex payload contained no items");
        return;
    };
    let episode_list: Vec<PlaybackData> =
        std::iter::once(data.clone()).chain(items_iter).collect();

    state.active_players.fetch_add(1, Ordering::AcqRel);
    info!(
        session_id,
        "starting plex play: item_id={} file={:?}",
        data.item_id,
        data.file_path,
    );

    run_player_chain(
        state,
        data,
        PendingPlaylist::Ready(episode_list),
        session_id,
        metrics,
    )
    .await;
}

// ── Trakt / Bangumi sync helpers ──────────────────────────────────────────────

/// One episode of the current season that the media server reports as watched.
struct PlayedEpisode {
    /// Episode number within the season (`IndexNumber`).
    index: i64,
    /// Air date, used as the primary key for Bangumi episode matching.
    premiere_date: Option<String>,
    /// Provider IDs (TVDB, TMDB, IMDb) for the episode itself.
    provider_ids: std::collections::BTreeMap<String, String>,
}

/// Compute the 0-based same-day ordinal for each episode in a season.
///
/// Counts how many distinct episodes in the same season have a strictly smaller
/// episode index and share the same `YYYY-MM-DD` premiere-date prefix,
/// regardless of watched status.
fn compute_season_same_day_ranks(
    season_dates: &[(i64, Option<&str>)],
) -> std::collections::HashMap<i64, usize> {
    let mut by_index: std::collections::BTreeMap<i64, &str> =
        std::collections::BTreeMap::new();
    for &(idx, date) in season_dates {
        if idx <= 0 {
            continue;
        }
        if let Some(day) = date.and_then(|d| d.get(..10)) {
            by_index.entry(idx).or_insert(day);
        }
    }
    let mut day_counts: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::new();
    let mut ranks: std::collections::HashMap<i64, usize> =
        std::collections::HashMap::with_capacity(by_index.len());
    for (idx, day) in by_index {
        let count = day_counts.entry(day).or_insert(0);
        ranks.insert(idx, *count);
        *count += 1;
    }
    ranks
}

/// Episodes of `data`'s season the user already watched, up to and including the
/// current episode, for "backfill" marking.
///
/// The first time a user syncs a season, every earlier episode they had already
/// finished in the Emby/Jellyfin client should also be marked watched on the
/// third-party service — not just the episode that triggered this sync. This
/// queries the season's episodes with per-user `Played` status and returns the
/// current episode plus every earlier one Emby marks played.
///
/// Returns an empty vec for non-Emby servers, when the series/episode cannot be
/// addressed, or when the request fails; callers then fall back to syncing only
/// the just-watched entry.
async fn emby_played_backfill(
    state: &SharedState,
    data: &PlaybackData,
) -> (Vec<PlayedEpisode>, std::collections::HashMap<i64, usize>) {
    if !data.server.is_emby_like()
        || data.series_id.is_empty()
        || data.index.is_none()
    {
        return (Vec::new(), std::collections::HashMap::new());
    }
    let cur_index = data.index.unwrap_or_default();
    let base_url = format!("{}://{}", data.scheme, data.netloc);
    let emby = EmbyClient::new(
        state.http_client(),
        &base_url,
        &data.api_key,
        &data.user_id,
    )
    .with_device_id(data.device_id.clone());
    let list = match emby.episodes_with_status(&data.series_id, None).await {
        Ok(l) => l,
        Err(e) => {
            debug!("backfill: fetch episodes failed: {e}");
            return (Vec::new(), std::collections::HashMap::new());
        }
    };

    let season_dates: Vec<(i64, Option<&str>)> = list
        .items
        .iter()
        .filter_map(|item| {
            let idx = item.index_number?;
            if let (Some(season), Some(parent)) =
                (data.season_number, item.parent_index_number)
                && season != parent
            {
                return None;
            }
            Some((idx, item.premiere_date.as_deref()))
        })
        .collect();
    let same_day_ranks = compute_season_same_day_ranks(&season_dates);

    let mut out: Vec<PlayedEpisode> = Vec::new();
    let mut seen: std::collections::HashSet<i64> =
        std::collections::HashSet::new();
    for item in list.items {
        let Some(idx) = item.index_number else {
            continue;
        };
        if idx > cur_index || !seen.insert(idx) {
            continue;
        }
        // Restrict to the same season when both numbers are known.
        if let (Some(season), Some(parent)) =
            (data.season_number, item.parent_index_number)
            && season != parent
        {
            seen.remove(&idx);
            continue;
        }
        // The current episode was just watched; earlier ones must be flagged
        // played by the server.
        let played = item.user_data.as_ref().map(|u| u.played).unwrap_or(false);
        if idx != cur_index && !played {
            continue;
        }
        out.push(PlayedEpisode {
            index: idx,
            premiere_date: item.premiere_date.clone(),
            provider_ids: item.provider_ids.clone(),
        });

        // Expand multi-episode files (e.g. S01E02-E05 → [2, 3, 4, 5]).
        // The premiere_date is only known for the start episode; the extras
        // carry None and will be matched by sort number in Bangumi.
        if let Some(end) = item.index_number_end.filter(|&e| e > idx) {
            for extra in (idx + 1)..=end {
                if extra > cur_index {
                    break;
                }
                if seen.insert(extra) {
                    out.push(PlayedEpisode {
                        index: extra,
                        premiere_date: None,
                        provider_ids: item.provider_ids.clone(),
                    });
                }
            }
        }
    }
    debug!(
        series_id = %data.series_id,
        cur_index,
        backfill = out.len(),
        "backfill: resolved played episodes"
    );
    // Human-readable watched-history line for the configured media server, so
    // the Trakt/Bangumi backfill can be traced against what the server reports.
    debug!(
        "{}: show \"{}\", {} watched on server: {}",
        data.server.as_str(),
        data.media_title,
        season_label(data.season_number),
        format_season_episodes(
            data.season_number,
            out.iter().map(|p| p.index).collect(),
        ),
    );
    (out, same_day_ranks)
}

/// Extract Trakt provider ids from a media-server `ProviderIds` map.
fn trakt_ids_from_provider_map(
    provider_ids: &std::collections::BTreeMap<String, String>,
) -> etlp_sync::TraktIds {
    let get_id = |name: &str| -> Option<&String> {
        provider_ids
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v)
            .filter(|v| !v.is_empty())
    };
    etlp_sync::TraktIds {
        imdb: get_id("Imdb").cloned(),
        tmdb: get_id("Tmdb").and_then(|v| v.parse().ok()),
        tvdb: get_id("Tvdb").and_then(|v| v.parse().ok()),
        ..etlp_sync::TraktIds::default()
    }
}

/// Whether any external id is present.
fn has_any_trakt_id(ids: &etlp_sync::TraktIds) -> bool {
    ids.imdb.is_some() || ids.tmdb.is_some() || ids.tvdb.is_some()
}

/// Render a season number as the `S{n}` prefix used in backfill logs, falling
/// back to `S?` when the season is unknown.
fn season_label(season: Option<i64>) -> String {
    match season {
        Some(s) => format!("S{s}"),
        None => "S?".to_owned(),
    }
}

/// Render a season's episode numbers as `S{season}E[1, 2, 3]` for the watch-
/// history diagnostic logs. The list is sorted and de-duplicated; an unknown
/// season collapses the prefix to `E[…]`.
fn format_season_episodes(season: Option<i64>, mut eps: Vec<i64>) -> String {
    eps.sort_unstable();
    eps.dedup();
    let list = eps
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    match season {
        Some(s) => format!("S{s}E[{list}]"),
        None => format!("E[{list}]"),
    }
}

/// Build a [`TraktHistoryItem`] from an episode/movie's external ids, or `None`
/// when no usable id is present.
fn trakt_item_from_ids(
    kind: etlp_sync::TraktItemKind,
    provider_ids: &std::collections::BTreeMap<String, String>,
) -> Option<etlp_sync::TraktHistoryItem> {
    let ids = trakt_ids_from_provider_map(provider_ids);
    if !has_any_trakt_id(&ids) {
        return None;
    }
    Some(etlp_sync::TraktHistoryItem {
        kind,
        ids,
        episode: None,
        watched_at: None,
    })
}

/// Per-sync show-ids cache key: `(server, scheme, netloc, user_id,
/// series_id)`. The account dimension prevents one user's permission failure
/// or id view from polluting another account on the same host. Only
/// successful series reads are cached (see
/// [`fetch_series_trakt_ids_cached`]); the value is `None` when the series
/// was read but carries no usable external id.
type ShowIdsKey = (String, String, String, String, String);

type ShowIdsCache =
    std::collections::HashMap<ShowIdsKey, Option<etlp_sync::TraktIds>>;

fn show_ids_cache_key(data: &PlaybackData) -> ShowIdsKey {
    (
        data.server.as_str().to_owned(),
        data.scheme.clone(),
        data.netloc.clone(),
        data.user_id.clone(),
        data.series_id.clone(),
    )
}

/// How long a successful series-ID lookup is reused across settlement batches.
const TRAKT_SHOW_IDS_TTL: std::time::Duration =
    std::time::Duration::from_secs(30 * 60);
/// Upper bound on the shared series-ID cache to keep memory bounded.
const TRAKT_SHOW_IDS_CACHE_CAP: usize = 1024;

/// Read a still-fresh positive entry from the cross-settlement cache.
/// Only successful lookups are stored there (see
/// [`shared_show_ids_insert`]); a miss or expired entry returns `None` and
/// the caller falls through to a media-server lookup.
fn shared_show_ids_get(
    state: &SharedState,
    key: &ShowIdsKey,
) -> Option<etlp_sync::TraktIds> {
    let map = state.trakt_show_ids.read().ok()?;
    let (ids, at) = map.get(key)?;
    (at.elapsed() < TRAKT_SHOW_IDS_TTL).then(|| ids.clone())
}

/// Store a successful lookup in the cross-settlement cache, pruning expired
/// entries and evicting the oldest entry when at capacity.
fn shared_show_ids_insert(
    state: &SharedState,
    key: &ShowIdsKey,
    ids: etlp_sync::TraktIds,
) {
    let Ok(mut map) = state.trakt_show_ids.write() else {
        return;
    };
    let now = std::time::Instant::now();
    map.retain(|_, (_, at)| {
        now.saturating_duration_since(*at) < TRAKT_SHOW_IDS_TTL
    });
    if map.len() >= TRAKT_SHOW_IDS_CACHE_CAP
        && !map.contains_key(key)
        && let Some(oldest) = map
            .iter()
            .min_by_key(|(_, (_, at))| *at)
            .map(|(k, _)| k.clone())
    {
        map.remove(&oldest);
    }
    map.insert(key.clone(), (ids, now));
}

/// Build a show-ids + season/number locator for an Emby-like episode, using a
/// per-sync cache keyed by server/account/series to prevent cross-server
/// ID collisions and avoid redundant series lookups.
async fn build_episode_show_fallback(
    state: &SharedState,
    data: &PlaybackData,
    cache: &mut ShowIdsCache,
) -> Option<etlp_sync::TraktHistoryItem> {
    if !data.server.is_emby_like() || data.series_id.is_empty() {
        return None;
    }
    let (Some(season), Some(number)) = (data.season_number, data.index) else {
        return None;
    };
    let (Ok(season), Ok(number)) =
        (u32::try_from(season), u32::try_from(number))
    else {
        return None;
    };
    let show_ids = fetch_series_trakt_ids_cached(state, data, cache).await?;
    Some(etlp_sync::TraktHistoryItem {
        kind: etlp_sync::TraktItemKind::Episode,
        ids: show_ids,
        episode: Some(etlp_sync::TraktEpisode { season, number }),
        watched_at: None,
    })
}

/// Build the best-matching Trakt item for the just-watched entry.
///
/// Prefers the item's own provider ids (movies or episodes with TVDB/TMDB/IMDb
/// ids) — this globally addresses the episode entity on Trakt and bypasses any
/// season/episode numbering mismatches between media servers (e.g. anime split
/// into seasons on Emby but listed as a single continuous season on Trakt).
///
/// Falls back to the series' ids + season/episode number for episodes where
/// per-episode ids are missing from the media server.
/// Returns `None` when no usable id can be found.
async fn build_trakt_item(
    state: &SharedState,
    kind: etlp_sync::TraktItemKind,
    data: &PlaybackData,
    cache: &mut ShowIdsCache,
) -> Option<etlp_sync::TraktHistoryItem> {
    if let Some(item) = trakt_item_from_ids(kind, &data.provider_ids) {
        debug!(
            item = %data.media_title,
            "trakt: matched by the item's own provider ids"
        );
        return Some(item);
    }

    if kind == etlp_sync::TraktItemKind::Episode
        && let Some(fallback) =
            build_episode_show_fallback(state, data, cache).await
    {
        if let Some(ep) = fallback.episode {
            debug!(
                item = %data.media_title,
                season = ep.season,
                number = ep.number,
                "trakt: matched episode by show ids + season/number fallback"
            );
        }
        return Some(fallback);
    }

    warn!(
        item = %data.media_title,
        item_type = %data.item_type,
        "trakt: no usable tmdb/imdb/tvdb id, cannot sync this item"
    );
    None
}

/// Fetch the series' Trakt ids through the per-sync cache, backed by the
/// cross-settlement positive cache in `AppState::trakt_show_ids` so repeated
/// settlements for the same show do not re-query the media server. A
/// transient request failure is not cached anywhere, so a later fallback
/// retry can still succeed; a successful read with no usable id (including
/// permanent 4xx) is cached as `None` in the per-sync cache only — never in
/// the shared cache, which holds positive results exclusively.
async fn fetch_series_trakt_ids_cached(
    state: &SharedState,
    data: &PlaybackData,
    cache: &mut ShowIdsCache,
) -> Option<etlp_sync::TraktIds> {
    let key = show_ids_cache_key(data);
    if let Some(cached) = cache.get(&key) {
        return cached.clone();
    }
    if let Some(cached) = shared_show_ids_get(state, &key) {
        cache.insert(key, Some(cached.clone()));
        return Some(cached);
    }
    let ids = fetch_series_trakt_ids(state, data).await?;
    if let Some(ids_ref) = &ids {
        shared_show_ids_insert(state, &key, ids_ref.clone());
    }
    cache.insert(key, ids.clone());
    ids
}

/// Fetch the series' Trakt ids from the media server. The outer `None` means
/// the read failed transiently (5xx / transport) and must not be cached, so
/// a later fallback retry can still succeed. The inner `None` means the
/// series carries no usable external id — including permanent client errors
/// (400/401/403/404), which will not heal within one sync and are cached so
/// E same-series entries do not each re-request.
async fn fetch_series_trakt_ids(
    state: &SharedState,
    data: &PlaybackData,
) -> Option<Option<etlp_sync::TraktIds>> {
    // Only Emby-like servers expose the series item this lookup reads, and
    // an empty series id can never resolve: report "no usable id" without
    // issuing a request that is guaranteed to fail.
    if !data.server.is_emby_like() || data.series_id.is_empty() {
        return Some(None);
    }
    let base_url = format!("{}://{}", data.scheme, data.netloc);
    let emby = EmbyClient::new(
        state.http_client(),
        &base_url,
        &data.api_key,
        &data.user_id,
    )
    .with_device_id(data.device_id.clone());
    let series = match emby.item(&data.series_id).await {
        Ok(series) => series,
        Err(NetError::Status {
            status: 400 | 401 | 403 | 404,
            ..
        }) => return Some(None),
        Err(_) => return None,
    };
    let ids = trakt_ids_from_provider_map(&series.provider_ids);
    Some(has_any_trakt_id(&ids).then_some(ids))
}

/// A stable string key for a show's external ids, used to de-duplicate backfill
/// across entries (the same show can appear in several playlist items).
fn trakt_ids_signature(ids: &etlp_sync::TraktIds) -> String {
    format!(
        "imdb:{}|tmdb:{}|tvdb:{}",
        ids.imdb.as_deref().unwrap_or(""),
        ids.tmdb.map(|v| v.to_string()).unwrap_or_default(),
        ids.tvdb.map(|v| v.to_string()).unwrap_or_default(),
    )
}

#[derive(Clone, Debug)]
struct BackfillEntry {
    primary: etlp_sync::TraktHistoryItem,
    fallback: Option<etlp_sync::TraktHistoryItem>,
    /// Which media-server episode this entry marks, for same-batch
    /// de-duplication against `current_items`.
    identity: EpisodeBatchIdentity,
}

/// Identity of one episode within a settlement batch:
/// `(server, scheme, netloc, user_id, series_id, season, index)`. The
/// server-kind and account dimensions keep two accounts (or an Emby and a
/// Jellyfin server) on the same host from de-duplicating each other's
/// episodes, mirroring [`show_ids_cache_key`].
type EpisodeBatchIdentity =
    (String, String, String, String, String, Option<i64>, i64);

fn episode_batch_identity(
    data: &PlaybackData,
    ep_idx: i64,
) -> EpisodeBatchIdentity {
    (
        data.server.as_str().to_owned(),
        data.scheme.clone(),
        data.netloc.clone(),
        data.user_id.clone(),
        data.series_id.clone(),
        data.season_number,
        ep_idx,
    )
}

/// Drop backfill entries whose episode is already queued in `current_items`
/// (e.g. two completed episodes from the same season in one settlement
/// batch: the later anchor's media-server watch history also lists the
/// earlier completed episode, which the current-history path already
/// submits — without this filter it would be marked twice in one batch).
fn retain_backfill_not_in_current(
    backfill_items: &mut Vec<BackfillEntry>,
    current_items: &[(&PlaybackData, etlp_sync::TraktHistoryItem)],
) {
    let current: std::collections::HashSet<EpisodeBatchIdentity> =
        current_items
            .iter()
            .filter_map(|(data, _)| {
                data.index.map(|idx| episode_batch_identity(data, idx))
            })
            .collect();
    if current.is_empty() {
        return;
    }
    backfill_items.retain(|entry| !current.contains(&entry.identity));
}

fn build_backfill_episode_items(
    data: &PlaybackData,
    show_ids: &etlp_sync::TraktIds,
    season: u32,
    to_mark_eps: &[&PlayedEpisode],
) -> Vec<BackfillEntry> {
    let mut items = Vec::with_capacity(to_mark_eps.len());
    for ep in to_mark_eps {
        let Ok(number) = u32::try_from(ep.index) else {
            continue;
        };
        let show_fallback = etlp_sync::TraktHistoryItem {
            kind: etlp_sync::TraktItemKind::Episode,
            ids: show_ids.clone(),
            episode: Some(etlp_sync::TraktEpisode { season, number }),
            watched_at: None,
        };
        if let Some(ep_item) = trakt_item_from_ids(
            etlp_sync::TraktItemKind::Episode,
            &ep.provider_ids,
        ) {
            items.push(BackfillEntry {
                primary: ep_item,
                fallback: Some(show_fallback),
                identity: episode_batch_identity(data, ep.index),
            });
        } else {
            items.push(BackfillEntry {
                primary: show_fallback,
                fallback: None,
                identity: episode_batch_identity(data, ep.index),
            });
        }
    }
    items
}

fn trakt_ids_overlap(
    item_ids: &etlp_sync::TraktIds,
    nf_ids: &serde_json::Value,
) -> bool {
    let trakt_match = item_ids.trakt.is_some_and(|v| {
        nf_ids.get("trakt").and_then(|x| x.as_u64()) == Some(v)
    });
    let tvdb_match = item_ids.tvdb.is_some_and(|v| {
        nf_ids.get("tvdb").and_then(|x| x.as_u64()) == Some(v)
    });
    let tmdb_match = item_ids.tmdb.is_some_and(|v| {
        nf_ids.get("tmdb").and_then(|x| x.as_u64()) == Some(v)
    });
    let imdb_match = item_ids.imdb.as_deref().is_some_and(|v| {
        !v.is_empty() && nf_ids.get("imdb").and_then(|x| x.as_str()) == Some(v)
    });
    trakt_match || tvdb_match || tmdb_match || imdb_match
}

struct NotFoundEpisodeMatches {
    indices: Vec<usize>,
    unmatched_nf_eps: usize,
}

/// Number-based fallback tradeoff: retrying a `not_found` episode by show
/// ids + media-server season/number can mark a different episode watched
/// when numbering differs between the media server and Trakt (e.g. anime
/// split into seasons on Emby but continuous on Trakt). Accepted because
/// the episode's own ids were already rejected, so the alternative is
/// missing history entirely; each retry is logged at warn so a wrong
/// mark can be traced.
fn collect_not_found_episode_matches(
    items: &[etlp_sync::TraktHistoryItem],
    resp: &serde_json::Value,
) -> NotFoundEpisodeMatches {
    let Some(nf_eps) = resp
        .get("not_found")
        .and_then(|nf| nf.get("episodes"))
        .and_then(|v| v.as_array())
    else {
        return NotFoundEpisodeMatches {
            indices: Vec::new(),
            unmatched_nf_eps: 0,
        };
    };
    let mut matched = Vec::new();
    let mut unmatched_nf_eps = 0usize;
    for nf_ep in nf_eps {
        let Some(nf_ids) = nf_ep.get("ids") else {
            unmatched_nf_eps += 1;
            continue;
        };
        let mut found_any = false;
        for (idx, item) in items.iter().enumerate() {
            if item.kind == etlp_sync::TraktItemKind::Episode
                && item.episode.is_none()
                && trakt_ids_overlap(&item.ids, nf_ids)
            {
                found_any = true;
                if !matched.contains(&idx) {
                    matched.push(idx);
                }
            }
        }
        if !found_any {
            unmatched_nf_eps += 1;
        }
    }
    NotFoundEpisodeMatches {
        indices: matched,
        unmatched_nf_eps,
    }
}

fn history_added_counts(resp: &serde_json::Value) -> (u64, u64) {
    let added_eps = resp
        .get("added")
        .and_then(|a| a.get("episodes"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let added_movies = resp
        .get("added")
        .and_then(|a| a.get("movies"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    (added_eps, added_movies)
}

fn non_empty_not_found_count(resp: &serde_json::Value, key: &str) -> usize {
    resp.get("not_found")
        .and_then(|nf| nf.get(key))
        .and_then(|v| v.as_array())
        .map_or(0, Vec::len)
}

fn has_any_not_found(resp: &serde_json::Value) -> bool {
    non_empty_not_found_count(resp, "episodes") > 0
        || non_empty_not_found_count(resp, "shows") > 0
        || non_empty_not_found_count(resp, "seasons") > 0
        || non_empty_not_found_count(resp, "movies") > 0
}

fn log_history_added(label: &str, added_eps: u64, added_movies: u64) {
    let total_added = added_eps + added_movies;
    if total_added == 0 {
        return;
    }
    // Keep the pre-refactor message text so log grepping stays stable;
    // the label rides along as a field instead of inside the message.
    if label.starts_with("backfill") {
        info!(
            label,
            total_added,
            episodes = added_eps,
            movies = added_movies,
            "trakt: backfilled watched item(s)"
        );
    } else {
        info!(
            label,
            total_added,
            episodes = added_eps,
            movies = added_movies,
            "trakt: added watched item(s) to history"
        );
    }
}

fn log_history_response(
    label: &str,
    requested: usize,
    resp: &serde_json::Value,
) {
    let (added_eps, added_movies) = history_added_counts(resp);
    let total_added = added_eps + added_movies;
    log_history_added(label, added_eps, added_movies);
    if has_any_not_found(resp) || total_added == 0 {
        let not_found = resp.get("not_found");
        warn!(
            ?not_found,
            "trakt: {label} reported {total_added} items added (requested {requested})"
        );
    }
}

async fn send_primary_history(
    api: &etlp_sync::TraktApi,
    label: &str,
    primary_items: &[etlp_sync::TraktHistoryItem],
) -> Option<(serde_json::Value, u64)> {
    let resp = match api.add_to_history(primary_items).await {
        Ok(r) => r,
        Err(e) => {
            warn!("trakt {label} add error: {e}");
            return None;
        }
    };
    let (added_eps, added_movies) = history_added_counts(&resp);
    let total_added = added_eps + added_movies;
    log_history_added(label, added_eps, added_movies);
    Some((resp, total_added))
}

/// Send the fallback retry batch, if any. Returns `None` when no retry was
/// sent, `Some(true)` when the retry succeeded with no `not_found` entries,
/// and `Some(false)` when it errored or still reported `not_found` — the
/// caller uses this to decide which sync-throttle guards may commit.
#[allow(clippy::too_many_arguments)]
async fn finish_history_with_fallback(
    api: &etlp_sync::TraktApi,
    label: &str,
    retry_label: &str,
    resp: &serde_json::Value,
    total_added: u64,
    unmatched_nf_eps: usize,
    unresolved_ep_count: usize,
    fallback_items: &[etlp_sync::TraktHistoryItem],
) -> Option<bool> {
    let nf_shows = non_empty_not_found_count(resp, "shows");
    let nf_seasons = non_empty_not_found_count(resp, "seasons");
    let nf_movies = non_empty_not_found_count(resp, "movies");
    if nf_shows > 0
        || nf_seasons > 0
        || nf_movies > 0
        || unmatched_nf_eps > 0
        || unresolved_ep_count > 0
        || (total_added == 0 && fallback_items.is_empty())
    {
        let not_found = resp.get("not_found");
        warn!(
            ?not_found,
            "trakt: {label} had unmatched item(s) (added {total_added}, retrying {})",
            fallback_items.len()
        );
    }

    if fallback_items.is_empty() {
        return None;
    }
    let n = fallback_items.len();
    match api.add_to_history(fallback_items).await {
        Ok(retry_resp) => {
            let clean = !has_any_not_found(&retry_resp);
            log_history_response(retry_label, n, &retry_resp);
            Some(clean)
        }
        Err(e) => {
            warn!("trakt {retry_label} add error: {e}");
            Some(false)
        }
    }
}

/// Add the current items to Trakt history, retrying `not_found` episodes
/// once via show ids + season/number. Returns the indices into `queued`
/// that Trakt accepted (primary batch, or a clean fallback retry); the
/// caller commits the sync-throttle guard only for those, so a failed or
/// unmatched item stays retryable instead of being throttled as if synced.
///
/// `not_found` categories that cannot be pinned to a single item (movies,
/// shows, seasons, unmatched episodes) roll back only the item kind they
/// can belong to; everything else in the batch still counts as synced.
async fn add_history_with_fallback(
    state: &SharedState,
    api: &etlp_sync::TraktApi,
    queued: &[(&PlaybackData, etlp_sync::TraktHistoryItem)],
    cache: &mut ShowIdsCache,
) -> std::collections::HashSet<usize> {
    if queued.is_empty() {
        return std::collections::HashSet::new();
    }
    let primary_items: Vec<etlp_sync::TraktHistoryItem> =
        queued.iter().map(|(_, item)| item.clone()).collect();
    let Some((resp, total_added)) =
        send_primary_history(api, "history", &primary_items).await
    else {
        // Primary request failed: nothing was accepted, every guard rolls
        // back and the whole batch can retry on the next settlement.
        return std::collections::HashSet::new();
    };

    let matches = collect_not_found_episode_matches(&primary_items, &resp);
    let mut fallback_items = Vec::new();
    let mut fallback_orig_indices: Vec<usize> = Vec::new();
    let mut unresolved_ep_count = 0usize;
    for idx in &matches.indices {
        if let Some((data, _)) = queued.get(*idx) {
            if let Some(fallback) =
                build_episode_show_fallback(state, data, cache).await
            {
                warn!(
                    item = %data.media_title,
                    "trakt: retrying not_found episode with show ids + season/number (numbering may differ from Trakt)"
                );
                fallback_items.push(fallback);
                fallback_orig_indices.push(*idx);
            } else {
                unresolved_ep_count += 1;
            }
        }
    }

    let retry_clean = finish_history_with_fallback(
        api,
        "add to history",
        "history fallback",
        &resp,
        total_added,
        matches.unmatched_nf_eps,
        unresolved_ep_count,
        &fallback_items,
    )
    .await;

    history_succeeded_indices(
        &primary_items,
        &matches,
        &fallback_orig_indices,
        retry_clean,
        &resp,
    )
}

/// Decide which queued history items Trakt accepted, from the primary
/// response and the fallback retry outcome. Pure so the guard-commit
/// rules stay unit-testable without a Trakt mock.
///
/// A matched `not_found` episode counts only when its fallback retry
/// came back clean; a partially-clean retry rolls back every retried
/// item rather than guessing which ones landed. Items not matched to a
/// `not_found` episode are blocked by any unattributed `not_found`
/// entry that could belong to them: movies by the movies list, and
/// episodes — episode-id and show-locator alike — by unmatched
/// `not_found` episodes (a show-locator item whose season/number is
/// invalid on Trakt can surface there, not only under shows/seasons),
/// with show-locator items additionally blocked by shows/seasons.
fn history_succeeded_indices(
    items: &[etlp_sync::TraktHistoryItem],
    matches: &NotFoundEpisodeMatches,
    fallback_orig_indices: &[usize],
    retry_clean: Option<bool>,
    resp: &serde_json::Value,
) -> std::collections::HashSet<usize> {
    let retry_set: std::collections::HashSet<usize> =
        matches.indices.iter().copied().collect();
    let unattributed_movies = non_empty_not_found_count(resp, "movies") > 0;
    let unattributed_show_season = non_empty_not_found_count(resp, "shows") > 0
        || non_empty_not_found_count(resp, "seasons") > 0;
    let mut succeeded = std::collections::HashSet::new();
    for (idx, item) in items.iter().enumerate() {
        if retry_set.contains(&idx) {
            if retry_clean == Some(true) && fallback_orig_indices.contains(&idx)
            {
                succeeded.insert(idx);
            }
            continue;
        }
        let blocked = match item.kind {
            etlp_sync::TraktItemKind::Movie => unattributed_movies,
            etlp_sync::TraktItemKind::Episode if item.episode.is_some() => {
                unattributed_show_season || matches.unmatched_nf_eps > 0
            }
            etlp_sync::TraktItemKind::Episode => matches.unmatched_nf_eps > 0,
        };
        if !blocked {
            succeeded.insert(idx);
        }
    }
    succeeded
}

async fn add_backfill_history_with_fallback(
    api: &etlp_sync::TraktApi,
    entries: &[BackfillEntry],
) {
    if entries.is_empty() {
        return;
    }
    let primary_items: Vec<etlp_sync::TraktHistoryItem> =
        entries.iter().map(|e| e.primary.clone()).collect();
    let Some((resp, total_added)) =
        send_primary_history(api, "backfill", &primary_items).await
    else {
        return;
    };

    let matches = collect_not_found_episode_matches(&primary_items, &resp);
    let mut fallback_items = Vec::new();
    let mut unresolved_ep_count = 0usize;
    for idx in &matches.indices {
        if let Some(fallback) =
            entries.get(*idx).and_then(|e| e.fallback.clone())
        {
            warn!(
                "trakt: retrying not_found backfill episode with show ids + season/number (numbering may differ from Trakt)"
            );
            fallback_items.push(fallback);
        } else {
            unresolved_ep_count += 1;
        }
    }

    // Backfill carries no throttle guards, so the retry outcome is unused.
    let _ = finish_history_with_fallback(
        api,
        "backfill",
        "backfill fallback",
        &resp,
        total_added,
        matches.unmatched_nf_eps,
        unresolved_ep_count,
        &fallback_items,
    )
    .await;
}

async fn scrobble_stop_with_fallback(
    state: &SharedState,
    api: &etlp_sync::TraktApi,
    data: &PlaybackData,
    item: &etlp_sync::TraktHistoryItem,
    progress: f64,
    cache: &mut ShowIdsCache,
) {
    match api
        .scrobble(etlp_sync::ScrobbleAction::Stop, item, progress)
        .await
    {
        Ok(_) => {
            info!(
                item = %data.media_title,
                progress,
                "trakt: scrobbled stop (in-progress)"
            );
        }
        Err(etlp_sync::SyncError::Api { status: 404, .. })
            if item.kind == etlp_sync::TraktItemKind::Episode
                && item.episode.is_none() =>
        {
            if let Some(fallback) =
                build_episode_show_fallback(state, data, cache).await
            {
                warn!(
                    item = %data.media_title,
                    progress,
                    "trakt: scrobble stop 404, retrying with show ids + season/number (numbering may differ from Trakt)"
                );
                match api
                    .scrobble(
                        etlp_sync::ScrobbleAction::Stop,
                        &fallback,
                        progress,
                    )
                    .await
                {
                    Ok(_) => info!(
                        item = %data.media_title,
                        progress,
                        "trakt: scrobbled stop via show+episode fallback"
                    ),
                    Err(e) => {
                        warn!("trakt scrobble stop fallback error: {e}");
                    }
                }
            } else {
                warn!(
                    item = %data.media_title,
                    "trakt scrobble stop returned 404 and no show+episode fallback available"
                );
            }
        }
        Err(e) => warn!("trakt scrobble stop error: {e}"),
    }
}

/// Queue the season's backfill episodes for one just-watched episode entry.
///
/// Marks every earlier episode the media server reports watched that Trakt is
/// still missing. Each entry prefers the episode's own `provider_ids` and falls
/// back to the show's ids + season/number when episode ids are missing or
/// reported `not_found`. The already-watched set comes from a single whole-show
/// progress query; the gap is queued in ascending episode order. Both the
/// media-server and Trakt watch histories are logged.
///
/// Independent of the current item's throttle, and skipped (rather than blindly
/// marking) when the season, the show ids, or the show on Trakt cannot be
/// resolved — so a transient gap never floods Trakt with duplicates.
async fn backfill_trakt_episodes(
    state: &SharedState,
    api: &etlp_sync::TraktApi,
    data: &PlaybackData,
    seen_seasons: &mut std::collections::HashSet<(String, i64)>,
    cache: &mut ShowIdsCache,
    out: &mut Vec<BackfillEntry>,
) {
    let cur_index = data.index.unwrap_or_default();
    let Some(season_i) = data.season_number else {
        return;
    };
    let Ok(season) = u32::try_from(season_i) else {
        return;
    };

    // Show-level ids drive both the watched lookup and the mark payload.
    let Some(show_ids) =
        fetch_series_trakt_ids_cached(state, data, cache).await
    else {
        debug!(item = %data.media_title, "trakt: no show ids, skip backfill");
        return;
    };

    // Process each (show, season) at most once across all entries.
    if !seen_seasons.insert((trakt_ids_signature(&show_ids), season_i)) {
        return;
    }

    // Episodes the media server reports watched for this season, minus the
    // current one (handled by the direct /sync/history path above). The query
    // also emits the media-server watch-history debug line.
    let (ms_episodes, _) = emby_played_backfill(state, data).await;
    let earlier_episodes: Vec<&PlayedEpisode> = ms_episodes
        .iter()
        .filter(|p| p.index != cur_index)
        .collect();

    if earlier_episodes.is_empty() {
        return;
    }

    // The show's history on Trakt (one whole-show history query).
    let Some(show_id) = api.resolve_show_trakt_id(&show_ids).await else {
        debug!(item = %data.media_title, "trakt: show unresolved, skip backfill");
        return;
    };
    let show_history = match api.show_watch_history(show_id).await {
        Ok(h) => h,
        Err(e) => {
            warn!("trakt: fetch show watch history failed, skip backfill: {e}");
            return;
        }
    };

    let mut already_watched: Vec<i64> = Vec::new();
    let mut to_mark_eps: Vec<&PlayedEpisode> = Vec::new();

    for ep in earlier_episodes {
        let Ok(ep_num) = u32::try_from(ep.index) else {
            continue;
        };
        if show_history.is_watched(&ep.provider_ids, Some(season), Some(ep_num))
        {
            already_watched.push(ep.index);
        } else {
            to_mark_eps.push(ep);
        }
    }

    debug!(
        "trakt: show \"{}\", {} already watched on Trakt: {}",
        data.media_title,
        season_label(data.season_number),
        format_season_episodes(data.season_number, already_watched),
    );

    debug!(
        "trakt: show \"{}\", {} to backfill: {}",
        data.media_title,
        season_label(data.season_number),
        format_season_episodes(
            data.season_number,
            to_mark_eps.iter().map(|p| p.index).collect(),
        ),
    );

    out.extend(build_backfill_episode_items(
        data,
        &show_ids,
        season,
        &to_mark_eps,
    ));
}

/// Sync all completed entries to Trakt.tv when configured.
///
/// Reads `trakt.enabled`, `trakt.enable_host` and `trakt.client_id` from the
/// config; silently skips when disabled, missing credentials, or no entry
/// matches `enable_host`.
async fn sync_trakt(state: &SharedState, entries: &[SyncEntry<'_>]) {
    use etlp_sync::{TraktApi, TraktHistoryItem, TraktItemKind};

    if entries.is_empty() {
        debug!("trakt: no watched entries to sync, skip");
        return;
    }

    let (
        client_id,
        client_secret,
        user_name,
        enable_host,
        allow_duplicate,
        trakt_throttle,
        trakt_proxy,
    ) = {
        let Ok(cfg) = state.config.read() else {
            warn!("trakt: config lock poisoned, skip");
            return;
        };
        if !cfg.trakt.enabled {
            debug!("trakt: disabled by master switch, skip");
            return;
        }
        if cfg.trakt.client_id.is_empty() {
            debug!("trakt: client_id not configured, skip");
            return;
        }
        (
            cfg.trakt.client_id.clone(),
            cfg.trakt.client_secret.clone(),
            cfg.trakt.user_name.clone(),
            cfg.trakt.enable_host.clone(),
            cfg.trakt.allow_duplicate,
            cfg.trakt.duplicate_throttle(),
            etlp_sync::SyncProxy::new(
                cfg.dev.proxy_http.clone(),
                cfg.dev.proxy_https.clone(),
                cfg.dev.proxy_enabled,
            ),
        )
    };

    debug!(
        entries = entries.len(),
        enable_host = %enable_host,
        user_name = %user_name,
        "trakt: sync start"
    );

    // Skip early when nothing targets an enabled host.
    if !entries
        .iter()
        .any(|e| host_enabled(&e.data.netloc, &enable_host))
    {
        debug!("trakt: no entry matches enable_host, skipping");
        return;
    }

    let token_path = state.working_dir.join(TraktApi::TOKEN_FILE_NAME);
    let Ok(mut api) = TraktApi::new(
        &client_id,
        &client_secret,
        &user_name,
        &token_path,
        TraktApi::DEFAULT_BASE_URL,
        trakt_proxy,
    ) else {
        return;
    };

    match api.ensure_auth().await {
        Ok(true) => {}
        Ok(false) => {
            warn!(
                token_path = %token_path.display(),
                "trakt: no valid token, skipping sync (run `etlp trakt-auth` \
                 to authorize via device code or configure trakt_token.json)"
            );
            return;
        }
        Err(e) => {
            warn!("trakt auth failed: {e}");
            return;
        }
    }

    // Two batches, both added via `/sync/history` (no scrobble):
    // - `current_items`: the just-watched items, added directly with **no**
    //   remote history de-dup so re-watching after a restart still records a
    //   fresh play. Within one process run, `allow_duplicate = false` allows
    //   each item once (`Duration::MAX`), while `allow_duplicate = true`
    //   applies the configured throttle window (`0` = no limit).
    // - `backfill_items`: earlier episodes the server already marks played that
    //   Trakt does not yet have; prefers episode provider ids and falls back
    //   to the show's ids + season/number when missing or `not_found`.
    let mut current_items: Vec<(&PlaybackData, TraktHistoryItem)> = Vec::new();
    // Throttle guards parallel to `current_items` (same index): committed
    // only for items Trakt accepted, dropped (rolled back) otherwise so a
    // failed sync stays retryable — with `allow_duplicate = false` a
    // premature timestamp would otherwise skip the item for the whole
    // process lifetime.
    let mut current_guards: Vec<crate::state::SyncGuard> = Vec::new();
    let mut backfill_items: Vec<BackfillEntry> = Vec::new();
    let mut show_ids_cache: ShowIdsCache = ShowIdsCache::new();
    // De-dup backfill across entries: a binged playlist re-queues the same
    // (show signature, season) several times; the first one wins.
    let mut backfilled_seasons: std::collections::HashSet<(String, i64)> =
        std::collections::HashSet::new();
    for entry in entries {
        let data = entry.data;
        if !host_enabled(&data.netloc, &enable_host) {
            continue;
        }
        let kind = if data.item_type.eq_ignore_ascii_case("movie") {
            TraktItemKind::Movie
        } else if data.item_type.eq_ignore_ascii_case("episode") {
            TraktItemKind::Episode
        } else {
            continue;
        };

        // De-dup / throttle the current item in memory for this process run:
        // - `allow_duplicate = false`: mark at most once per process run.
        // - `allow_duplicate = true`: allow re-marks after `trakt_throttle`
        //   (`0` = no throttle).
        // The guard reserves the slot atomically (a concurrent settlement
        // for the same item is throttled while this one is in flight) but
        // only commits once Trakt accepts the item; on any failure it drops
        // and the reservation rolls back. This gates only the just-watched
        // item, not the backfill below, and never the scrobble path.
        let key = format!("trakt:{}:{}", data.netloc, data.item_id);
        let window = if allow_duplicate {
            trakt_throttle
        } else {
            std::time::Duration::MAX
        };

        // Two APIs, split by the shared completion threshold so each does its
        // own job and a watch is never recorded twice:
        // - Finished: add to `/sync/history`, the reliable "watched" mark.
        // - Not finished: send one `scrobble/stop` at the real progress so
        //   Trakt saves the resume position. Progress is floored to 1 % so
        //   Trakt does not reject it (HTTP 422).
        // build_trakt_item logs the reason when it yields None.
        if entry.completed {
            match state.try_begin_sync(&key, window) {
                Some(guard) => {
                    if let Some(item) =
                        build_trakt_item(state, kind, data, &mut show_ids_cache)
                            .await
                    {
                        info!(
                            item = %data.media_title,
                            "trakt: queued watched item for history"
                        );
                        current_items.push((data, item));
                        current_guards.push(guard);
                    }
                    // No usable ids: guard drops here, reservation rolls
                    // back, and a later settlement may retry the item.
                }
                None => {
                    debug!(
                        item = %data.media_title,
                        "trakt: throttled, current skip"
                    );
                }
            }
        } else if let Some(mut item) =
            build_trakt_item(state, kind, data, &mut show_ids_cache).await
        {
            if item.episode.is_none() && item.ids.trakt.is_none() {
                item.ids.trakt = api.resolve_trakt_id(kind, &item.ids).await;
            }
            let progress = entry.progress.max(1.0);
            scrobble_stop_with_fallback(
                state,
                &api,
                data,
                &item,
                progress,
                &mut show_ids_cache,
            )
            .await;
        }

        // Backfill earlier episodes the server already marks played but Trakt is
        // still missing. Runs independently of the current-item throttle so a
        // re-watch of the current episode still backfills the rest of the season.
        if kind == TraktItemKind::Episode {
            backfill_trakt_episodes(
                state,
                &api,
                data,
                &mut backfilled_seasons,
                &mut show_ids_cache,
                &mut backfill_items,
            )
            .await;
        }
    }

    // An episode completed in this batch is already submitted via
    // `current_items`; drop it from backfill so it is not marked twice
    // when a later same-season anchor's watch history lists it again.
    retain_backfill_not_in_current(&mut backfill_items, &current_items);

    debug!(
        current = current_items.len(),
        backfill = backfill_items.len(),
        "trakt: built history items"
    );

    // Current items: added directly, no de-dup, so a re-watch records again.
    // On `not_found.episodes`, retry unmatched episode-ID items once using
    // show_ids + season/number. Commit each throttle guard only when Trakt
    // accepted that item; the rest drop and roll back for a later retry.
    let succeeded = add_history_with_fallback(
        state,
        &api,
        &current_items,
        &mut show_ids_cache,
    )
    .await;
    for (idx, guard) in current_guards.into_iter().enumerate() {
        if succeeded.contains(&idx) {
            guard.commit();
        }
    }

    // Backfill: each item was already de-duplicated against the Trakt history
    // above. On `not_found.episodes`, retry unmatched episode-ID items once
    // using their precomputed show_ids + season/number fallback.
    add_backfill_history_with_fallback(&api, &backfill_items).await;
}

/// Minimum watched percentage for the current episode to be marked watched on
/// Bangumi.
///
/// Sync all completed entries to Bangumi (bgm.tv) when configured.
///
/// Reads `[bangumi]` from the config. Silently skips when disabled,
/// `access_token` is empty, or the media-server host does not match any
/// `enable_host` keyword.
/// The subject ID comes from `provider_ids["Bangumi"]`; when that is absent and
/// `title_search_fallback` is enabled, it is resolved by searching bgm by title
/// and walking the sequel chain to the season given by `season_number`. The
/// episode is matched by air date (`premiere_date`) with `index` as fallback.
/// When the token is rejected, the bgm.tv token page is opened so the user can
/// regenerate it.
async fn sync_bangumi(state: &SharedState, entries: &[SyncEntry<'_>]) {
    use etlp_sync::{
        BangumiApi, SubjectCache, SyncError, new_bgm_read_cache,
        sync_movie_subject,
    };

    if entries.is_empty() {
        return;
    }

    let (
        username,
        access_token,
        private,
        enable_host,
        genres,
        title_fallback,
        subject_map,
        mark_watching,
        auto_mark_subject_watched,
        history_follow,
        bangumi_allow_dup,
        bangumi_throttle,
        date_preference,
        tmdb_api_key,
        sync_proxy,
    ) = {
        let Ok(cfg) = state.config.read() else {
            return;
        };
        if !cfg.bangumi.enabled {
            debug!("bangumi: disabled by master switch, skip");
            return;
        }
        if cfg.bangumi.access_token.is_empty() {
            return;
        }
        (
            cfg.bangumi.username.clone(),
            cfg.bangumi.access_token.clone(),
            cfg.bangumi.private,
            cfg.bangumi.enable_host.clone(),
            cfg.bangumi.genres.clone(),
            cfg.bangumi.title_search_fallback,
            cfg.bangumi.subject_map.clone(),
            cfg.bangumi.mark_watching,
            cfg.bangumi.auto_mark_subject_watched,
            cfg.bangumi.history_follow_media_server,
            cfg.bangumi.allow_duplicate,
            cfg.bangumi.duplicate_throttle(),
            cfg.bangumi.date_preference,
            cfg.tmdb.effective_api_key().to_owned(),
            etlp_sync::SyncProxy::new(
                cfg.dev.proxy_http.clone(),
                cfg.dev.proxy_https.clone(),
                cfg.dev.proxy_enabled,
            ),
        )
    };
    // User-pinned subject mappings take priority over auto-resolution.
    let mappings = etlp_sync::parse_mappings(&subject_map);

    debug!(
        entries = entries.len(),
        enable_host = %enable_host,
        username = %username,
        private,
        title_fallback,
        "bangumi: sync start"
    );

    // Skip early when no completed entry targets an enabled host.
    if !entries
        .iter()
        .any(|e| host_enabled(&e.data.netloc, &enable_host))
    {
        debug!("bangumi: no entry matches enable_host, skipping");
        return;
    }

    let Ok(api) = BangumiApi::new(
        &username,
        &access_token,
        private,
        BangumiApi::DEFAULT_BASE_URL,
        new_bgm_read_cache(),
        sync_proxy.clone(),
    ) else {
        return;
    };

    // Validate the token once. On rejection, open the regeneration page so the
    // user can mint a fresh token instead of the sync silently failing.
    if let Err(e) = api.verify_token().await {
        if matches!(e, SyncError::Unauthorized) {
            warn!("bangumi: access token rejected; opening token page");
            let _ = crate::platform::open_url(BangumiApi::TOKEN_PAGE_URL);
        } else {
            warn!("bangumi: token verification failed: {e}");
        }
        return;
    }

    let bangumi_cache_dir =
        crate::platform::cache_subdir_in(&state.working_dir, "bangumi");
    let _ = std::fs::create_dir_all(&bangumi_cache_dir);
    let cache_path = bangumi_cache_dir.join(BangumiApi::SUBJECT_CACHE_FILE);
    let mut cache = SubjectCache::load(&cache_path);

    // TMDB client used to look up episode air dates when Emby does not supply
    // PremiereDate. Constructed once and shared across all entries in this pass.
    let Ok(tmdb) = etlp_sync::TmdbClient::new(
        &tmdb_api_key,
        etlp_sync::TmdbClient::DEFAULT_BASE_URL,
        sync_proxy,
    ) else {
        warn!("bangumi: failed to build TMDB client, air-date lookup disabled");
        return;
    };

    // Cache for series-level provider IDs fetched from Emby (keyed by
    // series_id). Emby stores the TMDB *series* id on the series item, not on
    // individual episode items, so a direct lookup of the episode's
    // ProviderIds["Tmdb"] returns an episode-specific id that never matches a
    // user mapping written with the series TMDB id. Fetching the series item
    // once — the same approach Trakt uses — gives us the correct series ids.
    let mut series_provider_cache: std::collections::HashMap<
        String,
        std::collections::BTreeMap<String, String>,
    > = std::collections::HashMap::new();

    // Cache for the series-level `PremiereDate` read from the Emby/Jellyfin
    // series item (keyed by series_id). This is the show's first air date, used
    // as the Bangumi search floor; reading it from the series item is robust
    // even when season 1 is not in the library. Cached once per series.
    let mut series_premiere_cache: std::collections::HashMap<
        String,
        Option<String>,
    > = std::collections::HashMap::new();

    // In-pass scrape cache: search results and subject details are reused
    // across all entries in this sync call to avoid redundant HTTP requests.
    let mut scrape_cache = etlp_sync::bangumi_web::ScrapeCache::default();
    let mut seen_seasons: std::collections::HashSet<String> =
        std::collections::HashSet::new();

    for entry in entries {
        let data = entry.data;
        if !host_enabled(&data.netloc, &enable_host) {
            continue;
        }

        let is_movie = data.item_type.eq_ignore_ascii_case("movie");

        // ── Movie path ─────────────────────────────────────────────────────
        // Movies have no season/episode structure on BGM: resolve the subject,
        // mark it Watching (first-screen activity wake-up), then mark all main episodes
        // Watched in one batch. No backfill needed — a movie is a single unit.
        if is_movie {
            let key = format!("bangumi:{}:{}", data.netloc, data.item_id);
            let bangumi_window = if bangumi_allow_dup {
                bangumi_throttle
            } else {
                std::time::Duration::MAX
            };
            if !entry.completed {
                info!(
                    item = %data.media_title,
                    progress = entry.progress as i64,
                    threshold = data.completion_percent as i64,
                    "bangumi: progress below completion threshold, \
                     current episode not marked"
                );
                continue;
            }
            // Reserve the throttle slot up front; commit only after the
            // movie is actually marked. Resolution failure or a sync error
            // drops the guard and rolls back, so the movie stays retryable
            // (with `allow_duplicate = false` it must not be skipped for
            // the whole process lifetime after one transient failure).
            let Some(sync_guard) = state.try_begin_sync(&key, bangumi_window)
            else {
                debug!(item = %data.media_title, "bangumi: throttled, skip");
                continue;
            };
            let series_provider_ids = std::collections::BTreeMap::new();
            let subject = resolve_bangumi_subject(
                &api,
                &tmdb,
                data,
                0, // 0 dummy — not used in the movie branch
                data.premiere_date.clone(),
                None, // movie path has no S01E01 floor
                title_fallback,
                date_preference,
                &genres,
                &mappings,
                &series_provider_ids,
                &mut cache,
                &cache_path,
                &mut scrape_cache,
            )
            .await;
            let t = match subject {
                Ok(Some(t)) => t,
                Ok(None) => continue,
                Err(e) => {
                    // Transient API error: skip this movie without marking
                    // it throttled; the guard drops and rolls back.
                    warn!(
                        item = %data.media_title,
                        "bangumi: movie subject resolution aborted: {e}"
                    );
                    continue;
                }
            };
            match sync_movie_subject(&api, t.subject_id).await {
                Ok(ids) => {
                    sync_guard.commit();
                    info!(
                        "bangumi: movie marked {} episode(s) for subject {}",
                        ids.len(),
                        t.subject_id
                    );
                    if auto_mark_subject_watched
                        && let Err(e) =
                            api.maybe_mark_subject_watched(t.subject_id).await
                    {
                        warn!(
                            "bangumi: Stage7 check failed for \
                             movie subject {}: {e}",
                            t.subject_id
                        );
                    }
                }
                Err(e) => warn!(
                    "bangumi movie sync error for subject {}: {e}",
                    t.subject_id
                ),
            }
            continue;
        }

        // ── TV episode path ────────────────────────────────────────────────
        let ep_index: i64 = {
            let Some(idx) = data.index else {
                debug!(item = %data.media_title, "bangumi: no episode index, skip");
                continue;
            };
            if u32::try_from(idx).is_err() {
                continue;
            }
            idx
        };

        // De-duplicate per (netloc, series, season) so binge playlists or
        // multi-episode sessions are pre-aggregated and marked in single PATCH calls.
        let season_key = format!(
            "{}:{}:{:?}",
            data.netloc,
            if data.series_id.is_empty() {
                &data.item_id
            } else {
                &data.series_id
            },
            data.season_number
        );
        if !seen_seasons.insert(season_key) {
            continue;
        }

        // Collect all completed entries belonging to this season in this session.
        let season_entries: Vec<&SyncEntry<'_>> = entries
            .iter()
            .filter(|e| {
                let d = e.data;
                !d.item_type.eq_ignore_ascii_case("movie")
                    && d.netloc == data.netloc
                    && (if data.series_id.is_empty() {
                        d.item_id == data.item_id
                    } else {
                        d.series_id == data.series_id
                    })
                    && d.season_number == data.season_number
            })
            .collect();

        let mut season_completed: Vec<(&PlaybackData, i64)> = Vec::new();
        // Throttle guards keyed by episode index, held until the episode is
        // consumed by a collection (marked or already watched on Bangumi).
        // Episodes never consumed — resolution error, unmatched, mark
        // failure — drop their guard at the end of the season pass and roll
        // back, so they stay retryable on the next settlement.
        let mut season_completed_guards: std::collections::HashMap<
            i64,
            crate::state::SyncGuard,
        > = std::collections::HashMap::new();
        for e in &season_entries {
            let d = e.data;
            let Some(idx) = d.index else {
                continue;
            };
            if idx <= 0 || u32::try_from(idx).is_err() {
                continue;
            }
            let key = format!("bangumi:{}:{}", d.netloc, d.item_id);
            let bangumi_window = if bangumi_allow_dup {
                bangumi_throttle
            } else {
                std::time::Duration::MAX
            };
            if !e.completed {
                info!(
                    item = %d.media_title,
                    progress = e.progress as i64,
                    threshold = d.completion_percent as i64,
                    "bangumi: progress below completion threshold, \
                     current episode not marked"
                );
            } else if let Some(guard) =
                state.try_begin_sync(&key, bangumi_window)
            {
                season_completed.push((d, idx));
                // Two entries can share an episode index (multi-version
                // files): the newer guard replaces the older, whose drop
                // rolls its reservation back; the surviving guard commits
                // when the index is consumed.
                season_completed_guards.insert(idx, guard);
            } else {
                debug!(item = %d.media_title, "bangumi: throttled, skip");
            }
        }

        // Choose the highest-index completed episode as the anchor for backfill query.
        let (anchor_data, anchor_ep_index) = season_completed
            .iter()
            .max_by_key(|(_, idx)| *idx)
            .copied()
            .unwrap_or((data, ep_index));

        // Collect every episode the media server reports finished (the current
        // one plus earlier played ones). Earlier played episodes are backfilled
        // even when the current episode did not reach the completion threshold;
        // the current episode itself is only included via `season_completed`.
        let (backfill, same_day_ranks) =
            emby_played_backfill(state, anchor_data).await;

        let mut pending: std::collections::BTreeMap<i64, Option<String>> =
            backfill
                .iter()
                .filter(|p| p.index != anchor_ep_index)
                .map(|p| (p.index, p.premiere_date.clone()))
                .collect();
        for (d, idx) in &season_completed {
            let _ = pending.insert(*idx, d.premiere_date.clone());
        }

        // Nothing to mark and "mark as watching" is disabled: skip before
        // querying series metadata, TMDB, or Bangumi subject search.
        if pending.is_empty() && !mark_watching {
            info!(
                item = %data.media_title,
                progress = entry.progress as i64,
                "bangumi: skipped watching mark (disabled by config)"
            );
            continue;
        }

        // Fetch series-level provider IDs so user mappings keyed on the
        // TMDB/TVDB *series* id (e.g. `tmdb:79481`) match correctly. Episode
        // items in Emby carry episode-specific provider ids, not the series id.
        // Also needed when title_fallback is on: the TMDB series id drives
        // air-date lookups and alternate-title fetches used by the web fallback.
        // `media_server_series_premiere` is the series' first air date read from
        // the Emby/Jellyfin series item (same request as the provider ids).
        // Non-Emby servers leave it `None` and fall back to TMDB downstream.
        let (series_provider_ids, media_server_series_premiere) =
            if (!mappings.is_empty() || title_fallback)
                && !data.series_id.is_empty()
                && data.server.is_emby_like()
            {
                if let (Some(ids), Some(prem)) = (
                    series_provider_cache.get(&data.series_id),
                    series_premiere_cache.get(&data.series_id),
                ) {
                    (ids.clone(), prem.clone())
                } else {
                    let base_url = format!("{}://{}", data.scheme, data.netloc);
                    let emby = EmbyClient::new(
                        state.http_client(),
                        &base_url,
                        &data.api_key,
                        &data.user_id,
                    )
                    .with_device_id(data.device_id.clone());
                    let item = emby.item(&data.series_id).await.ok();
                    let ids = item
                        .as_ref()
                        .map(|i| i.provider_ids.clone())
                        .unwrap_or_default();
                    let prem = item
                        .and_then(|i| i.premiere_date)
                        .filter(|d| !d.is_empty());
                    series_provider_cache
                        .insert(data.series_id.clone(), ids.clone());
                    series_premiere_cache
                        .insert(data.series_id.clone(), prem.clone());
                    (ids, prem)
                }
            } else {
                (std::collections::BTreeMap::new(), None)
            };

        // Nothing to mark: register the subject as "watching" (enabled above).
        if pending.is_empty() {
            match resolve_bangumi_subject(
                &api,
                &tmdb,
                data,
                ep_index,
                data.premiere_date.clone(),
                media_server_series_premiere.clone(),
                title_fallback,
                date_preference,
                &genres,
                &mappings,
                &series_provider_ids,
                &mut cache,
                &cache_path,
                &mut scrape_cache,
            )
            .await
            {
                Ok(Some(t)) => {
                    match api.ensure_collected_watching(t.subject_id).await {
                        Ok(()) => info!(
                            "bangumi: subject {} marked watching ({}%)",
                            t.subject_id, entry.progress as i64
                        ),
                        Err(e) => warn!(
                            "bangumi watching mark failed for {}: {e}",
                            t.subject_id
                        ),
                    }
                }
                Ok(None) => {}
                Err(e) => warn!(
                    item = %data.media_title,
                    "bangumi: watching-mark resolution aborted: {e}"
                ),
            }
            continue;
        }

        let mut touched: std::collections::HashSet<u64> =
            std::collections::HashSet::new();
        // Safety bound: a season never splits into this many BGM collections.
        const MAX_COLLECTIONS: usize = 64;

        let s_u32 = data
            .season_number
            .and_then(|s| u32::try_from(s).ok())
            .unwrap_or(1);
        let tmdb_series_id: Option<u64> = series_provider_ids
            .get("Tmdb")
            .filter(|v| !v.is_empty())
            .and_then(|v| v.parse::<u64>().ok());

        // Phase 1 — anchor episode's collection.
        if anchor_ep_index > 0 {
            match resolve_bangumi_subject(
                &api,
                &tmdb,
                anchor_data,
                anchor_ep_index,
                anchor_data.premiere_date.clone(),
                media_server_series_premiere.clone(),
                title_fallback,
                date_preference,
                &genres,
                &mappings,
                &series_provider_ids,
                &mut cache,
                &cache_path,
                &mut scrape_cache,
            )
            .await
            {
                Ok(Some(t)) => {
                    let pending_before: std::collections::HashSet<i64> =
                        pending.keys().copied().collect();
                    let anchor_consumed = process_backfill_collection(
                        &api,
                        &tmdb,
                        tmdb_series_id,
                        s_u32,
                        t.subject_id,
                        t.ep_offset,
                        date_preference,
                        &same_day_ranks,
                        &mut pending,
                        &mut touched,
                    )
                    .await;
                    commit_consumed_sync_guards(
                        &pending_before,
                        &pending,
                        &mut season_completed_guards,
                    );
                    // If no episode belonged to the anchor collection (e.g.
                    // only earlier split-arc episodes were pending) and the
                    // current episode was not completed, still register the
                    // anchor subject as watching when `mark_watching` is
                    // enabled.
                    if anchor_consumed == 0
                        && season_completed.is_empty()
                        && mark_watching
                    {
                        match api.ensure_collected_watching(t.subject_id).await
                        {
                            Ok(()) => info!(
                                "bangumi: subject {} marked watching ({}%)",
                                t.subject_id, entry.progress as i64
                            ),
                            Err(e) => warn!(
                                "bangumi watching mark failed for {}: {e}",
                                t.subject_id
                            ),
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    // Transient API error: skip this season entirely
                    // instead of re-hammering the failing search endpoint
                    // in Phase 2. Uncommitted guards drop and roll back,
                    // so every completed episode stays retryable.
                    warn!(
                        item = %anchor_data.media_title,
                        "bangumi: Phase 1 resolution aborted, \
                         skipping season: {e}"
                    );
                    continue;
                }
            }
        }

        // Phase 2 — remaining collections (for split arcs or backfilled history).
        // When `history_follow` is off, only collections containing at least
        // one episode completed in this session are processed (still backfilling
        // earlier Emby-played episodes within those touched collections), while
        // older untouched collections are left alone.
        let season_completed_indices: std::collections::HashSet<i64> =
            season_completed.iter().map(|(_, idx)| *idx).collect();
        for _ in 0..MAX_COLLECTIONS {
            let Some(rem_index) = next_phase2_anchor(
                &pending,
                history_follow,
                &season_completed_indices,
            ) else {
                break;
            };
            let rem_date = pending.get(&rem_index).cloned().flatten();
            let t = match resolve_bangumi_subject(
                &api,
                &tmdb,
                anchor_data,
                rem_index,
                rem_date,
                media_server_series_premiere.clone(),
                title_fallback,
                date_preference,
                &genres,
                &mappings,
                &series_provider_ids,
                &mut cache,
                &cache_path,
                &mut scrape_cache,
            )
            .await
            {
                Ok(Some(t)) => t,
                Ok(None) => {
                    // Unresolvable: drop it so the loop always makes
                    // progress. Its guard (if any) stays uncommitted and
                    // rolls back at the end of the season pass.
                    let _ = pending.remove(&rem_index);
                    continue;
                }
                Err(e) => {
                    // Transient API error: stop Phase 2 immediately so the
                    // remaining episodes do not repeat failing requests.
                    warn!(
                        item = %anchor_data.media_title,
                        episode = rem_index,
                        "bangumi: Phase 2 resolution aborted: {e}"
                    );
                    break;
                }
            };
            let pending_before: std::collections::HashSet<i64> =
                pending.keys().copied().collect();
            let _consumed = process_backfill_collection(
                &api,
                &tmdb,
                tmdb_series_id,
                s_u32,
                t.subject_id,
                t.ep_offset,
                date_preference,
                &same_day_ranks,
                &mut pending,
                &mut touched,
            )
            .await;
            commit_consumed_sync_guards(
                &pending_before,
                &pending,
                &mut season_completed_guards,
            );
            if pending.contains_key(&rem_index) {
                // Anchor was not consumed by its resolved subject: drop it so
                // the loop cannot spin on the same episode.
                let _ = pending.remove(&rem_index);
            }
        }

        // Stage 7: auto-upgrade each touched subject to Watched when complete.
        if auto_mark_subject_watched {
            for subject_id in &touched {
                if let Err(e) =
                    api.maybe_mark_subject_watched(*subject_id).await
                {
                    warn!(
                        "bangumi: Stage7 check failed for subject \
                         {subject_id}: {e}"
                    );
                }
            }
        }
    }
}

/// Choose the next anchor episode index for Phase 2 backfill collection lookup.
///
/// - When `history_follow` is enabled, any remaining episode in `pending`
///   drives the next collection lookup (oldest first).
/// - When `history_follow` is disabled, only episodes completed in the current
///   player session (`season_completed_indices`) may open a new collection —
///   preserving earlier Emby-played episodes in `pending` so they are still
///   backfilled within those touched collections, while stopping before older
///   untouched collections.
fn next_phase2_anchor(
    pending: &std::collections::BTreeMap<i64, Option<String>>,
    history_follow: bool,
    season_completed_indices: &std::collections::HashSet<i64>,
) -> Option<i64> {
    if history_follow {
        pending.keys().next().copied()
    } else {
        pending
            .keys()
            .find(|idx| season_completed_indices.contains(idx))
            .copied()
    }
}

/// Mark every pending history episode that belongs to one resolved subject.
///
/// Pulls the subject's episode list and the user's watched state once, matches
/// the whole `pending` set against it by air date (with a sort fallback), marks
/// the not-yet-watched matches in a single batch, and removes the matched
/// indices from `pending`. If any candidates remain unconsumed and TMDB data
/// is available, retries them with TMDB air dates.
///
/// `touched` gains the subject id when at least one episode was freshly marked
/// (so the caller can run the Stage-7 completion check on it).
#[allow(clippy::too_many_arguments)]
async fn process_backfill_collection(
    api: &etlp_sync::BangumiApi,
    tmdb: &etlp_sync::TmdbClient,
    tmdb_series_id: Option<u64>,
    season: u32,
    subject_id: u64,
    ep_offset: i64,
    date_preference: etlp_config::DatePreference,
    same_day_ranks: &std::collections::HashMap<i64, usize>,
    pending: &mut std::collections::BTreeMap<i64, Option<String>>,
    touched: &mut std::collections::HashSet<u64>,
) -> usize {
    let candidates: Vec<etlp_sync::BackfillEpisode> =
        match (date_preference, tmdb_series_id) {
            (etlp_config::DatePreference::Tmdb, Some(tid)) => {
                let mut list = Vec::with_capacity(pending.len());
                for (&i, d) in pending.iter() {
                    let tmdb_d = if let Ok(ep_num) = u32::try_from(i) {
                        tmdb.episode_air_date(tid, season, ep_num).await
                    } else {
                        None
                    };
                    list.push(etlp_sync::BackfillEpisode {
                        index: i,
                        air_date: tmdb_d.or_else(|| d.clone()),
                        same_day_rank: same_day_ranks.get(&i).copied(),
                    });
                }
                list
            }
            _ => pending
                .iter()
                .map(|(&i, d)| etlp_sync::BackfillEpisode {
                    index: i,
                    air_date: d.clone(),
                    same_day_rank: same_day_ranks.get(&i).copied(),
                })
                .collect(),
        };
    let mut consumed_count = match etlp_sync::mark_backfill_in_subject(
        api,
        subject_id,
        &candidates,
        ep_offset,
    )
    .await
    {
        Ok(outcome) => {
            for idx in &outcome.consumed {
                let _ = pending.remove(idx);
            }
            if !outcome.marked.is_empty() {
                info!(
                    "bangumi: backfill marked {} episode(s) for subject {}",
                    outcome.marked.len(),
                    subject_id
                );
                let _ = touched.insert(subject_id);
            }
            outcome.consumed.len()
        }
        Err(e) => {
            warn!("bangumi backfill error for subject {subject_id}: {e}");
            return 0;
        }
    };

    // If any episodes remain pending in this collection, retry with the alternate date source.
    if !pending.is_empty() {
        match date_preference {
            etlp_config::DatePreference::Tmdb => {
                let mut emby_candidates: Vec<etlp_sync::BackfillEpisode> =
                    Vec::new();
                for (&idx, emby_date) in pending.iter() {
                    if emby_date.is_some() {
                        debug!(
                            subject_id,
                            episode = idx,
                            emby_date = ?emby_date,
                            "bangumi: retrying pending backfill episode with Emby air_date fallback"
                        );
                        emby_candidates.push(etlp_sync::BackfillEpisode {
                            index: idx,
                            air_date: emby_date.clone(),
                            same_day_rank: same_day_ranks.get(&idx).copied(),
                        });
                    }
                }
                if !emby_candidates.is_empty()
                    && let Ok(outcome) = etlp_sync::mark_backfill_in_subject(
                        api,
                        subject_id,
                        &emby_candidates,
                        ep_offset,
                    )
                    .await
                {
                    for idx in &outcome.consumed {
                        let _ = pending.remove(idx);
                    }
                    if !outcome.marked.is_empty() {
                        info!(
                            "bangumi: backfill marked {} episode(s) for subject {} via Emby air_date fallback",
                            outcome.marked.len(),
                            subject_id
                        );
                        let _ = touched.insert(subject_id);
                    }
                    consumed_count += outcome.consumed.len();
                }
            }
            etlp_config::DatePreference::Emby => {
                if let Some(tid) = tmdb_series_id {
                    let mut tmdb_candidates: Vec<etlp_sync::BackfillEpisode> =
                        Vec::new();
                    for (&idx, emby_date) in pending.iter() {
                        if let Ok(ep_num) = u32::try_from(idx)
                            && let Some(tmdb_date) =
                                tmdb.episode_air_date(tid, season, ep_num).await
                            && emby_date.as_deref() != Some(&tmdb_date)
                        {
                            debug!(
                                subject_id,
                                episode = idx,
                                emby_date = ?emby_date,
                                tmdb_date = %tmdb_date,
                                "bangumi: retrying pending backfill episode \
                                 with TMDB air_date fallback"
                            );
                            tmdb_candidates.push(etlp_sync::BackfillEpisode {
                                index: idx,
                                air_date: Some(tmdb_date),
                                same_day_rank: same_day_ranks
                                    .get(&idx)
                                    .copied(),
                            });
                        }
                    }
                    if !tmdb_candidates.is_empty()
                        && let Ok(outcome) =
                            etlp_sync::mark_backfill_in_subject(
                                api,
                                subject_id,
                                &tmdb_candidates,
                                ep_offset,
                            )
                            .await
                    {
                        for idx in &outcome.consumed {
                            let _ = pending.remove(idx);
                        }
                        if !outcome.marked.is_empty() {
                            info!(
                                "bangumi: backfill marked {} episode(s) for subject \
                                 {} via TMDB air_date fallback",
                                outcome.marked.len(),
                                subject_id
                            );
                            let _ = touched.insert(subject_id);
                        }
                        consumed_count += outcome.consumed.len();
                    }
                }
            }
        }
    }

    consumed_count
}

/// Commit the throttle guards of episodes a collection pass consumed.
///
/// `process_backfill_collection` removes an episode from `pending` only
/// when Bangumi accounted for it (freshly marked or already watched), so
/// the set difference against the pre-pass snapshot is exactly the
/// succeeded set. Episodes still pending keep their guard uncommitted; it
/// drops (rolls back) when the season pass ends.
fn commit_consumed_sync_guards(
    pending_before: &std::collections::HashSet<i64>,
    pending: &std::collections::BTreeMap<i64, Option<String>>,
    guards: &mut std::collections::HashMap<i64, crate::state::SyncGuard>,
) {
    for idx in pending_before {
        if !pending.contains_key(idx)
            && let Some(guard) = guards.remove(idx)
        {
            guard.commit();
        }
    }
}

/// A resolved Bangumi subject plus the per-season episode offset to apply when
/// marking episodes. The offset is non-zero only for user-mapping matches.
struct BangumiTarget {
    subject_id: u64,
    ep_offset: i64,
}

impl BangumiTarget {
    /// A target resolved through auto-detection (no episode offset).
    fn auto(subject_id: u64) -> Self {
        Self {
            subject_id,
            ep_offset: 0,
        }
    }
}

/// Resolve the Bangumi subject for one entry.
///
/// Resolution order: a user-pinned `subject_map` mapping (highest priority,
/// carries an episode offset) → `provider_ids["Bangumi"]` → cache → title search
/// (gated to anime by `genres`). `Ok(None)` means the subject cannot be
/// determined; `Err` is a transient Bangumi API error — callers must not
/// treat it as not-found (no alternate-date retry, no Phase 2 continuation),
/// or a failing endpoint gets hammered once per remaining episode.
///
/// `series_provider_ids` should contain the provider IDs of the *series* item
/// (fetched separately from Emby). For Emby, episode items carry episode-level
/// provider IDs (episode-specific TMDB ids), while user mappings are written
/// using the *series* TMDB/TVDB id. Merging both sets ensures the match works.
#[allow(clippy::too_many_arguments)]
async fn resolve_bangumi_subject(
    api: &etlp_sync::BangumiApi,
    tmdb: &etlp_sync::TmdbClient,
    data: &PlaybackData,
    ep_index: i64,
    ep_premiere_date: Option<String>,
    media_server_series_premiere: Option<String>,
    title_fallback: bool,
    date_preference: etlp_config::DatePreference,
    genres: &str,
    mappings: &[etlp_sync::SubjectMapping],
    series_provider_ids: &std::collections::BTreeMap<String, String>,
    cache: &mut etlp_sync::SubjectCache,
    cache_path: &std::path::Path,
    scrape_cache: &mut etlp_sync::bangumi_web::ScrapeCache,
) -> Result<Option<BangumiTarget>, etlp_sync::SyncError> {
    use etlp_sync::{MapProvider, match_mapping};

    // Highest priority: an explicit user mapping pinned to this item by its
    // tmdb/imdb/tvdb id (and season + episode for TV).
    let is_movie = data.item_type.eq_ignore_ascii_case("movie");
    let season_u32 = data.season_number.and_then(|s| u32::try_from(s).ok());
    let episode_u32 = u32::try_from(ep_index).ok();

    // Build the provider id list from both series-level and episode-level ids.
    // Series ids are checked first so a mapping keyed on the series TMDB id
    // (the common case) is matched even when the episode item carries a
    // different episode-specific TMDB id.
    let mut ids: Vec<(MapProvider, &str)> = Vec::new();
    for (key, prov) in [
        ("Tmdb", MapProvider::Tmdb),
        ("Imdb", MapProvider::Imdb),
        ("Tvdb", MapProvider::Tvdb),
    ] {
        // Prefer the series-level id; fall back to the episode-level id.
        let v = series_provider_ids
            .get(key)
            .filter(|v| !v.is_empty())
            .or_else(|| data.provider_ids.get(key).filter(|v| !v.is_empty()));
        if let Some(v) = v {
            ids.push((prov, v.as_str()));
        }
    }

    if let Some(m) =
        match_mapping(mappings, &ids, is_movie, season_u32, episode_u32)
    {
        // For TV, the offset must land the episode on a positive Bangumi sort.
        // A non-positive result means the mapping cannot serve this episode.
        if m.yields_positive_episode(Some(ep_index)) {
            info!(
                subject_id = m.subject_id,
                ep_offset = m.ep_offset,
                "bangumi: subject from user mapping"
            );
            return Ok(Some(BangumiTarget {
                subject_id: m.subject_id,
                ep_offset: m.ep_offset,
            }));
        }
        warn!(
            subject_id = m.subject_id,
            ep_offset = m.ep_offset,
            episode = ep_index,
            "bangumi: mapping offset yields a non-positive episode; \
             skipping mapping and falling back to query"
        );
    }

    // TMDB id extracted from provider data; used for movie lookups downstream.
    // `provider_ids["Bangumi"]` is intentionally not used here — users fill it
    // with incorrect values too often to be a reliable signal.
    let tmdb_id_for_gate: Option<u64> = if is_movie {
        data.provider_ids
            .get("Tmdb")
            .filter(|v| !v.is_empty())
            .and_then(|v| v.parse().ok())
    } else {
        series_provider_ids
            .get("Tmdb")
            .filter(|v| !v.is_empty())
            .and_then(|v| v.parse().ok())
    };
    if !title_fallback {
        debug!(item = %data.media_title, "bangumi: no provider id, fallback off");
        return Ok(None);
    }
    // Only anime should reach title search; bgm's keyword index is anime-only.
    let genres_passed = if genres_match(&data.genres, genres) {
        true
    } else if let Some(tmdb_id) = tmdb_id_for_gate {
        let tmdb_genres = if is_movie {
            tmdb.movie_genres(tmdb_id).await
        } else {
            tmdb.series_genres(tmdb_id).await
        };
        if genres_match(&tmdb_genres, genres) {
            info!(
                item = %data.media_title,
                tmdb_id,
                tmdb_genres = ?tmdb_genres,
                "bangumi: genres gate passed via TMDB metadata fallback"
            );
            true
        } else {
            false
        }
    } else {
        false
    };

    if !genres_passed {
        debug!(item = %data.media_title, "bangumi: genres gate, skip fallback");
        return Ok(None);
    }

    let season = data.season_number.unwrap_or(1);

    // Season 0 in TMDB means "Specials / Extras". These do not map reliably
    // to any Bangumi subject via title search or the sequel chain.
    if season == 0 {
        info!(
            item = %data.media_title,
            series = %data.series_name,
            "bangumi: S0 specials cannot be auto-resolved — \
             add an explicit ID mapping in Settings → Bangumi to sync this item"
        );
        return Ok(None);
    }

    // Episode 0 is typically a special/recap that doesn't align with any BGM
    // episode entry.
    if !is_movie && ep_index == 0 {
        info!(
            item = %data.media_title,
            series = %data.series_name,
            "bangumi: episode 0 cannot be auto-resolved — \
             add an explicit ID mapping in Settings → Bangumi to sync this item"
        );
        return Ok(None);
    }

    // ── Movie resolution ───────────────────────────────────────────────────────
    // Movies have no series/season concept. Resolution is anchored on the
    // release date (Emby → TMDB) and scored by TMDB alternate title similarity.
    if is_movie {
        let tmdb_movie_id = tmdb_id_for_gate.unwrap_or(0);
        let release_date: Option<String> = match date_preference {
            etlp_config::DatePreference::Tmdb => {
                let tmdb_date = if tmdb_movie_id > 0 {
                    tmdb.movie_release_date(tmdb_movie_id).await
                } else {
                    None
                };
                if let Some(ref d) = tmdb_date {
                    debug!(
                        title = %data.media_title,
                        release_date = %d,
                        "bangumi: movie release_date from TMDB (date_preference=tmdb)"
                    );
                    tmdb_date
                } else if ep_premiere_date.is_some() {
                    debug!(
                        title = %data.media_title,
                        release_date = ?ep_premiere_date,
                        "bangumi: movie release_date fallback from media server (date_preference=tmdb)"
                    );
                    ep_premiere_date.clone()
                } else {
                    info!(
                        title = %data.media_title,
                        "bangumi: no release date from TMDB or Emby, \
                         searching without date filter"
                    );
                    None
                }
            }
            etlp_config::DatePreference::Emby => {
                if ep_premiere_date.is_some() {
                    ep_premiere_date.clone()
                } else {
                    let date = tmdb.movie_release_date(tmdb_movie_id).await;
                    if date.is_none() {
                        info!(
                            title = %data.media_title,
                            "bangumi: no release date from Emby or TMDB, \
                             searching without date filter"
                        );
                    }
                    date
                }
            }
        };

        // Use the media server's clean metadata: the localised `Name` and the
        // native `OriginalTitle`, augmented with TMDB's `original_title`.
        let mut movie_keywords: Vec<String> = Vec::new();
        for s in [data.item_name.as_str(), data.original_title.as_str()] {
            let s_trimmed = s.trim();
            if !s_trimmed.is_empty()
                && !movie_keywords
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case(s_trimmed))
            {
                movie_keywords.push(s_trimmed.to_string());
            }
        }
        if tmdb_movie_id > 0
            && let Some(orig) = tmdb.movie_original_title(tmdb_movie_id).await
        {
            let orig_trimmed = orig.trim();
            if !orig_trimmed.is_empty()
                && !movie_keywords
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case(orig_trimmed))
            {
                movie_keywords.push(orig_trimmed.to_string());
            }
        }
        let movie_keyword_refs: Vec<&str> =
            movie_keywords.iter().map(|s| s.as_str()).collect();
        if movie_keyword_refs.is_empty() {
            debug!("bangumi: no title keywords for movie, skip");
            return Ok(None);
        }

        // TMDB alternate titles are best-effort: added to the name group when
        // available, simply omitted otherwise.
        let alt_titles = tmdb.movie_alternative_titles(tmdb_movie_id).await;
        let req = etlp_sync::WebScrapeReq {
            series: &data.item_name,
            keywords: &movie_keyword_refs,
            alt_titles: &alt_titles,
            // Movies have no S01E01; the release date is the only anchor.
            search_floor_date: None,
            season_premiere_date: release_date.as_deref(),
            // Movies do not require episode-level date matching; the subject's
            // release date (season_premiere_date) is sufficient. Passing None
            // prevents failures when BGM movie episodes lack air dates.
            episode_air_date: None,
        };
        let mut id = etlp_sync::resolve_by_web_scrape_with_chain_result(
            &req,
            scrape_cache,
            api,
        )
        .await;

        // Alternate-date retry only on a clean not-found; a transient Err
        // propagates immediately instead of re-hitting the failing API.
        if matches!(id, Ok(None)) && tmdb_movie_id > 0 {
            match date_preference {
                etlp_config::DatePreference::Tmdb
                    if ep_premiere_date.is_some() =>
                {
                    info!(
                        title = %data.media_title,
                        emby_date = ?ep_premiere_date,
                        "bangumi: movie resolution with TMDB release_date \
                         yielded no subject; retrying with Emby release_date \
                         fallback"
                    );
                    let retry_req = etlp_sync::WebScrapeReq {
                        season_premiere_date: ep_premiere_date.as_deref(),
                        ..req
                    };
                    id = etlp_sync::resolve_by_web_scrape_with_chain_result(
                        &retry_req,
                        scrape_cache,
                        api,
                    )
                    .await;
                }
                etlp_config::DatePreference::Emby
                    if ep_premiere_date.is_some() =>
                {
                    let tmdb_date =
                        tmdb.movie_release_date(tmdb_movie_id).await;
                    if let Some(ref tmdb_d) = tmdb_date
                        && Some(tmdb_d.as_str()) != ep_premiere_date.as_deref()
                    {
                        info!(
                            title = %data.media_title,
                            emby_date = ?ep_premiere_date,
                            tmdb_date = %tmdb_d,
                            "bangumi: movie resolution with Emby release_date \
                             yielded no subject; retrying with TMDB release_date \
                             fallback"
                        );
                        let retry_req = etlp_sync::WebScrapeReq {
                            season_premiere_date: Some(tmdb_d),
                            ..req
                        };
                        id =
                            etlp_sync::resolve_by_web_scrape_with_chain_result(
                                &retry_req,
                                scrape_cache,
                                api,
                            )
                            .await;
                    }
                }
                _ => {}
            }
        }

        let Some(id) = id? else {
            return Ok(None);
        };
        info!(
            subject_id = id,
            title = %data.media_title,
            "bangumi: movie subject resolved"
        );
        return Ok(Some(BangumiTarget::auto(id)));
    }

    // ── TV episode resolution ──────────────────────────────────────────────────

    if !data.series_id.is_empty()
        && let Some(id) = cache.get(&data.series_id, season, ep_index)
    {
        // Log once per subject per pass: a many-episode backfill would
        // otherwise repeat this line for every episode and flood the log.
        if scrape_cache.cache_hit_logged.insert(id) {
            debug!(id, "bangumi: subject from cache");
        }
        return Ok(Some(BangumiTarget::auto(id)));
    }

    let tmdb_series_id: Option<u64> = series_provider_ids
        .get("Tmdb")
        .filter(|v| !v.is_empty())
        .and_then(|v| v.parse::<u64>().ok());

    // Primary keywords: media server's series name + TMDB's original series name.
    let mut keywords: Vec<String> = Vec::new();
    let series_name = data.series_name.trim();
    if !series_name.is_empty() {
        keywords.push(series_name.to_string());
    }
    if let Some(tid) = tmdb_series_id
        && let Some(orig) = tmdb.series_original_name(tid).await
    {
        let orig_trimmed = orig.trim();
        if !orig_trimmed.is_empty()
            && !keywords
                .iter()
                .any(|k| k.eq_ignore_ascii_case(orig_trimmed))
        {
            keywords.push(orig_trimmed.to_string());
        }
    }
    let keyword_refs: Vec<&str> = keywords.iter().map(|s| s.as_str()).collect();
    if keyword_refs.is_empty() {
        debug!("bangumi: no title keywords for fallback, skip");
        return Ok(None);
    }

    let s_u32 = data.season_number.and_then(|s| u32::try_from(s).ok());
    let ep_u32 = u32::try_from(ep_index).ok();

    // Episode-level premiere date: fallback anchor when S×E1 cannot be
    // resolved. Source: Emby → TMDB specific episode → None.
    let premiere_date: Option<String> = match date_preference {
        etlp_config::DatePreference::Tmdb => {
            let tmdb_date = if let (Some(tid), Some(ep), Some(s)) =
                (tmdb_series_id, ep_u32, s_u32)
            {
                tmdb.episode_air_date(tid, s, ep).await
            } else {
                None
            };
            if let Some(d) = tmdb_date {
                debug!(
                    series = %data.series_name,
                    season,
                    episode = ep_index,
                    air_date = %d,
                    "bangumi: episode air_date from TMDB (date_preference=tmdb)"
                );
                Some(d)
            } else if let Some(ref d) = ep_premiere_date {
                debug!(
                    series = %data.series_name,
                    season,
                    episode = ep_index,
                    air_date = %d,
                    "bangumi: episode air_date fallback from media server (date_preference=tmdb)"
                );
                Some(d.clone())
            } else {
                warn!(
                    series = %data.series_name,
                    season,
                    episode = ep_index,
                    "bangumi: no air date from TMDB or media server; \
                     falling back to title-only resolution"
                );
                None
            }
        }
        etlp_config::DatePreference::Emby => {
            if let Some(ref d) = ep_premiere_date {
                debug!(
                    series = %data.series_name,
                    season,
                    episode = ep_index,
                    air_date = %d,
                    "bangumi: episode air_date from media server"
                );
                Some(d.clone())
            } else if let (Some(tid), Some(ep), Some(s)) =
                (tmdb_series_id, ep_u32, s_u32)
            {
                let date = tmdb.episode_air_date(tid, s, ep).await;
                match &date {
                    Some(d) => debug!(
                        series = %data.series_name,
                        season,
                        episode = ep_index,
                        air_date = %d,
                        "bangumi: episode air_date from TMDB"
                    ),
                    None => warn!(
                        series = %data.series_name,
                        season,
                        episode = ep_index,
                        "bangumi: no air date from Emby or TMDB; \
                         falling back to title-only resolution"
                    ),
                }
                date
            } else {
                warn!(
                    series = %data.series_name,
                    season,
                    episode = ep_index,
                    "bangumi: no TMDB series id or episode number available; \
                     falling back to title-only resolution"
                );
                None
            }
        }
    };

    let season_premiere_date: Option<String> =
        if let (Some(tid), Some(s)) = (tmdb_series_id, s_u32) {
            let date = tmdb.episode_air_date(tid, s, 1).await;
            date.or_else(|| premiere_date.clone())
        } else {
            premiere_date.clone()
        };

    // Search floor: the series' first air date, which widens the BGM search
    // window so later seasons still include the franchise's earlier subjects.
    // Emby/Jellyfin read it from the series item (passed in, robust even when
    // season 1 is not in the library); other servers fall back to TMDB's
    // first_air_date, then to the current season's premiere.
    let search_floor_date: Option<String> =
        if media_server_series_premiere.is_some() {
            media_server_series_premiere
        } else if let Some(tid) = tmdb_series_id {
            tmdb.series_first_air_date(tid)
                .await
                .or_else(|| season_premiere_date.clone())
        } else {
            season_premiere_date.clone()
        };

    // TMDB alternate titles supply the series' native (e.g. Japanese) names and
    // break ties when subjects share the same start_date distance. Best-effort:
    // an empty result simply leaves the series name as the only keyword.
    let alt_titles: Vec<String> = if let Some(tid) = tmdb_series_id {
        tmdb.series_alternative_titles(tid).await
    } else {
        Vec::new()
    };

    let req = etlp_sync::WebScrapeReq {
        series: &data.series_name,
        keywords: &keyword_refs,
        alt_titles: &alt_titles,
        search_floor_date: search_floor_date.as_deref(),
        season_premiere_date: season_premiere_date.as_deref(),
        // The current episode's own air_date is used to validate that the
        // resolved subject actually contains this episode.
        episode_air_date: premiere_date.as_deref(),
    };

    let mut id = etlp_sync::resolve_by_web_scrape_with_chain_result(
        &req,
        scrape_cache,
        api,
    )
    .await;

    // Alternate-date retry only on a clean not-found; a transient Err
    // propagates immediately instead of re-hitting the failing API.
    if matches!(id, Ok(None)) {
        match date_preference {
            etlp_config::DatePreference::Tmdb if ep_premiere_date.is_some() => {
                info!(
                    series = %data.series_name,
                    season,
                    episode = ep_index,
                    emby_date = ?ep_premiere_date,
                    "bangumi: resolution with TMDB air_date yielded no subject; \
                     retrying with Emby air_date fallback"
                );
                let retry_req = etlp_sync::WebScrapeReq {
                    episode_air_date: ep_premiere_date.as_deref(),
                    ..req
                };
                id = etlp_sync::resolve_by_web_scrape_with_chain_result(
                    &retry_req,
                    scrape_cache,
                    api,
                )
                .await;
            }
            etlp_config::DatePreference::Emby
                if ep_premiere_date.is_some()
                    && let (Some(tid), Some(ep), Some(s)) =
                        (tmdb_series_id, ep_u32, s_u32) =>
            {
                let tmdb_ep_date = tmdb.episode_air_date(tid, s, ep).await;
                if let Some(ref tmdb_d) = tmdb_ep_date
                    && Some(tmdb_d.as_str()) != ep_premiere_date.as_deref()
                {
                    info!(
                        series = %data.series_name,
                        season,
                        episode = ep_index,
                        emby_date = ?ep_premiere_date,
                        tmdb_date = %tmdb_d,
                        "bangumi: resolution with Emby air_date yielded no subject; \
                         retrying with TMDB air_date fallback"
                    );
                    let retry_req = etlp_sync::WebScrapeReq {
                        episode_air_date: Some(tmdb_d),
                        ..req
                    };
                    id = etlp_sync::resolve_by_web_scrape_with_chain_result(
                        &retry_req,
                        scrape_cache,
                        api,
                    )
                    .await;
                }
            }
            _ => {}
        }
    }

    let Some(id) = id? else {
        return Ok(None);
    };

    info!(
        subject_id = id,
        series = %data.series_name,
        season,
        episode = ep_index,
        "bangumi: TV subject resolved"
    );
    if !data.series_id.is_empty()
        && let Err(e) =
            cache.insert(&data.series_id, season, ep_index, id, cache_path)
    {
        warn!("bangumi: subject cache write failed: {e}");
    }
    Ok(Some(BangumiTarget::auto(id)))
}

/// Whether any of `item_genres` matches the `|`-separated `pattern`.
///
/// Matching is case-insensitive substring on each alternative. An empty pattern
/// allows everything; an item with no genres is allowed (the genre data is
/// simply unavailable, not a negative signal).
fn genres_match(item_genres: &[String], pattern: &str) -> bool {
    let alternatives: Vec<String> = pattern
        .split('|')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if alternatives.is_empty() || item_genres.is_empty() {
        return true;
    }
    item_genres.iter().any(|g| {
        let g = g.to_lowercase();
        alternatives.iter().any(|a| g.contains(a))
    })
}

/// Returns `true` when `netloc` matches the comma-separated `enable_host`
/// keyword list. An empty list disables the feature (returns `false`).
///
/// A standalone `.` token is a wildcard meaning "every host", checked first so
/// its presence anywhere in the list short-circuits to enabled regardless of
/// the other keywords. Otherwise each non-empty keyword is matched as a
/// substring of `netloc`.
fn host_enabled(netloc: &str, enable_host: &str) -> bool {
    let mut keywords = enable_host
        .split(',')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .peekable();
    // Empty list → feature disabled.
    if keywords.peek().is_none() {
        return false;
    }
    // Wildcard has priority: any standalone "." enables every host.
    let keywords: Vec<&str> = keywords.collect();
    if keywords.contains(&".") {
        return true;
    }
    keywords.iter().any(|&k| netloc.contains(k))
}

/// Local selection page play entry: synthesized ReceivedData payload.
pub(crate) fn play_local_payload(
    state: &SharedState,
    payload: serde_json::Value,
) -> Result<(), (u16, String)> {
    if state.active_players.load(Ordering::Acquire) > 0 {
        return Err((409, "播放器正在运行，先关闭当前播放再点播".to_owned()));
    }
    let received: ReceivedData = serde_json::from_value(payload)
        .map_err(|e| (500, format!("播放启动失败，看本地日志: {e}")))?;
    reload_config(state);
    tokio::spawn(start_emby_play(state.clone(), received));
    Ok(())
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use etlp_core::{PlaybackData, Server};
    use tower::ServiceExt as _;

    use crate::router::{ROUTE_EMBY, ROUTE_ETLP, ROUTE_PLEX, build_router};
    use crate::state::test_helpers::test_state;

    #[test]
    fn host_enabled_matches_keywords() {
        // Empty list disables the feature.
        assert!(!super::host_enabled("emby.example.com:8096", ""));
        assert!(!super::host_enabled("emby.example.com:8096", "  ,  "));
        // A lone dot enables everything.
        assert!(super::host_enabled("anything", "."));
        // The dot wildcard has priority even mixed with non-matching keywords.
        assert!(super::host_enabled("10.0.0.1:8096", "localhost, ., foo"));
        // A keyword that merely contains a dot is NOT the wildcard.
        assert!(!super::host_enabled("10.0.0.1:8096", "192.168."));
        // Comma-separated keywords match as substrings, ignoring whitespace.
        assert!(super::host_enabled(
            "192.168.1.10:8096",
            "localhost, 192.168."
        ));
        assert!(!super::host_enabled("10.0.0.1:8096", "localhost, 192.168."));
    }

    #[test]
    fn genres_match_gates_title_fallback() {
        let anime = vec!["动画".to_owned(), "奇幻".to_owned()];
        let live = vec!["剧情".to_owned(), "犯罪".to_owned()];
        // Default anime pattern matches an anime item.
        assert!(super::genres_match(&anime, "动画|anime"));
        // Case-insensitive substring on each alternative.
        assert!(super::genres_match(&["Anime".to_owned()], "动画|anime"));
        // Non-anime genres are rejected.
        assert!(!super::genres_match(&live, "动画|anime"));
        // Empty pattern allows everything.
        assert!(super::genres_match(&live, ""));
        // Missing genre data is not a negative signal -> allowed.
        assert!(super::genres_match(&[], "动画|anime"));
    }

    #[tokio::test]
    async fn emby_route_returns_200() {
        let (state, _dir) = test_state();
        let app = build_router(state);
        let body = serde_json::json!({
            "playbackUrl":
                "http://emby:8096/emby/Items/1/PlaybackInfo?X-Emby-Token=tok",
            "ApiClient": {
                "_serverAddress": "http://emby:8096",
                "_serverVersion": "4.9"
            },
            "request": {"headers": {}},
            "playbackData": {"PlaySessionId": "s1", "MediaSources": []},
            "extraData": {
                "mainEpInfo": {"Id": "1"},
                "episodesInfo": [],
                "playlistInfo": []
            },
            "mountDiskEnable": "false"
        });
        let req = Request::builder()
            .method(Method::POST)
            .uri(ROUTE_EMBY)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn etlp_route_returns_200() {
        let (state, _dir) = test_state();
        let app = build_router(state);
        let body = serde_json::json!({
            "playbackUrl":
                "http://emby:8096/emby/Items/1/PlaybackInfo?X-Emby-Token=tok",
            "ApiClient": {
                "_serverAddress": "http://emby:8096",
                "_serverVersion": "4.9"
            },
            "request": {"headers": {}},
            "playbackData": {"PlaySessionId": "s1", "MediaSources": []},
            "extraData": {
                "mainEpInfo": {"Id": "1"},
                "episodesInfo": [],
                "playlistInfo": []
            },
            "mountDiskEnable": "false"
        });
        let req = Request::builder()
            .method(Method::POST)
            .uri(ROUTE_ETLP)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn plex_route_returns_200() {
        let (state, _dir) = test_state();
        let app = build_router(state);
        let body = serde_json::json!({
            "playbackUrl":
                "http://plex:32400/library/metadata/42?X-Plex-Token=t",
            "mountDiskEnable": "false",
            "playbackData": {"MediaContainer": {"Metadata": []}}
        });
        let req = Request::builder()
            .method(Method::POST)
            .uri(ROUTE_PLEX)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn show_task_manager_returns_200() {
        let (state, _dir) = test_state();
        let app = build_router(state);
        let body = serde_json::json!({
            "showTaskManager": true,
            "playbackUrl": "",
            "playbackData": {"PlaySessionId": "", "MediaSources": []},
            "extraData": {},
            "mountDiskEnable": "false"
        });
        let req = Request::builder()
            .method(Method::POST)
            .uri(ROUTE_EMBY)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[test]
    fn trakt_ids_from_provider_map_handles_case_and_parsing() {
        let mut map = std::collections::BTreeMap::new();
        map.insert("tvdb".to_string(), "12016785".to_string());
        map.insert("TMDB".to_string(), "7906158".to_string());
        map.insert("iMDb".to_string(), "tt48391161".to_string());
        map.insert("extra".to_string(), "foo".to_string());

        let ids = super::trakt_ids_from_provider_map(&map);
        assert_eq!(ids.tvdb, Some(12016785));
        assert_eq!(ids.tmdb, Some(7906158));
        assert_eq!(ids.imdb.as_deref(), Some("tt48391161"));
    }

    #[tokio::test]
    async fn build_trakt_item_prefers_episode_provider_ids() {
        let (state, _dir) = test_state();
        let mut data = PlaybackData {
            server: Server::Emby,
            series_id: "1910".into(),
            season_number: Some(2),
            index: Some(2),
            ..PlaybackData::default()
        };
        data.provider_ids
            .insert("Tvdb".to_string(), "12016785".to_string());

        let mut cache = super::ShowIdsCache::new();
        let item = super::build_trakt_item(
            &state,
            etlp_sync::TraktItemKind::Episode,
            &data,
            &mut cache,
        )
        .await
        .expect("should produce a trakt history item");

        assert_eq!(item.kind, etlp_sync::TraktItemKind::Episode);
        assert_eq!(item.ids.tvdb, Some(12016785));
        // Episode-level provider ids resolve without season/episode hierarchy.
        assert!(item.episode.is_none());
    }

    #[test]
    fn collect_not_found_episode_matches_filters_deduplicates_and_tracks_unmatched()
     {
        let items = vec![
            // 0: episode-id item (will match tvdb)
            etlp_sync::TraktHistoryItem {
                kind: etlp_sync::TraktItemKind::Episode,
                ids: etlp_sync::TraktIds {
                    tvdb: Some(12083163),
                    imdb: Some("tt53127081".into()),
                    ..Default::default()
                },
                episode: None,
                watched_at: None,
            },
            // 1: duplicate episode-id item (also matches tvdb)
            etlp_sync::TraktHistoryItem {
                kind: etlp_sync::TraktItemKind::Episode,
                ids: etlp_sync::TraktIds {
                    tvdb: Some(12083163),
                    ..Default::default()
                },
                episode: None,
                watched_at: None,
            },
            // 2: already show+episode (must NOT be retried even if ids overlap)
            etlp_sync::TraktHistoryItem {
                kind: etlp_sync::TraktItemKind::Episode,
                ids: etlp_sync::TraktIds {
                    tvdb: Some(12083163),
                    ..Default::default()
                },
                episode: Some(etlp_sync::TraktEpisode {
                    season: 1,
                    number: 25,
                }),
                watched_at: None,
            },
            // 3: movie (must NOT be retried)
            etlp_sync::TraktHistoryItem {
                kind: etlp_sync::TraktItemKind::Movie,
                ids: etlp_sync::TraktIds {
                    imdb: Some("tt53127081".into()),
                    ..Default::default()
                },
                episode: None,
                watched_at: None,
            },
        ];

        let resp = serde_json::json!({
            "added": { "movies": 0, "episodes": 1 },
            "not_found": {
                "movies": [],
                "shows": [],
                "episodes": [
                    { "ids": { "tvdb": 12083163 } },
                    { "ids": { "imdb": "tt53127081" } },
                    { "ids": { "tvdb": 99999999 } }
                ]
            }
        });
        let matches = super::collect_not_found_episode_matches(&items, &resp);
        assert_eq!(matches.indices, vec![0, 1]);
        // The third not_found entry matched nothing even though 2 queued items matched the first.
        assert_eq!(matches.unmatched_nf_eps, 1);

        // Malformed / empty response must not panic.
        let empty = super::collect_not_found_episode_matches(
            &items,
            &serde_json::json!({}),
        );
        assert!(empty.indices.is_empty());
        assert_eq!(empty.unmatched_nf_eps, 0);
    }

    #[test]
    fn build_backfill_episode_items_prefers_episode_ids_with_show_fallback() {
        let show_ids = etlp_sync::TraktIds {
            tvdb: Some(459627),
            ..Default::default()
        };
        let mut ep25_ids = std::collections::BTreeMap::new();
        ep25_ids.insert("Tvdb".to_string(), "12083163".to_string());
        ep25_ids.insert("Imdb".to_string(), "tt53127081".to_string());

        let ep25 = super::PlayedEpisode {
            index: 25,
            provider_ids: ep25_ids,
            premiere_date: None,
        };
        let ep26_no_ids = super::PlayedEpisode {
            index: 26,
            provider_ids: std::collections::BTreeMap::new(),
            premiere_date: None,
        };
        let ep_invalid = super::PlayedEpisode {
            index: -1,
            provider_ids: std::collections::BTreeMap::new(),
            premiere_date: None,
        };
        let refs = vec![&ep25, &ep26_no_ids, &ep_invalid];
        let items = super::build_backfill_episode_items(
            &PlaybackData::default(),
            &show_ids,
            1,
            &refs,
        );

        assert_eq!(items.len(), 2);

        let entry25 = items.first().expect("should contain ep25");
        assert_eq!(entry25.primary.ids.tvdb, Some(12083163));
        assert_eq!(entry25.primary.ids.imdb.as_deref(), Some("tt53127081"));
        assert!(entry25.primary.episode.is_none());
        let fb25 = entry25
            .fallback
            .as_ref()
            .expect("ep25 should carry show+episode fallback");
        assert_eq!(fb25.ids.tvdb, Some(459627));
        let fb25_ep = fb25.episode.expect("ep25 fallback should carry episode");
        assert_eq!((fb25_ep.season, fb25_ep.number), (1, 25));

        let entry26 = items.get(1).expect("should contain ep26");
        assert_eq!(entry26.primary.ids.tvdb, Some(459627));
        let ep26_ep = entry26
            .primary
            .episode
            .expect("ep26 should carry show+episode locator");
        assert_eq!((ep26_ep.season, ep26_ep.number), (1, 26));
        assert!(entry26.fallback.is_none());
    }

    #[test]
    fn history_response_detects_partial_batch_not_found() {
        let resp = serde_json::json!({
            "added": { "movies": 0, "episodes": 1 },
            "not_found": {
                "movies": [],
                "shows": [{ "ids": { "tvdb": 459627 } }],
                "episodes": []
            }
        });
        assert_eq!(super::history_added_counts(&resp), (1, 0));
        assert!(super::has_any_not_found(&resp));

        let clean = serde_json::json!({
            "added": { "movies": 0, "episodes": 1 },
            "not_found": {
                "movies": [],
                "shows": [],
                "seasons": [],
                "episodes": []
            }
        });
        assert!(!super::has_any_not_found(&clean));

        let seasons_nf = serde_json::json!({
            "added": { "movies": 0, "episodes": 1 },
            "not_found": {
                "movies": [],
                "shows": [],
                "seasons": [{ "ids": { "tvdb": 999 } }],
                "episodes": []
            }
        });
        assert!(super::has_any_not_found(&seasons_nf));
    }

    #[tokio::test]
    async fn add_history_with_fallback_retries_once_on_not_found_episodes()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sync/history"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "episodes": [{ "ids": { "tvdb": 12083163, "imdb": "tt53127081" } }]
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "added": { "movies": 0, "episodes": 0 },
                "not_found": {
                    "movies": [],
                    "shows": [],
                    "episodes": [{ "ids": { "tvdb": 12083163, "imdb": "tt53127081" } }]
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/sync/history"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "shows": [{
                    "ids": { "tvdb": 459627 },
                    "seasons": [{ "number": 1, "episodes": [{ "number": 25 }] }]
                }]
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                serde_json::json!({
                    "added": { "movies": 0, "episodes": 0 },
                    "not_found": {
                        "movies": [],
                        "shows": [{ "ids": { "tvdb": 459627 } }],
                        "episodes": []
                    }
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let (state, dir) = test_state();
        let token_path = dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        let api = etlp_sync::TraktApi::new(
            "cid",
            "csec",
            "user",
            &token_path,
            server.uri(),
            etlp_sync::SyncProxy::default(),
        )?;

        let data = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: "emby.test".into(),
            series_id: "99".into(),
            season_number: Some(1),
            index: Some(25),
            media_title: "Test S1E25".into(),
            ..PlaybackData::default()
        };
        let queued = vec![(
            &data,
            etlp_sync::TraktHistoryItem {
                kind: etlp_sync::TraktItemKind::Episode,
                ids: etlp_sync::TraktIds {
                    tvdb: Some(12083163),
                    imdb: Some("tt53127081".into()),
                    ..Default::default()
                },
                episode: None,
                watched_at: None,
            },
        )];
        let mut cache = super::ShowIdsCache::new();
        cache.insert(
            (
                "emby".into(),
                "http".into(),
                "emby.test".into(),
                "".into(),
                "99".into(),
            ),
            Some(etlp_sync::TraktIds {
                tvdb: Some(459627),
                ..Default::default()
            }),
        );

        super::add_history_with_fallback(&state, &api, &queued, &mut cache)
            .await;
        Ok(())
    }

    #[tokio::test]
    async fn add_backfill_history_with_fallback_retries_once_without_emby_lookup()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sync/history"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "episodes": [{ "ids": { "tvdb": 12083163 } }]
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                serde_json::json!({
                    "added": { "movies": 0, "episodes": 0 },
                    "not_found": {
                        "movies": [],
                        "shows": [],
                        "episodes": [{ "ids": { "tvdb": 12083163 } }]
                    }
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/sync/history"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "shows": [{
                    "ids": { "tvdb": 459627 },
                    "seasons": [{ "number": 1, "episodes": [{ "number": 25 }] }]
                }]
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                serde_json::json!({
                    "added": { "movies": 0, "episodes": 1 },
                    "not_found": { "movies": [], "shows": [], "episodes": [] }
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let (_state, dir) = test_state();
        let token_path = dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        let api = etlp_sync::TraktApi::new(
            "cid",
            "csec",
            "user",
            &token_path,
            server.uri(),
            etlp_sync::SyncProxy::default(),
        )?;

        let show_ids = etlp_sync::TraktIds {
            tvdb: Some(459627),
            ..Default::default()
        };
        let mut ep25_ids = std::collections::BTreeMap::new();
        ep25_ids.insert("Tvdb".to_string(), "12083163".to_string());
        let ep25 = super::PlayedEpisode {
            index: 25,
            provider_ids: ep25_ids,
            premiere_date: None,
        };
        let entries = super::build_backfill_episode_items(
            &PlaybackData::default(),
            &show_ids,
            1,
            &[&ep25],
        );

        super::add_backfill_history_with_fallback(&api, &entries).await;
        Ok(())
    }

    #[tokio::test]
    async fn add_backfill_history_partial_not_found_retries_only_unmatched_episode()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sync/history"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "episodes": [
                    { "ids": { "tvdb": 12071714 } },
                    { "ids": { "tvdb": 12083163 } }
                ]
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                serde_json::json!({
                    "added": { "movies": 0, "episodes": 1 },
                    "not_found": {
                        "movies": [],
                        "shows": [],
                        "seasons": [],
                        "episodes": [{ "ids": { "tvdb": 12083163 } }]
                    }
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/sync/history"))
            .and(wiremock::matchers::body_json(serde_json::json!({
                "movies": [],
                "episodes": [],
                "shows": [{
                    "ids": { "tvdb": 459627 },
                    "seasons": [{ "number": 1, "episodes": [{ "number": 25 }] }]
                }]
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                serde_json::json!({
                    "added": { "movies": 0, "episodes": 1 },
                    "not_found": {
                        "movies": [],
                        "shows": [],
                        "seasons": [],
                        "episodes": []
                    }
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let (_state, dir) = test_state();
        let token_path = dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        let api = etlp_sync::TraktApi::new(
            "cid",
            "csec",
            "user",
            &token_path,
            server.uri(),
            etlp_sync::SyncProxy::default(),
        )?;

        let show_ids = etlp_sync::TraktIds {
            tvdb: Some(459627),
            ..Default::default()
        };
        let mut ep24_ids = std::collections::BTreeMap::new();
        ep24_ids.insert("Tvdb".to_string(), "12071714".to_string());
        let ep24 = super::PlayedEpisode {
            index: 24,
            provider_ids: ep24_ids,
            premiere_date: None,
        };
        let mut ep25_ids = std::collections::BTreeMap::new();
        ep25_ids.insert("Tvdb".to_string(), "12083163".to_string());
        let ep25 = super::PlayedEpisode {
            index: 25,
            provider_ids: ep25_ids,
            premiere_date: None,
        };
        let entries = super::build_backfill_episode_items(
            &PlaybackData::default(),
            &show_ids,
            1,
            &[&ep24, &ep25],
        );

        super::add_backfill_history_with_fallback(&api, &entries).await;
        Ok(())
    }

    #[tokio::test]
    async fn scrobble_stop_with_fallback_retries_on_404_only()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/scrobble/stop"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "episode": { "ids": { "tvdb": 12083164 } }
            })))
            .respond_with(ResponseTemplate::new(404).set_body_json(
                serde_json::json!({ "error": "item_not_found" }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/scrobble/stop"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "show": { "ids": { "tvdb": 459627 } },
                "episode": { "season": 1, "number": 26 },
                "progress": 7.5
            })))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "action": "pause" })),
            )
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/scrobble/stop"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "episode": { "ids": { "tvdb": 99999 } }
            })))
            .respond_with(ResponseTemplate::new(422).set_body_string("bad"))
            .expect(1)
            .mount(&server)
            .await;

        let (state, dir) = test_state();
        let token_path = dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        let api = etlp_sync::TraktApi::new(
            "cid",
            "csec",
            "user",
            &token_path,
            server.uri(),
            etlp_sync::SyncProxy::default(),
        )?;

        let data = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: "emby.test".into(),
            series_id: "99".into(),
            season_number: Some(1),
            index: Some(26),
            media_title: "Test S1E26".into(),
            ..PlaybackData::default()
        };
        let mut cache = super::ShowIdsCache::new();
        cache.insert(
            (
                "emby".into(),
                "http".into(),
                "emby.test".into(),
                "".into(),
                "99".into(),
            ),
            Some(etlp_sync::TraktIds {
                tvdb: Some(459627),
                ..Default::default()
            }),
        );

        let ep_404 = etlp_sync::TraktHistoryItem {
            kind: etlp_sync::TraktItemKind::Episode,
            ids: etlp_sync::TraktIds {
                tvdb: Some(12083164),
                ..Default::default()
            },
            episode: None,
            watched_at: None,
        };
        super::scrobble_stop_with_fallback(
            &state, &api, &data, &ep_404, 7.5, &mut cache,
        )
        .await;

        let ep_422 = etlp_sync::TraktHistoryItem {
            kind: etlp_sync::TraktItemKind::Episode,
            ids: etlp_sync::TraktIds {
                tvdb: Some(99999),
                ..Default::default()
            },
            episode: None,
            watched_at: None,
        };
        super::scrobble_stop_with_fallback(
            &state, &api, &data, &ep_422, 7.5, &mut cache,
        )
        .await;
        Ok(())
    }

    #[tokio::test]
    async fn show_ids_cache_isolates_different_servers_with_same_series_id() {
        let (state, _dir) = test_state();
        let mut cache = super::ShowIdsCache::new();
        cache.insert(
            (
                "emby".into(),
                "http".into(),
                "server-a.test".into(),
                "".into(),
                "1".into(),
            ),
            Some(etlp_sync::TraktIds {
                tvdb: Some(111),
                ..Default::default()
            }),
        );
        cache.insert(
            (
                "emby".into(),
                "http".into(),
                "server-b.test".into(),
                "".into(),
                "1".into(),
            ),
            Some(etlp_sync::TraktIds {
                tvdb: Some(222),
                ..Default::default()
            }),
        );

        let data_a = PlaybackData {
            scheme: "http".into(),
            netloc: "server-a.test".into(),
            series_id: "1".into(),
            ..PlaybackData::default()
        };
        let data_b = PlaybackData {
            scheme: "http".into(),
            netloc: "server-b.test".into(),
            series_id: "1".into(),
            ..PlaybackData::default()
        };

        assert_eq!(
            super::fetch_series_trakt_ids_cached(&state, &data_a, &mut cache)
                .await
                .and_then(|i| i.tvdb),
            Some(111)
        );
        assert_eq!(
            super::fetch_series_trakt_ids_cached(&state, &data_b, &mut cache)
                .await
                .and_then(|i| i.tvdb),
            Some(222)
        );
    }

    #[tokio::test]
    async fn show_ids_cache_does_not_cache_transient_failure_and_isolates_accounts()
     {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let netloc = server
            .uri()
            .strip_prefix("http://")
            .expect("wiremock uri")
            .to_owned();
        let (state, _dir) = test_state();
        let mut cache = super::ShowIdsCache::new();
        let data = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: netloc.clone(),
            user_id: "U1".into(),
            series_id: "99".into(),
            ..PlaybackData::default()
        };

        // Transient failure: not cached, so the retry below can succeed.
        Mock::given(method("GET"))
            .and(path("/emby/Users/U1/Items/99"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&server)
            .await;
        assert!(
            super::fetch_series_trakt_ids_cached(&state, &data, &mut cache)
                .await
                .is_none()
        );
        assert!(cache.is_empty(), "failure must not be cached");
        server.reset().await;

        Mock::given(method("GET"))
            .and(path("/emby/Users/U1/Items/99"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "Id": "99", "Type": "Series",
                    "ProviderIds": { "Tvdb": "111" }
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(
            super::fetch_series_trakt_ids_cached(&state, &data, &mut cache)
                .await
                .and_then(|i| i.tvdb),
            Some(111)
        );
        // Cached now: a second call must not hit the server again.
        assert_eq!(
            super::fetch_series_trakt_ids_cached(&state, &data, &mut cache)
                .await
                .and_then(|i| i.tvdb),
            Some(111)
        );

        // A different account on the same host/series is a different key.
        Mock::given(method("GET"))
            .and(path("/emby/Users/U2/Items/99"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "Id": "99", "Type": "Series",
                    "ProviderIds": { "Tvdb": "222" }
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let data_u2 = PlaybackData {
            user_id: "U2".into(),
            ..data.clone()
        };
        assert_eq!(
            super::fetch_series_trakt_ids_cached(&state, &data_u2, &mut cache)
                .await
                .and_then(|i| i.tvdb),
            Some(222)
        );

        // Permanent client error: cached as no-id, so same-series entries
        // do not each re-request within one sync.
        server.reset().await;
        let data_404 = PlaybackData {
            series_id: "404".into(),
            ..data.clone()
        };
        Mock::given(method("GET"))
            .and(path("/emby/Users/U1/Items/404"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        assert!(
            super::fetch_series_trakt_ids_cached(&state, &data_404, &mut cache)
                .await
                .is_none()
        );
        assert!(
            super::fetch_series_trakt_ids_cached(&state, &data_404, &mut cache)
                .await
                .is_none()
        );
    }

    #[test]
    fn compute_season_same_day_ranks_counts_all_and_deduplicates() {
        let season_dates = vec![
            // Out-of-order, multi-version duplicate for E01, 3 eps on 06-01.
            (3, Some("2024-06-01T00:00:00.0000000Z")),
            (1, Some("2024-06-01T00:00:00.0000000Z")),
            (1, Some("2024-06-01T00:00:00.0000000Z")),
            (2, Some("2024-06-01T00:00:00.0000000Z")),
            (4, Some("2024-06-08T00:00:00.0000000Z")),
            (5, None),
            (0, Some("2024-06-01T00:00:00.0000000Z")),
        ];
        let ranks = super::compute_season_same_day_ranks(&season_dates);
        assert_eq!(ranks.get(&1), Some(&0));
        assert_eq!(ranks.get(&2), Some(&1));
        assert_eq!(ranks.get(&3), Some(&2));
        assert_eq!(ranks.get(&4), Some(&0));
        assert_eq!(ranks.get(&5), None);
        assert_eq!(ranks.get(&0), None);
    }

    #[test]
    fn next_phase2_anchor_respects_history_follow_and_cross_arc_sessions() {
        let mut pending: std::collections::BTreeMap<i64, Option<String>> = (1
            ..=12)
            .map(|i| (i, Some("2024-06-01".to_owned())))
            .collect();
        let completed: std::collections::HashSet<i64> =
            [12, 13].into_iter().collect();

        // history_follow = true: picks earliest remaining episode (1).
        assert_eq!(
            super::next_phase2_anchor(&pending, true, &completed),
            Some(1)
        );

        // history_follow = false: picks E12 (completed in this session) while
        // leaving E01..E11 in `pending` so E12's collection can backfill them.
        assert_eq!(
            super::next_phase2_anchor(&pending, false, &completed),
            Some(12)
        );

        // After E12's collection (E05..E12) is consumed, only untouched earlier
        // collection episodes (E01..E04) remain → stops when history_follow=false.
        for i in 5..=12 {
            pending.remove(&i);
        }
        assert_eq!(
            super::next_phase2_anchor(&pending, false, &completed),
            None
        );
        assert_eq!(
            super::next_phase2_anchor(&pending, true, &completed),
            Some(1)
        );

        // Empty season_completed with history_follow = false: never opens Phase 2.
        let empty: std::collections::HashSet<i64> =
            std::collections::HashSet::new();
        assert_eq!(super::next_phase2_anchor(&pending, false, &empty), None);
    }

    fn make_ep(id: &str, idx: i64) -> PlaybackData {
        PlaybackData {
            item_id: id.into(),
            index: Some(idx),
            media_title: format!("Ep {idx}"),
            media_path: format!("http://emby/videos/{id}/original.mkv"),
            ..PlaybackData::default()
        }
    }

    #[test]
    fn compute_playlist_window_starts_at_current_episode() {
        let eps: Vec<PlaybackData> =
            (1..=6).map(|i| make_ep(&format!("id-{i}"), i)).collect();

        // Middle episode (E03, idx=2) with limit=4: window is
        // [E03, E04, E05, E06]; earlier episodes never appear,
        // so nothing can be inserted before the current one.
        let w = super::compute_playlist_window(&eps, 2, 4);
        let ids: Vec<&str> =
            w.windowed.iter().map(|e| e.item_id.as_str()).collect();
        assert_eq!(ids, vec!["id-3", "id-4", "id-5", "id-6"]);
        assert_eq!(w.after.len(), 3);

        // Near-end episode (E05, idx=4) with limit=4: the
        // window is just [E05, E06], not backfilled with
        // earlier episodes to fill the limit.
        let w = super::compute_playlist_window(&eps, 4, 4);
        let ids: Vec<&str> =
            w.windowed.iter().map(|e| e.item_id.as_str()).collect();
        assert_eq!(ids, vec!["id-5", "id-6"]);
        assert_eq!(w.after.len(), 1);

        // Resumed second episode (idx=1), unlimited: E01 is
        // absent, current episode is playlist index 0.
        let w = super::compute_playlist_window(&eps, 1, usize::MAX);
        assert_eq!(
            w.windowed.first().map(|e| e.item_id.as_str()),
            Some("id-2")
        );
        assert_eq!(w.windowed.len(), 5);
    }

    #[test]
    fn compute_playlist_window_handles_empty_and_clamps() {
        let empty = super::compute_playlist_window(&[], 0, 10);
        assert!(empty.windowed.is_empty());
        assert!(empty.after.is_empty());

        // Out-of-range cur_idx clamps to the last episode.
        let eps: Vec<PlaybackData> =
            (1..=3).map(|i| make_ep(&format!("id-{i}"), i)).collect();
        let w = super::compute_playlist_window(&eps, 99, 10);
        assert_eq!(w.windowed.len(), 1);
        assert_eq!(
            w.windowed.first().map(|e| e.item_id.as_str()),
            Some("id-3")
        );
        assert!(w.after.is_empty());
    }

    #[test]
    fn build_m3u8_content_sanitizes_newlines() {
        let mut ep = make_ep("1", 1);
        ep.media_title = "Show\r\nEp 1".into();
        let m3u8 = super::build_m3u8_content(&[ep]);
        assert_eq!(
            m3u8,
            "#EXTM3U\n#EXTINF:-1,Show  Ep 1\nhttp://emby/videos/1/original.mkv\n"
        );
    }

    #[tokio::test]
    async fn build_emby_playlist_caches_legacy_server_and_skips_second_probe()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let alt_hits = Arc::new(AtomicUsize::new(0));
        let plain_hits = Arc::new(AtomicUsize::new(0));
        let alt_hits_c = Arc::clone(&alt_hits);
        let plain_hits_c = Arc::clone(&plain_hits);

        // Legacy Emby server: returns two items sharing the same IndexNumber
        // (one-item-per-version shape), which triggers `looks_like_legacy_shape`.
        let legacy_body = serde_json::json!({
            "Items": [
                {
                    "Id": "ep1-a",
                    "Name": "Ep 1",
                    "IndexNumber": 1,
                    "ParentIndexNumber": 1,
                    "Path": "/media/ep1-1080p.mkv",
                    "MediaSources": [{
                        "Id": "src1a",
                        "Path": "/media/ep1-1080p.mkv",
                        "Container": "mkv",
                        "MediaStreams": []
                    }]
                },
                {
                    "Id": "ep1-b",
                    "Name": "Ep 1",
                    "IndexNumber": 1,
                    "ParentIndexNumber": 1,
                    "Path": "/media/ep1-4k.mkv",
                    "MediaSources": [{
                        "Id": "src1b",
                        "Path": "/media/ep1-4k.mkv",
                        "Container": "mkv",
                        "MediaStreams": []
                    }]
                }
            ]
        });

        let mock_app = axum::Router::new().route(
            "/emby/Shows/{show_id}/Episodes",
            axum::routing::get(
                move |axum::extract::Query(params): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >| {
                    let alt_hits = Arc::clone(&alt_hits_c);
                    let plain_hits = Arc::clone(&plain_hits_c);
                    let body = legacy_body.clone();
                    async move {
                        let is_alt = params.get("Fields").is_some_and(|f| {
                            f.contains("AlternateMediaSources")
                        });
                        if is_alt {
                            alt_hits.fetch_add(1, Ordering::SeqCst);
                        } else {
                            plain_hits.fetch_add(1, Ordering::SeqCst);
                        }
                        axum::Json(body)
                    }
                },
            ),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let (state, _dir) = test_state();
        let netloc = addr.to_string();
        let data = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: netloc.clone(),
            api_key: "tok".into(),
            user_id: "u1".into(),
            item_id: "ep1-a".into(),
            media_source_id: "src1a".into(),
            file_path: "/media/ep1-1080p.mkv".into(),
            ..PlaybackData::default()
        };
        let received: etlp_media_server::ReceivedData = serde_json::from_value(
            serde_json::json!({
                "playbackUrl": format!("http://{netloc}/emby/Items/ep1-a/PlaybackInfo"),
                "ApiClient": {
                    "_serverAddress": format!("http://{netloc}"),
                    "_serverVersion": "4.8.0.0"
                },
                "extraData": {
                    "mainEpInfo": {
                        "SeriesId": "show1",
                        "SeasonId": "season1",
                        "IndexNumber": 1
                    }
                }
            }),
        )?;
        let parse_cfg = etlp_media_server::EmbyParseConfig::default();

        // First call probes AlternateMediaSources (1 alt + 1 plain) and caches false.
        let first =
            super::build_emby_playlist(&state, &received, &data, &parse_cfg)
                .await;
        assert!(first.is_some());
        assert_eq!(alt_hits.load(Ordering::SeqCst), 1);
        assert_eq!(plain_hits.load(Ordering::SeqCst), 1);
        assert_eq!(state.alt_media_sources_supported(&netloc), Some(false));

        // Second call skips AlternateMediaSources probe (0 alt + 1 plain).
        let second =
            super::build_emby_playlist(&state, &received, &data, &parse_cfg)
                .await;
        assert!(second.is_some());
        assert_eq!(alt_hits.load(Ordering::SeqCst), 1);
        assert_eq!(plain_hits.load(Ordering::SeqCst), 2);

        server_task.abort();
        Ok(())
    }

    #[test]
    fn align_current_episode_entry_preserves_order_and_uses_launched_data()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut ep1 = make_ep("ep1", 1);
        ep1.order = Some(0);
        ep1.media_title = "Show - Ep 1 (static)".into();
        ep1.media_path = "http://emby/videos/ep1/original.mkv".into();
        ep1.total_sec = 1440;
        ep1.season_number = Some(1);
        ep1.premiere_date = Some("2025-01-01".into());
        ep1.provider_ids.insert("Tmdb".into(), "123".into());

        let mut ep2 = make_ep("ep2", 2);
        ep2.order = Some(1);

        let mut launched = make_ep("ep1", 1);
        launched.media_title = "Show - Ep 1 (strm transcode)".into();
        launched.media_path = "http://emby/videos/ep1/stream.m3u8".into();
        launched.start_sec = 120;
        launched.order = None;
        launched.total_sec = 0;

        let mut list = vec![ep1, ep2];
        super::align_current_episode_entry(&mut list, 0, &launched);

        let cur = list.first().ok_or("aligned current episode missing")?;
        assert_eq!(cur.media_title, "Show - Ep 1 (strm transcode)");
        assert_eq!(cur.media_path, "http://emby/videos/ep1/stream.m3u8");
        assert_eq!(cur.start_sec, 120);
        assert_eq!(cur.order, Some(0));
        assert!(cur.is_start_file);
        assert_eq!(cur.total_sec, 1440);
        assert_eq!(cur.season_number, Some(1));
        assert_eq!(cur.premiere_date.as_deref(), Some("2025-01-01"));
        assert_eq!(
            cur.provider_ids.get("Tmdb").map(String::as_str),
            Some("123")
        );
        Ok(())
    }

    #[test]
    fn align_current_episode_entry_does_not_backfill_when_unmatched()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut ep1 = make_ep("ep1", 1);
        ep1.order = Some(0);
        ep1.total_sec = 1440;
        ep1.season_number = Some(1);
        ep1.premiere_date = Some("2025-01-01".into());
        ep1.provider_ids.insert("Tmdb".into(), "123".into());

        let mut special = PlaybackData {
            item_id: "sp0".into(),
            media_title: "Show - Special".into(),
            media_path: "http://emby/videos/sp0/original.mkv".into(),
            total_sec: 0,
            ..PlaybackData::default()
        };
        special.index = None;

        let mut list = vec![ep1];
        super::align_current_episode_entry(&mut list, 0, &special);

        let cur = list.first().ok_or("aligned current episode missing")?;
        assert_eq!(cur.item_id, "sp0");
        assert_eq!(cur.order, Some(0));
        assert!(cur.is_start_file);
        assert_eq!(cur.index, None);
        assert_eq!(cur.season_number, None);
        assert_eq!(cur.premiere_date, None);
        assert!(cur.provider_ids.is_empty());
        assert_eq!(cur.total_sec, 0);
        Ok(())
    }

    #[test]
    fn retain_backfill_not_in_current_drops_same_batch_episodes() {
        let show_ids = etlp_sync::TraktIds {
            tvdb: Some(459627),
            ..Default::default()
        };
        let anchor = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: "emby:8096".into(),
            user_id: "u1".into(),
            series_id: "show1".into(),
            season_number: Some(1),
            index: Some(6),
            ..Default::default()
        };
        let ep = |index: i64| super::PlayedEpisode {
            index,
            provider_ids: std::collections::BTreeMap::new(),
            premiere_date: None,
        };
        // Backfill queued from the E6 anchor lists E4 and E5; E5 was also
        // completed in this batch and is already a current item.
        let mut backfill = super::build_backfill_episode_items(
            &anchor,
            &show_ids,
            1,
            &[&ep(4), &ep(5)],
        );
        let mut ep5_data = anchor.clone();
        ep5_data.index = Some(5);
        let current = vec![(
            &ep5_data,
            etlp_sync::TraktHistoryItem {
                kind: etlp_sync::TraktItemKind::Episode,
                ids: show_ids.clone(),
                episode: Some(etlp_sync::TraktEpisode {
                    season: 1,
                    number: 5,
                }),
                watched_at: None,
            },
        )];
        super::retain_backfill_not_in_current(&mut backfill, &current);
        assert_eq!(backfill.len(), 1);
        assert_eq!(
            backfill.first().map(|e| e.identity.6),
            Some(4),
            "only E4 remains for backfill"
        );

        // Same episode under a different account must not de-duplicate:
        // the identity carries user_id (and server kind).
        let mut backfill = super::build_backfill_episode_items(
            &anchor,
            &show_ids,
            1,
            &[&ep(5)],
        );
        let mut other_user = ep5_data.clone();
        other_user.user_id = "u2".into();
        let current_other = vec![(
            &other_user,
            etlp_sync::TraktHistoryItem {
                kind: etlp_sync::TraktItemKind::Episode,
                ids: show_ids,
                episode: Some(etlp_sync::TraktEpisode {
                    season: 1,
                    number: 5,
                }),
                watched_at: None,
            },
        )];
        super::retain_backfill_not_in_current(&mut backfill, &current_other);
        assert_eq!(backfill.len(), 1);
    }

    #[tokio::test]
    async fn shared_show_ids_cache_hit_skips_media_server_lookup() {
        let (state, _dir) = test_state();
        let data = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: "127.0.0.1:1".into(),
            user_id: "u1".into(),
            series_id: "show1".into(),
            ..Default::default()
        };
        // Seed a fresh positive entry; the netloc points nowhere, so any
        // media-server lookup would fail transiently and return None.
        if let Ok(mut map) = state.trakt_show_ids.write() {
            map.insert(
                super::show_ids_cache_key(&data),
                (
                    etlp_sync::TraktIds {
                        tmdb: Some(42),
                        ..Default::default()
                    },
                    std::time::Instant::now(),
                ),
            );
        }
        let mut cache = super::ShowIdsCache::new();
        let ids =
            super::fetch_series_trakt_ids_cached(&state, &data, &mut cache)
                .await;
        assert_eq!(ids.and_then(|i| i.tmdb), Some(42));
    }

    #[tokio::test]
    async fn fetch_series_trakt_ids_guard_returns_some_none_without_request() {
        let (state, _dir) = test_state();
        // Empty series id on an Emby-like server.
        let empty_id = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: "127.0.0.1:1".into(),
            series_id: String::new(),
            ..Default::default()
        };
        assert!(matches!(
            super::fetch_series_trakt_ids(&state, &empty_id).await,
            Some(None)
        ));
        // Non-Emby-like server with an id.
        let plex = PlaybackData {
            server: Server::Plex,
            scheme: "http".into(),
            netloc: "127.0.0.1:1".into(),
            series_id: "show1".into(),
            ..Default::default()
        };
        assert!(matches!(
            super::fetch_series_trakt_ids(&state, &plex).await,
            Some(None)
        ));
    }

    /// Minimal mock for Bangumi search + TMDB lookups. Counts Bangumi
    /// `/search/subjects` calls so tests can prove no alternate-date retry
    /// happens after a transient error.
    async fn spawn_mock_http_server(
        search_status: u16,
        search_body: &'static str,
        tmdb_ep_air_date: &'static str,
    ) -> Result<
        (String, std::sync::Arc<std::sync::atomic::AtomicUsize>),
        std::io::Error,
    > {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let search_calls = Arc::new(AtomicUsize::new(0));
        let calls_bg = Arc::clone(&search_calls);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let calls_conn = Arc::clone(&calls_bg);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(
                        buf.get(..n).unwrap_or_default(),
                    );
                    let first_line = req.lines().next().unwrap_or("");
                    let (status, body) = if first_line
                        .contains("/search/subjects")
                    {
                        calls_conn.fetch_add(1, Ordering::SeqCst);
                        (search_status, search_body.to_owned())
                    } else if first_line.contains("/episode/") {
                        (200, format!(r#"{{"air_date":"{tmdb_ep_air_date}"}}"#))
                    } else if first_line.contains("/alternative_titles") {
                        (200, r#"{"results":[]}"#.to_owned())
                    } else {
                        (
                                200,
                                r#"{"original_name":"","first_air_date":"2024-05-01","genres":[]}"#
                                    .to_owned(),
                            )
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        Ok((format!("http://{addr}"), search_calls))
    }

    async fn resolve_with_mock(
        search_status: u16,
        search_body: &'static str,
    ) -> Option<(
        Result<Option<super::BangumiTarget>, etlp_sync::SyncError>,
        usize,
    )> {
        let (base_url, search_calls) =
            spawn_mock_http_server(search_status, search_body, "2024-05-01")
                .await
                .ok()?;
        let proxy = etlp_sync::SyncProxy::new(None, None, false);
        let api = etlp_sync::BangumiApi::new(
            "u",
            "t",
            false,
            &base_url,
            etlp_sync::new_bgm_read_cache(),
            proxy.clone(),
        )
        .ok()?;
        let tmdb = etlp_sync::TmdbClient::new("k", &base_url, proxy).ok()?;
        let mut data = PlaybackData {
            item_type: "Episode".into(),
            series_name: "TestSeries".into(),
            season_number: Some(1),
            index: Some(1),
            ..Default::default()
        };
        data.genres.push("Animation".into());
        let mut series_ids = std::collections::BTreeMap::new();
        series_ids.insert("Tmdb".into(), "12345".into());
        let mut cache = etlp_sync::SubjectCache::default();
        let mut scrape_cache = etlp_sync::bangumi_web::ScrapeCache::default();
        let cache_path =
            std::path::PathBuf::from("nonexistent_test_cache.json");
        // DatePreference::Tmdb with a differing Emby date arms the
        // alternate-date retry: it must fire only on Ok(None), never on Err.
        let res = super::resolve_bangumi_subject(
            &api,
            &tmdb,
            &data,
            1,
            Some("2024-05-03".into()),
            Some("2024-05-01".into()),
            true,
            etlp_config::DatePreference::Tmdb,
            "",
            &[],
            &series_ids,
            &mut cache,
            &cache_path,
            &mut scrape_cache,
        )
        .await;
        Some((res, search_calls.load(std::sync::atomic::Ordering::SeqCst)))
    }

    #[tokio::test]
    async fn resolve_bangumi_subject_propagates_transient_err_without_date_retry()
     {
        let Some((res, search_calls)) =
            resolve_with_mock(500, r#"{"title":"Internal Error"}"#).await
        else {
            return;
        };
        assert!(res.is_err(), "transient search failure must propagate");
        assert_eq!(
            search_calls, 1,
            "no alternate-date retry after a transient error"
        );
    }

    #[tokio::test]
    async fn resolve_bangumi_subject_returns_ok_none_on_empty_search() {
        let Some((res, search_calls)) =
            resolve_with_mock(200, r#"{"total":0,"data":[]}"#).await
        else {
            return;
        };
        assert!(matches!(res, Ok(None)), "empty search is a clean miss");
        // Stage 1/2/3 all ran and returned empty cleanly (3 calls; the
        // alternate-date retry hits the scrape cache, same search window).
        assert_eq!(search_calls, 3);
    }

    #[test]
    fn is_same_initial_path_normalizes_separators_in_mount_disk_mode() {
        assert!(super::is_same_initial_path(
            "D:/Anime/S01/E01.mkv",
            r"D:\Anime\S01\E01.mkv",
            true
        ));
        assert!(!super::is_same_initial_path(
            "D:/Anime/S01/E02.mkv",
            r"D:\Anime\S01\E01.mkv",
            true
        ));
        assert!(!super::is_same_initial_path(
            "http://emby/videos/1/original.mkv",
            "http://emby/videos/2/original.mkv",
            false
        ));
    }

    fn history_item(
        kind: etlp_sync::TraktItemKind,
        episode: Option<etlp_sync::TraktEpisode>,
    ) -> etlp_sync::TraktHistoryItem {
        etlp_sync::TraktHistoryItem {
            kind,
            ids: etlp_sync::TraktIds::default(),
            episode,
            watched_at: None,
        }
    }

    #[test]
    fn history_succeeded_blocks_show_locator_on_unmatched_not_found_episode() {
        // A show-locator item whose season/number is invalid on Trakt can
        // surface as an unmatched `not_found` episode; it must not count
        // as accepted (its guard would commit and, with
        // `allow_duplicate = false`, never retry this process run).
        let items = vec![
            history_item(
                etlp_sync::TraktItemKind::Episode,
                Some(etlp_sync::TraktEpisode {
                    season: 1,
                    number: 5,
                }),
            ),
            history_item(etlp_sync::TraktItemKind::Movie, None),
        ];
        let matches = super::NotFoundEpisodeMatches {
            indices: Vec::new(),
            unmatched_nf_eps: 1,
        };
        let resp = serde_json::json!({"added": {"episodes": 0, "movies": 1}});
        let succeeded = super::history_succeeded_indices(
            &items,
            &matches,
            &[],
            None,
            &resp,
        );
        assert_eq!(succeeded, std::collections::HashSet::from([1]));
    }

    #[test]
    fn history_succeeded_retry_requires_clean_fallback() {
        let items = vec![
            history_item(etlp_sync::TraktItemKind::Episode, None),
            history_item(etlp_sync::TraktItemKind::Episode, None),
        ];
        let matches = super::NotFoundEpisodeMatches {
            indices: vec![0, 1],
            unmatched_nf_eps: 0,
        };
        let resp = serde_json::json!({"added": {"episodes": 0}});
        // Dirty or failed retry: no retried item commits.
        for retry_clean in [Some(false), None] {
            let succeeded = super::history_succeeded_indices(
                &items,
                &matches,
                &[0, 1],
                retry_clean,
                &resp,
            );
            assert!(succeeded.is_empty(), "retry_clean={retry_clean:?}");
        }
        // Clean retry: only items that actually got a fallback commit.
        let succeeded = super::history_succeeded_indices(
            &items,
            &matches,
            &[0],
            Some(true),
            &resp,
        );
        assert_eq!(succeeded, std::collections::HashSet::from([0]));
    }

    #[test]
    fn history_succeeded_clean_batch_and_kind_blocking() {
        let items = vec![
            history_item(etlp_sync::TraktItemKind::Movie, None),
            history_item(etlp_sync::TraktItemKind::Episode, None),
            history_item(
                etlp_sync::TraktItemKind::Episode,
                Some(etlp_sync::TraktEpisode {
                    season: 2,
                    number: 3,
                }),
            ),
        ];
        let clean = super::NotFoundEpisodeMatches {
            indices: Vec::new(),
            unmatched_nf_eps: 0,
        };
        let resp = serde_json::json!({"added": {"episodes": 2, "movies": 1}});
        let succeeded =
            super::history_succeeded_indices(&items, &clean, &[], None, &resp);
        assert_eq!(succeeded, std::collections::HashSet::from([0, 1, 2]));

        // Unattributed shows/seasons block only show-locator items;
        // unattributed movies block only movies.
        let resp = serde_json::json!({
            "not_found": {"shows": [{"ids": {}}], "movies": [{"ids": {}}]}
        });
        let succeeded =
            super::history_succeeded_indices(&items, &clean, &[], None, &resp);
        assert_eq!(succeeded, std::collections::HashSet::from([1]));
    }

    #[test]
    fn commit_consumed_sync_guards_commits_only_consumed() {
        let (state, _dir) = test_state();
        let window = std::time::Duration::MAX;
        let mut guards: std::collections::HashMap<
            i64,
            crate::state::SyncGuard,
        > = std::collections::HashMap::new();
        for idx in [5_i64, 6] {
            let guard = state
                .try_begin_sync(&format!("bangumi:test:{idx}"), window)
                .expect("first reservation");
            guards.insert(idx, guard);
        }
        // Episode 5 was consumed (left pending), 6 is still pending.
        let pending_before: std::collections::HashSet<i64> =
            [5, 6].into_iter().collect();
        let pending: std::collections::BTreeMap<i64, Option<String>> =
            [(6, None)].into_iter().collect();
        super::commit_consumed_sync_guards(
            &pending_before,
            &pending,
            &mut guards,
        );
        // Consumed guard committed: its key stays throttled. The pending
        // episode's guard is still held, then rolls back on drop.
        assert!(
            state.try_begin_sync("bangumi:test:5", window).is_none(),
            "consumed episode must stay throttled after commit"
        );
        assert!(state.try_begin_sync("bangumi:test:6", window).is_none());
        drop(guards);
        assert!(
            state.try_begin_sync("bangumi:test:6", window).is_some(),
            "unconsumed episode must be retryable after rollback"
        );
    }
}
