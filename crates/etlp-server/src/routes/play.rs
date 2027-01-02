//! Main ToLocalPlayer route handlers.
//!
//! `POST /embyToLocalPlayer` and `POST /plexToLocalPlayer` are the primary
//! entry points called by the Tampermonkey userscript. Both respond with
//! HTTP 200 immediately and then drive the full play chain in a spawned task.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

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
use etlp_player::{
    DanDanConfig, DanDanHandle, IpcPath, LaunchArgs, LoadMode, LoadOptions,
    MpcHandle, MpvHandle, PlayerHandle, PlayerManager, PotHandle, SyncEntry,
    VlcHandle, resolve_player_executable,
};

use crate::state::SharedState;

/// Monotonically increasing session counter; each `run_player_chain` call gets
/// a unique ID so concurrent sessions write to distinct M3U8 files.
static SESSION_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Allocate the next session id, synchronously seeding the counter
/// past every persisted/live session first (local deviation P2-4).
/// Recovery also bumps the counter, but it runs asynchronously on
/// router build; a play arriving before it finished could allocate
/// id 0 while a persisted orphan session 0 was still recoverable,
/// and the orphan's claim then made the new play stand down.
fn next_session_id(state: &SharedState) -> usize {
    if let Some(max_id) = state.max_active_session_id() {
        SESSION_COUNTER.fetch_max(max_id + 1, Ordering::Relaxed);
    }
    SESSION_COUNTER.fetch_add(1, Ordering::Relaxed)
}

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

    let _ = state.reload_config_from_disk();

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
    let _ = state.reload_config_from_disk();

    let state2 = state.clone();
    tokio::spawn(async move {
        start_plex_play(state2, received).await;
    });

    (StatusCode::OK, Json(json!({"msg": "ok"})))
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

/// Single proxy address for the player: `proxy_http` when set
/// (non-blank), else the legacy `proxy_https`-only value.
fn player_proxy_url(
    proxy_http: Option<&str>,
    proxy_https: Option<&str>,
) -> Option<String> {
    [proxy_http, proxy_https]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())
        .map(str::to_owned)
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
    // mpv only supports a single --http-proxy. Prefer
    // proxy_http, but a legacy config with only proxy_https
    // set must still reach mpv: the API clients route HTTPS
    // through it, and silently playing direct would split the
    // proxy behavior the user configured. Accepted tradeoff
    // (2027-01-02): that single flag also sends mpv's HTTP
    // media and private-network targets through the
    // proxy_https value — mpv has no per-scheme proxy or
    // private-range bypass to mirror the API clients — and
    // the legacy single-sided warning in Settings says so.
    let http_proxy = if cfg.dev.proxy_enabled {
        player_proxy_url(
            cfg.dev.proxy_http.as_deref(),
            cfg.dev.proxy_https.as_deref(),
        )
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

/// Write `content` to an unpredictable O_EXCL temp playlist file.
///
/// The old name embedded only the small-integer session id
/// (`etlp_playlist_{id}_init.m3u8`), so another local process
/// could pre-place a symlink there and redirect the write — the
/// playlist carries stream URLs that may embed an api_key — or
/// read the predictable path while it lives. `tempfile` creates
/// a random name with `O_EXCL` (0600 on Unix); converting to
/// [`tempfile::TempPath`] closes our handle so the player can
/// open the path on Windows too, and dropping it removes the
/// file, preserving the previous cleanup points.
fn write_temp_playlist(content: &str) -> std::io::Result<tempfile::TempPath> {
    write_temp_playlist_in(&std::env::temp_dir(), content)
}

/// [`write_temp_playlist`] in an explicit directory (tests).
fn write_temp_playlist_in(
    dir: &std::path::Path,
    content: &str,
) -> std::io::Result<tempfile::TempPath> {
    use std::io::Write as _;
    let mut file = tempfile::Builder::new()
        .prefix("etlp_playlist_")
        .suffix(".m3u8")
        .tempfile_in(dir)?;
    file.write_all(content.as_bytes())?;
    file.flush()?;
    Ok(file.into_temp_path())
}

/// Write `episodes` to a temp M3U8 and inject them into a running
/// mpv instance via `loadlist`. On success the caller owns the
/// returned [`tempfile::TempPath`] and must keep it alive until
/// the player exits; on failure it is dropped (removed) here and
/// `None` tells the caller to fall back to per-episode loads.
async fn inject_mpv_m3u8(
    client: &etlp_player::MpvClient,
    episodes: &[PlaybackData],
    load_args: &[Value],
) -> Option<tempfile::TempPath> {
    if episodes.is_empty() {
        return None;
    }
    let m3u8 = build_m3u8_content(episodes);
    let m3u8_path = match write_temp_playlist(&m3u8) {
        Ok(path) => path,
        Err(e) => {
            warn!("M3U8 temp write failed ({e})");
            return None;
        }
    };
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
            Some(m3u8_path)
        }
        Err(e) => {
            warn!(path = %m3u8_path.display(), "loadlist failed ({e})");
            None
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
/// `active_players` must be incremented by the caller before invoking.
/// Local deviation: it is decremented exactly once — on early return,
/// or at player exit before the background settlement sync — so the
/// local selector's play gate tracks the player, not the sync. The
/// persisted session is removed only after settlement completes;
/// crash replay of the settlement itself comes from the persisted
/// settlement intent, not from the session file (see
/// `SettlementIntent`).
/// `session_id` is generated by the caller and used for metrics
/// correlation. Temp M3U8 playlists use unpredictable names (see
/// [`write_temp_playlist`]), never the session id.
async fn run_player_chain(
    state: SharedState,
    mut data: PlaybackData,
    pending_playlist: PendingPlaylist,
    session_id: usize,
    mut metrics: PlayMetrics,
) {
    let chain_start = std::time::Instant::now();
    // Temp playlists are kept alive until the player exits (the
    // player reads them by path); dropping the TempPaths at the
    // cleanup points below removes the files.
    let mut temp_m3u8_paths: Vec<tempfile::TempPath> = Vec::new();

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
        let init_m3u8 = build_m3u8_content(std::slice::from_ref(&data));
        match write_temp_playlist(&init_m3u8) {
            Ok(init_path) => {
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
    // Local deviation (P2-4): claim the live session *before*
    // spawn. Previously the claim ran after spawn, so a collision
    // (static IPC pipe still held through the previous session's
    // writeback, restart session-id reuse, dynamic pipe-slot
    // rotation) left a freshly spawned player playing with no
    // progress loop, settlement, or record — an orphan. Now the
    // pipe path is pre-generated and claimed up front: dynamic
    // slots retry the next slot on collision, a static-pipe
    // collision refuses the spawn (starting mpv on the owner's
    // pipe would hijack their IPC anyway), and the pipe half is
    // released at player exit (below) so the next play is not
    // blocked by writeback.
    let (mut live_claim, claimed_ipc_path) = if kind.is_mpv_family() {
        let attempts = if cfg.static_ipc.is_some() { 1 } else { 25 };
        let mut claimed = None;
        let mut last_collision = crate::state::ClaimCollision::IpcPipe;
        for _ in 0..attempts {
            let path = match &cfg.static_ipc {
                Some(p) => IpcPath::from_static(p.clone()).path,
                None => IpcPath::generate().path,
            };
            match crate::state::try_claim_live_session_detailed(
                session_id,
                Some(path.as_path()),
            ) {
                Ok(claim) => {
                    claimed = Some((claim, path));
                    break;
                }
                Err(collision) => {
                    last_collision = collision;
                    // Id collision will not heal by trying another
                    // pipe slot; stop instead of burning all slots.
                    if collision == crate::state::ClaimCollision::SessionId {
                        break;
                    }
                }
            }
        }
        match claimed {
            Some((claim, path)) => (claim, Some(path)),
            None => {
                warn!(
                    session_id,
                    static_ipc = ?cfg.static_ipc,
                    "live session pipe already claimed by another \
                     manager; not spawning an untracked player"
                );
                state.emit_playback_launch_failed(
                    data.media_title.clone(),
                    match last_collision {
                        crate::state::ClaimCollision::SessionId => {
                            crate::sync_notify::PlaybackLaunchOutcome::RefusedIdCollision
                        }
                        crate::state::ClaimCollision::IpcPipe
                            if cfg.static_ipc.is_some() =>
                        {
                            crate::sync_notify::PlaybackLaunchOutcome::RefusedPipeCollision
                        }
                        crate::state::ClaimCollision::IpcPipe => {
                            crate::sync_notify::PlaybackLaunchOutcome::RefusedSlotExhaustion
                        }
                    },
                );
                if let Some(pending) = deferred_playlist.take() {
                    pending.abort();
                }
                drop(temp_m3u8_paths);
                metrics.total_ms = Some(chain_start.elapsed().as_millis());
                metrics.report();
                state.active_players.fetch_sub(1, Ordering::Release);
                return;
            }
        }
    } else {
        match crate::state::try_claim_live_session(session_id, None) {
            Some(claim) => (claim, None),
            None => {
                warn!(
                    session_id,
                    "live session id already claimed by another \
                     manager; not spawning an untracked player"
                );
                state.emit_playback_launch_failed(
                    data.media_title.clone(),
                    crate::sync_notify::PlaybackLaunchOutcome::RefusedIdCollision,
                );
                if let Some(pending) = deferred_playlist.take() {
                    pending.abort();
                }
                drop(temp_m3u8_paths);
                metrics.total_ms = Some(chain_start.elapsed().as_millis());
                metrics.report();
                state.active_players.fetch_sub(1, Ordering::Release);
                return;
            }
        }
    };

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
        ipc_path: claimed_ipc_path,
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
            state.emit_playback_launch_failed(
                data.media_title.clone(),
                crate::sync_notify::PlaybackLaunchOutcome::SpawnFailed(
                    e.clone(),
                ),
            );
            if let Some(pending) = deferred_playlist.take() {
                pending.abort();
            }
            drop(temp_m3u8_paths);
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
        if !win.after.is_empty() {
            let injected_after =
                inject_mpv_m3u8(&h.client, win.after, &[json!("append")]).await;
            if let Some(after_path) = injected_after {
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
    // Mid-playback tail watch (mpv only: the completion
    // loop is what tracks the active episode).
    let tail_done = std::sync::Arc::new(AtomicBool::new(false));
    let _tail_done_guard = TailDoneGuard(tail_done.clone());
    if !player_exited_early
        && matches!(mgr.handle, PlayerHandle::Mpv(_))
        && let Some(watch) =
            tail_watch_target(&data, &episode_list, &ordered_episodes)
    {
        spawn_tail_new_episode_watcher(
            state.clone(),
            mgr.active_episode_handle(),
            tail_done.clone(),
            data.clone(),
            watch,
        );
    }
    mgr.collect_stop_times().await;
    // Local deviation (P2-4): player exited — free the pipe half
    // for the next play while writeback/settlement finish.
    live_claim.release_ipc();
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
    let owned = own_sync_entries(&entries);
    drop(temp_m3u8_paths);

    // total_ms now ends at player exit + writeback; the settlement
    // sync below runs in the background and is excluded.
    metrics.total_ms = Some(chain_start.elapsed().as_millis());
    metrics.report();
    spawn_playback_settlement(state, owned, session_id);
    // Release the held new-episode notification only now
    // (the guard drops at function end): settlement spawn
    // decremented active_players, so the 409 gate is open
    // and clicking the toast plays at once instead of
    // eating a refusal while progress writeback ran.
}

/// Attempt to reconnect to orphaned player sessions that were still running when
/// the previous etlp server process exited (e.g. during an application update).
/// Armed mid-playback tail watch: playback started before
/// the playlist tail, and the playlist window reaches the
/// roster end, so reaching the tail is the moment a newer
/// episode may exist that this playlist cannot include.
struct TailWatch {
    tail_titles: Vec<String>,
    beyond_index: i64,
    series_name: String,
    season_number: Option<i64>,
    /// Season identity for the roster check, backfilled
    /// from the roster when the playing payload omitted
    /// it (userscript mainEpInfo without SeasonId).
    season_id: String,
}

/// Decide whether to arm the tail watch. Never armed when
/// playback starts at the tail (a new episode found then
/// is already in the playlist via the tail-play refresh),
/// when the playlist window is truncated by the limit
/// (episodes past it are known, not new), or without the
/// series/season identity the roster check needs.
fn tail_watch_target(
    data: &PlaybackData,
    episode_list: &[PlaybackData],
    ordered: &[PlaybackData],
) -> Option<TailWatch> {
    if ordered.len() < 2
        || !data.server.is_emby_like()
        || data.series_id.is_empty()
    {
        return None;
    }
    // Season identity: the playing payload's own, else
    // backfilled from the roster (the playing episode's
    // row first, then the window tail, then any roster
    // row — the roster is season-scoped by construction).
    // Without it the roster check cannot be addressed.
    let season_id = [
        Some(data.season_id.as_str()),
        episode_list
            .iter()
            .find(|e| e.item_id == data.item_id)
            .map(|e| e.season_id.as_str()),
        ordered.last().map(|e| e.season_id.as_str()),
        episode_list.first().map(|e| e.season_id.as_str()),
    ]
    .into_iter()
    .flatten()
    .find(|s| !s.is_empty())?
    .to_owned();
    let roster_tail = episode_list.last()?;
    let window_tail = ordered.last()?;
    if roster_tail.item_id != window_tail.item_id {
        return None;
    }
    let beyond_index = ordered.iter().filter_map(|e| e.index).max()?;
    // The window tail itself must hold that index: a
    // tail row without IndexNumber would otherwise arm
    // on an earlier row's index and report the tail
    // episode already in the playlist as "new".
    if window_tail.index != Some(beyond_index) {
        return None;
    }
    let start_index = data.index?;
    if start_index >= beyond_index {
        return None;
    }
    let tail_titles: Vec<String> = ordered
        .iter()
        .filter(|e| e.index == Some(beyond_index))
        .map(|e| e.media_title.clone())
        .filter(|t| !t.is_empty())
        .collect();
    if tail_titles.is_empty() || tail_titles.contains(&data.media_title) {
        return None;
    }
    let series_name =
        [data.series_name.as_str(), window_tail.series_name.as_str()]
            .into_iter()
            .find(|s| !s.trim().is_empty())?
            .to_owned();
    Some(TailWatch {
        tail_titles,
        beyond_index,
        series_name,
        season_number: data.season_number.or(window_tail.season_number),
        season_id,
    })
}

/// Wait until the player exits and progress writeback
/// finished (`done` is set by the playback chain after
/// `spawn_playback_settlement`, which releases the 409
/// play gate). Returns immediately when that already
/// happened, e.g. the roster check finished after a
/// quick exit.
async fn wait_for_player_exit(done: &AtomicBool) {
    while !done.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Sets the tail watcher's `done` flag on drop, so a
/// playback chain that panics or is aborted after the
/// watcher spawned still releases it instead of leaking
/// its polling loops for the process lifetime. Held by
/// the chain until settlement spawn (the normal release
/// point, after progress writeback and gate release).
struct TailDoneGuard(std::sync::Arc<AtomicBool>);

impl Drop for TailDoneGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Watch the live active episode; the first time playback
/// reaches the playlist tail, check the roster once
/// (cache-first, at most one request, 1-hour gate). A
/// newer episode past the playlist is notified silently
/// only after the player exits, so the toast never
/// disturbs viewing the tail episode; click-to-play then
/// normally faces no running player. Fires at most once
/// per session; the host emit additionally dedupes per
/// episode per process. `done` is set after player exit
/// plus progress writeback, once the play gate is open.
fn spawn_tail_new_episode_watcher(
    state: SharedState,
    active: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    done: std::sync::Arc<AtomicBool>,
    data: PlaybackData,
    watch: TailWatch,
) {
    tokio::spawn(async move {
        loop {
            // Reached is checked before `done` so a tail
            // reached just before a quick exit still gets
            // its check (and post-exit notification).
            let reached = active
                .lock()
                .ok()
                .and_then(|a| a.clone())
                .is_some_and(|t| watch.tail_titles.contains(&t));
            if reached {
                break;
            }
            if done.load(Ordering::Acquire) {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        // No early return on `done` here: exiting while
        // the check is in flight must not lose the
        // notification; delivery below waits for exit,
        // which is already satisfied in that case.
        let cfg = crate::routes::local::LocalCfg::from_state(&state);
        let http = state.http_client();
        let found = state
            .local
            .check_tail_new_episode(
                &http,
                &cfg,
                &data.scheme,
                &data.netloc,
                &data.user_id,
                &data.series_id,
                &watch.season_id,
                watch.season_number,
                watch.beyond_index,
            )
            .await;
        if let Some((server, user_id, episode_id, index)) = found {
            // Hold the pending notification until mpv
            // exits; the check itself already ran at tail
            // reach so the roster cache is warm either way.
            wait_for_player_exit(&done).await;
            let key = format!(
                "{}|{}|{}|{}",
                server, user_id, data.series_id, episode_id
            );
            if state.emit_new_episode_available(
                &key,
                watch.series_name,
                watch.season_number,
                index,
                crate::sync_notify::NewEpisodePlayTarget {
                    server,
                    user_id,
                    episode_id,
                },
            ) {
                info!(
                    series_id = %data.series_id,
                    episode_index = index,
                    "new episode past playlist tail; notified after player exit"
                );
            }
        }
    });
}

pub async fn recover_active_sessions(state: SharedState) {
    // Local deviation: replay settlements persisted before a crash
    // / restart first; independent of orphaned-player recovery
    // below (an unreachable orphan is pruned without settling, so
    // the intent file is the only settlement-replay source).
    replay_pending_settlements(state.clone());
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
        // Local deviation (P1-4): claim the session before touching
        // it. Recovery runs on every router build, so an in-process
        // restart during playback reaches here while the original
        // `run_player_chain` manager (or an earlier recovery) is
        // still driving this player; that owner keeps the one
        // progress loop and settlement, and this pass must neither
        // reconnect nor prune the owner's session record. The claim
        // moves into the manager task below and releases when it
        // finishes; on the prune paths it drops with the iteration.
        let Some(live_claim) = crate::state::try_claim_live_session(
            session_id,
            Some(session.ipc_path.as_path()),
        ) else {
            debug!(
                session_id,
                path = %session.ipc_path.display(),
                "live session already claimed by another manager; \
                 skipping recovery reconnect"
            );
            continue;
        };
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
        let tail_watch = tail_watch_target(
            &session.data,
            &session.episode_list,
            &session.ordered_episodes,
        );
        let tail_data = session.data.clone();
        let state_clone = state.clone();
        tokio::spawn(async move {
            // Held until this manager hands settlement off below,
            // then released for the next play/recovery (P1-4); the
            // pipe half releases at player exit (P2-4).
            let mut live_claim = live_claim;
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
            let tail_done = std::sync::Arc::new(AtomicBool::new(false));
            let _tail_done_guard = TailDoneGuard(tail_done.clone());
            if let Some(watch) = tail_watch {
                spawn_tail_new_episode_watcher(
                    state_clone.clone(),
                    mgr.active_episode_handle(),
                    tail_done.clone(),
                    tail_data,
                    watch,
                );
            }
            mgr.collect_stop_times().await;
            live_claim.release_ipc();
            mgr.write_progress(&http).await;
            if is_emby_like {
                crate::routes::local::notify_playback_finished(&state_clone);
            }

            let entries = mgr.completed_entries();
            crate::routes::local::apply_played_marks(&state_clone, &entries);
            let owned = own_sync_entries(&entries);
            spawn_playback_settlement(state_clone, owned, session_id);
            // As in the normal chain: the guard drops at
            // closure end, notifying only after the
            // settlement spawn released the 409 gate.
        });
    }
}

// ── Emby / Jellyfin play ──────────────────────────────────────────────────────

pub(crate) async fn start_emby_play(
    state: SharedState,
    received: ReceivedData,
) {
    start_emby_play_inner(state, received, false).await;
}

/// `reserved`: the caller already CAS-reserved the
/// single-play gate (`try_reserve_play`) before building
/// the payload, so this chain must not increment
/// `active_players` again — and must release the
/// reservation on every early return before the player
/// chain takes ownership of the count.
async fn start_emby_play_inner(
    state: SharedState,
    received: ReceivedData,
    reserved: bool,
) {
    let session_id = next_session_id(&state);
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
                if reserved {
                    state.release_play_reservation();
                }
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
            if reserved {
                state.release_play_reservation();
            }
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

    if !reserved {
        state.active_players.fetch_add(1, Ordering::AcqRel);
    }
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
        // Unknown (userscript) keeps follow-current; the
        // local selector always says explicitly.
        version_hand_picked: received
            .extra_data
            .version_hand_picked
            .unwrap_or(true),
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
    let session_id = next_session_id(&state);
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
#[derive(Clone)]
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
    emby_played_backfill_capped(state, data, true).await
}

/// Like [`emby_played_backfill`], but with `cap_at_current = false` returns
/// every episode of the season the server flags played — including ones
/// after the current episode, and excluding the current episode itself
/// unless the server already flags it played. The Trakt backfill caches
/// this uncapped list per (series, season) for the whole settlement batch
/// (local deviation), so a later entry with a higher index can derive its
/// earlier-played set without re-querying the media server; the underlying
/// request is the same single whole-series episodes query either way.
async fn emby_played_backfill_capped(
    state: &SharedState,
    data: &PlaybackData,
    cap_at_current: bool,
) -> (Vec<PlayedEpisode>, std::collections::HashMap<i64, usize>) {
    if !data.server.is_emby_like()
        || data.series_id.is_empty()
        || data.index.is_none()
    {
        return (Vec::new(), std::collections::HashMap::new());
    }
    let cur_index = data.index.unwrap_or_default();
    let cap = if cap_at_current { cur_index } else { i64::MAX };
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
        if idx > cap || !seen.insert(idx) {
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
        // played by the server. Uncapped, the current episode must be
        // flagged too: it only enters the cached list as a genuinely
        // played episode for later entries.
        let played = item.user_data.as_ref().map(|u| u.played).unwrap_or(false);
        if !played && !(cap_at_current && idx == cur_index) {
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
                if extra > cap {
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
/// series_id)`. The server-kind and account dimensions prevent one
/// account's permission failure or id view from polluting another
/// account (or an Emby vs Jellyfin server) on the same host — a
/// deliberate PPlayer divergence from upstream's 3-tuple key.
type ShowIdsKey = (String, String, String, String, String);

fn show_ids_cache_key(data: &PlaybackData) -> ShowIdsKey {
    (
        data.server.as_str().to_owned(),
        data.scheme.clone(),
        data.netloc.clone(),
        data.user_id.clone(),
        data.series_id.clone(),
    )
}

/// Movie variant of [`show_ids_cache_key`]: the series slot carries
/// `movie:<item_id>` so movie URL lookups share the same cache and
/// account/server isolation as series lookups.
fn movie_show_ids_cache_key(data: &PlaybackData) -> ShowIdsKey {
    (
        data.server.as_str().to_owned(),
        data.scheme.clone(),
        data.netloc.clone(),
        data.user_id.clone(),
        format!("movie:{}", data.item_id),
    )
}

/// Throttle guard key for one platform sync of one item:
/// `{platform}:{server}:{scheme}:{netloc}:{user_id}:{item_id}`. The
/// server-kind/scheme/account dimensions mirror [`show_ids_cache_key`] —
/// upstream keys guards by `{platform}:{netloc}:{item_id}` only, so with
/// `allow_duplicate = false` (permanent window) one account's committed
/// sync would throttle the same item for every other account (or Emby vs
/// Jellyfin) on the same host for the process lifetime. Colon joining
/// follows `sync_group_key`; server/scheme are fixed vocabularies and
/// user/item ids are server-generated identifiers without separators.
fn sync_guard_key(platform: &str, data: &PlaybackData) -> String {
    format!(
        "{platform}:{}:{}:{}:{}:{}",
        data.server.as_str(),
        data.scheme,
        data.netloc,
        data.user_id,
        data.item_id
    )
}

/// Local deviation: Bangumi TV season grouping carries the same
/// server-kind/scheme/account dimensions as [`sync_guard_key`], not
/// netloc alone — two accounts (or Emby vs Jellyfin, http vs https) on
/// one host must not merge into one season batch, share guards keyed by
/// episode index, or consume each other's completed episodes.
fn bangumi_season_group_key(data: &PlaybackData) -> String {
    format!(
        "{}:{}:{}:{}:{}:{:?}",
        data.server.as_str(),
        data.scheme,
        data.netloc,
        data.user_id,
        if data.series_id.is_empty() {
            &data.item_id
        } else {
            &data.series_id
        },
        data.season_number
    )
}

fn same_bangumi_season(a: &PlaybackData, b: &PlaybackData) -> bool {
    !b.item_type.eq_ignore_ascii_case("movie")
        && b.server.as_str() == a.server.as_str()
        && b.scheme == a.scheme
        && b.netloc == a.netloc
        && b.user_id == a.user_id
        && (if a.series_id.is_empty() {
            b.item_id == a.item_id
        } else {
            b.series_id == a.series_id
        })
        && b.season_number == a.season_number
}

/// Per-settlement cache for series-ID lookups: successful results (including
/// "series exists but has no usable IDs") and classified lookup errors are
/// both memoized so one failing show costs at most one media-server request
/// per settlement. Only successful results are shared process-wide.
#[derive(Default)]
struct ShowIdsCache {
    values: std::collections::HashMap<ShowIdsKey, Option<etlp_sync::TraktIds>>,
    errors: std::collections::HashMap<ShowIdsKey, &'static str>,
    /// Keys whose Trakt target lookup (`/search/{provider}/{id}`) already
    /// failed during this settlement, preventing repeated lookups across
    /// backfill and URL resolution within the same batch. The value keeps
    /// the failure kind (local deviation): `None` = not found on Trakt,
    /// `Some(reason)` = transient failure with its classified reason, so a
    /// memoized failure reports the same reason as the original lookup.
    resolve_failed: std::collections::HashMap<ShowIdsKey, Option<&'static str>>,
}

impl ShowIdsCache {
    fn new() -> Self {
        Self::default()
    }

    fn get(&self, key: &ShowIdsKey) -> Option<&Option<etlp_sync::TraktIds>> {
        self.values.get(key)
    }

    fn insert(&mut self, key: ShowIdsKey, value: Option<etlp_sync::TraktIds>) {
        self.values.insert(key, value);
    }

    fn get_error(&self, key: &ShowIdsKey) -> Option<&'static str> {
        self.errors.get(key).copied()
    }

    fn insert_error(&mut self, key: ShowIdsKey, reason: &'static str) {
        self.errors.insert(key, reason);
    }

    /// Memoized resolve failure for `key`: outer `Some` = a lookup already
    /// failed this settlement; inner `None` = not found, inner
    /// `Some(reason)` = transient failure's classified reason.
    fn resolve_failure(
        &self,
        key: &ShowIdsKey,
    ) -> Option<Option<&'static str>> {
        self.resolve_failed.get(key).copied()
    }

    fn mark_resolve_failed(
        &mut self,
        key: ShowIdsKey,
        reason: Option<&'static str>,
    ) {
        self.resolve_failed.insert(key, reason);
    }
}

/// How long a successful series-ID lookup is reused across settlement batches.
const TRAKT_SHOW_IDS_TTL: Duration = Duration::from_secs(30 * 60);
/// Upper bound on the shared series-ID cache to keep memory bounded.
const TRAKT_SHOW_IDS_CACHE_CAP: usize = 1024;

fn shared_show_ids_get(
    state: &SharedState,
    key: &ShowIdsKey,
) -> Option<etlp_sync::TraktIds> {
    let map = state.trakt_show_ids.read().ok()?;
    let (ids, at) = map.get(key)?;
    (at.elapsed() < TRAKT_SHOW_IDS_TTL).then(|| ids.clone())
}

fn shared_show_ids_insert(
    state: &SharedState,
    key: &ShowIdsKey,
    ids: etlp_sync::TraktIds,
) {
    let Ok(mut map) = state.trakt_show_ids.write() else {
        return;
    };
    let now = Instant::now();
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
/// per-sync cache keyed by [`show_ids_cache_key`] to prevent cross-server /
/// cross-account ID collisions and avoid redundant series lookups.
async fn build_episode_show_fallback(
    state: &SharedState,
    data: &PlaybackData,
    cache: &mut ShowIdsCache,
) -> Result<Option<etlp_sync::TraktHistoryItem>, &'static str> {
    if !data.server.is_emby_like() || data.series_id.is_empty() {
        return Ok(None);
    }
    let (Some(season), Some(number)) = (data.season_number, data.index) else {
        return Ok(None);
    };
    let (Ok(season), Ok(number)) =
        (u32::try_from(season), u32::try_from(number))
    else {
        return Ok(None);
    };
    let Some(show_ids) =
        fetch_series_trakt_ids_cached(state, data, cache).await?
    else {
        return Ok(None);
    };
    Ok(Some(etlp_sync::TraktHistoryItem {
        kind: etlp_sync::TraktItemKind::Episode,
        ids: show_ids,
        episode: Some(etlp_sync::TraktEpisode { season, number }),
        watched_at: None,
    }))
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
) -> Result<Option<etlp_sync::TraktHistoryItem>, &'static str> {
    if let Some(item) = trakt_item_from_ids(kind, &data.provider_ids) {
        debug!(
            item = %data.media_title,
            "trakt: matched by the item's own provider ids"
        );
        return Ok(Some(item));
    }

    if kind == etlp_sync::TraktItemKind::Episode {
        match build_episode_show_fallback(state, data, cache).await {
            Ok(Some(fallback)) => {
                if let Some(ep) = fallback.episode {
                    debug!(
                        item = %data.media_title,
                        season = ep.season,
                        number = ep.number,
                        "trakt: matched episode by show ids + season/number fallback"
                    );
                }
                return Ok(Some(fallback));
            }
            Ok(None) => {}
            Err(reason) => return Err(reason),
        }
    }

    warn!(
        item = %data.media_title,
        item_type = %data.item_type,
        "trakt: no usable tmdb/imdb/tvdb id, cannot sync this item"
    );
    Ok(None)
}

/// Fetch the series' Trakt ids with a per-sync `(scheme, netloc, series_id)`
/// cache backed by a process-wide TTL cache, so repeated settlements for the
/// same show do not re-query the media server.
async fn fetch_series_trakt_ids_cached(
    state: &SharedState,
    data: &PlaybackData,
    cache: &mut ShowIdsCache,
) -> Result<Option<etlp_sync::TraktIds>, &'static str> {
    let key = show_ids_cache_key(data);
    if let Some(cached) = cache.get(&key) {
        return Ok(cached.clone());
    }
    if let Some(reason) = cache.get_error(&key) {
        return Err(reason);
    }
    if let Some(cached) = shared_show_ids_get(state, &key) {
        cache.insert(key, Some(cached.clone()));
        return Ok(Some(cached));
    }
    match fetch_series_trakt_ids(state, data).await {
        Ok(ids) => {
            if let Some(ids_ref) = &ids {
                shared_show_ids_insert(state, &key, ids_ref.clone());
            }
            cache.insert(key, ids.clone());
            Ok(ids)
        }
        Err(reason) => {
            cache.insert_error(key, reason);
            Err(reason)
        }
    }
}

/// Three-state outcome of resolving a show on Trakt (local deviation from
/// upstream's `Option`, which collapsed the last two): resolved, genuinely
/// not found (report `REASON_TRAKT_UNMATCHED`), or a transient lookup
/// failure carrying its classified reason (report that instead).
#[derive(Debug, Clone, PartialEq, Eq)]
enum ShowTargetResolution {
    Resolved(etlp_sync::TraktResolvedIds),
    NotFound,
    Failed(&'static str),
}

impl ShowTargetResolution {
    fn from_memoized_failure(reason: Option<&'static str>) -> Self {
        match reason {
            Some(reason) => Self::Failed(reason),
            None => Self::NotFound,
        }
    }

    /// Failure reason to report, or `None` when resolved. Not-found maps
    /// to `REASON_TRAKT_UNMATCHED` (local deviation: Trakt has no ID
    /// Mapping, so the Bangumi mapping wording must never surface on a
    /// Trakt outcome); transient failures keep their classified reason.
    /// Callers dedupe via `push_error`.
    fn failure_reason(&self) -> Option<&'static str> {
        match self {
            Self::Resolved(_) => None,
            Self::NotFound => Some(crate::sync_notify::REASON_TRAKT_UNMATCHED),
            Self::Failed(reason) => Some(reason),
        }
    }
}

/// Classify a Trakt *resolve* failure reason: a 404 from the ID lookup
/// means the provider id is not on Trakt, i.e. genuinely unmatched, so
/// it becomes `REASON_TRAKT_UNMATCHED`. This is the only place a
/// classified 404 may turn into a Trakt unmatched report — auth,
/// history, and other endpoint 404s demote to a plain request failure
/// instead (see `TraktGroupReport::push_error`).
fn trakt_resolve_failure_reason(reason: &'static str) -> &'static str {
    if reason == crate::sync_notify::REASON_UNMATCHED {
        crate::sync_notify::REASON_TRAKT_UNMATCHED
    } else {
        reason
    }
}

/// Resolve and cache Trakt canonical identifiers (`trakt` numeric ID and web
/// `slug` when available) for a TV show. Short-circuits whenever `trakt` is
/// already known (even without `slug`) to avoid redundant `/search/*` calls,
/// reuses cached values when already populated, and memoizes failed lookups
/// (with their failure kind) within the current settlement
/// (`cache.resolve_failed`) to avoid duplicate search requests across
/// backfill and URL resolution.
async fn resolve_and_cache_show_target(
    state: &SharedState,
    api: &etlp_sync::TraktApi,
    data: &PlaybackData,
    show_ids: &mut etlp_sync::TraktIds,
    cache: &mut ShowIdsCache,
) -> ShowTargetResolution {
    if let Some(trakt) = show_ids.trakt {
        let slug = show_ids
            .slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        return ShowTargetResolution::Resolved(etlp_sync::TraktResolvedIds {
            trakt,
            slug,
        });
    }
    let key = (!data.series_id.is_empty()).then(|| show_ids_cache_key(data));
    if let Some(ref k) = key
        && let Some(reason) = cache.resolve_failure(k)
    {
        return ShowTargetResolution::from_memoized_failure(reason);
    }
    let resolved = match api.resolve_show_target(show_ids).await {
        Ok(Some(resolved)) => resolved,
        Ok(None) => {
            if let Some(k) = key {
                cache.mark_resolve_failed(k, None);
            }
            return ShowTargetResolution::NotFound;
        }
        Err(e) => {
            let reason = trakt_resolve_failure_reason(
                crate::sync_notify::classify_sync_error(&e),
            );
            if let Some(k) = key {
                cache.mark_resolve_failed(k, Some(reason));
            }
            return ShowTargetResolution::Failed(reason);
        }
    };
    show_ids.trakt = Some(resolved.trakt);
    if resolved.slug.is_some() {
        show_ids.slug = resolved.slug.clone();
    }
    if let Some(k) = key {
        shared_show_ids_insert(state, &k, show_ids.clone());
        cache.insert(k, Some(show_ids.clone()));
    }
    ShowTargetResolution::Resolved(resolved)
}

/// Resolve and cache Trakt canonical identifiers (`trakt` numeric ID and web
/// `slug`) for a movie, sharing the process-wide TTL cache keyed by
/// [`movie_show_ids_cache_key`].
async fn resolve_and_cache_movie_url(
    state: &SharedState,
    api: &etlp_sync::TraktApi,
    data: &PlaybackData,
    item_ids: &etlp_sync::TraktIds,
    cache: &mut ShowIdsCache,
) -> Option<String> {
    if let Some(url) = crate::sync_notify::trakt_direct_url(item_ids, true) {
        return Some(url);
    }
    let cache_key = movie_show_ids_cache_key(data);
    if let Some(cached) = shared_show_ids_get(state, &cache_key)
        && let Some(url) = crate::sync_notify::trakt_direct_url(&cached, true)
    {
        return Some(url);
    }
    if cache.resolve_failure(&cache_key).is_some() {
        return None;
    }
    // URL building only: not-found and transient failures both yield no
    // URL, but the memo keeps the failure kind for any later reporter.
    let resolved = match api.resolve_movie_target(item_ids).await {
        Ok(Some(resolved)) => resolved,
        Ok(None) => {
            cache.mark_resolve_failed(cache_key, None);
            return None;
        }
        Err(e) => {
            cache.mark_resolve_failed(
                cache_key,
                Some(trakt_resolve_failure_reason(
                    crate::sync_notify::classify_sync_error(&e),
                )),
            );
            return None;
        }
    };
    let mut enriched = item_ids.clone();
    enriched.trakt = Some(resolved.trakt);
    enriched.slug = resolved.slug;
    shared_show_ids_insert(state, &cache_key, enriched.clone());
    crate::sync_notify::trakt_direct_url(&enriched, true)
}

/// Build a direct Trakt web URL strictly from already-cached identifiers
/// without issuing any media-server or Trakt network requests. Used on error
/// and unmatched branches so upstream failures never trigger redundant lookups.
fn cached_trakt_direct_url(
    state: &SharedState,
    data: &PlaybackData,
    item: &etlp_sync::TraktHistoryItem,
    cache: &ShowIdsCache,
    is_movie: bool,
) -> Option<String> {
    if is_movie {
        if let Some(url) = crate::sync_notify::trakt_direct_url(&item.ids, true)
        {
            return Some(url);
        }
        let cache_key = movie_show_ids_cache_key(data);
        return shared_show_ids_get(state, &cache_key)
            .and_then(|ids| crate::sync_notify::trakt_direct_url(&ids, true));
    }
    if item.episode.is_some()
        && let Some(url) =
            crate::sync_notify::trakt_direct_url(&item.ids, false)
    {
        return Some(url);
    }
    if data.series_id.is_empty() {
        return None;
    }
    let key = show_ids_cache_key(data);
    if let Some(Some(ids)) = cache.get(&key)
        && let Some(url) = crate::sync_notify::trakt_direct_url(ids, false)
    {
        return Some(url);
    }
    shared_show_ids_get(state, &key)
        .and_then(|ids| crate::sync_notify::trakt_direct_url(&ids, false))
}

/// Build the direct Trakt web URL (`https://app.trakt.tv/{shows|movies}/{slug_or_id}`)
/// for a synced item, reusing cached canonical identifiers when available and
/// falling back to a single cached Trakt API ID lookup.
async fn trakt_item_url(
    state: &SharedState,
    api: &etlp_sync::TraktApi,
    data: &PlaybackData,
    item: &etlp_sync::TraktHistoryItem,
    cache: &mut ShowIdsCache,
    is_movie: bool,
) -> Option<String> {
    if is_movie {
        return resolve_and_cache_movie_url(state, api, data, &item.ids, cache)
            .await;
    }
    if let Ok(Some(mut show_ids)) =
        fetch_series_trakt_ids_cached(state, data, cache).await
    {
        if let Some(url) =
            crate::sync_notify::trakt_direct_url(&show_ids, false)
        {
            return Some(url);
        }
        let _ = resolve_and_cache_show_target(
            state,
            api,
            data,
            &mut show_ids,
            cache,
        )
        .await;
        return crate::sync_notify::trakt_direct_url(&show_ids, false);
    }
    if item.episode.is_some() {
        if let Some(url) =
            crate::sync_notify::trakt_direct_url(&item.ids, false)
        {
            return Some(url);
        }
        let key =
            (!data.series_id.is_empty()).then(|| show_ids_cache_key(data));
        if let Some(ref k) = key
            && cache.resolve_failure(k).is_some()
        {
            return None;
        }
        // Fallback path: do NOT write `item.ids` into process-wide show cache
        // so non-series IDs can never pollute shared series entries. URL
        // building only, so both failure kinds yield no URL; the memo
        // keeps the kind for any later reporter.
        let resolved = match api.resolve_show_target(&item.ids).await {
            Ok(Some(resolved)) => resolved,
            Ok(None) => {
                if let Some(k) = key {
                    cache.mark_resolve_failed(k, None);
                }
                return None;
            }
            Err(e) => {
                if let Some(k) = key {
                    cache.mark_resolve_failed(
                        k,
                        Some(trakt_resolve_failure_reason(
                            crate::sync_notify::classify_sync_error(&e),
                        )),
                    );
                }
                return None;
            }
        };
        let resolved_ids = etlp_sync::TraktIds {
            trakt: Some(resolved.trakt),
            slug: resolved.slug,
            ..Default::default()
        };
        return crate::sync_notify::trakt_direct_url(&resolved_ids, false);
    }
    None
}

/// Fetch the series' Trakt ids from the media server. Returns `Ok(None)` when
/// the series carries no usable external id, or the classified media-server
/// error reason when the lookup itself fails.
async fn fetch_series_trakt_ids(
    state: &SharedState,
    data: &PlaybackData,
) -> Result<Option<etlp_sync::TraktIds>, &'static str> {
    if !data.server.is_emby_like() || data.series_id.is_empty() {
        return Ok(None);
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
        Err(e) => {
            return Err(crate::sync_notify::classify_media_server_error(&e));
        }
    };
    let ids = trakt_ids_from_provider_map(&series.provider_ids);
    Ok(has_any_trakt_id(&ids).then_some(ids))
}

#[derive(Clone, Debug)]
struct BackfillEntry {
    primary: etlp_sync::TraktHistoryItem,
    fallback: Option<etlp_sync::TraktHistoryItem>,
}

/// Identity of one episode within a settlement batch:
/// `(server, scheme, netloc, user_id, series_id, season, index)`. The
/// server-kind and account dimensions keep two accounts (or an Emby and
/// a Jellyfin server) on the same host from de-duplicating each other's
/// episodes, mirroring [`show_ids_cache_key`] — a deliberate PPlayer
/// divergence from upstream's narrower key.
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
/// (e.g. two completed episodes from the same season in one settlement batch:
/// the later anchor's Emby watch history also lists the earlier completed
/// episode, which is already submitted by the current-history path).
fn retain_backfill_not_in_current<'a>(
    backfill_items: &mut Vec<BackfillEntry>,
    backfill_meta: &mut Vec<(&'a PlaybackData, i64, Option<String>)>,
    current_items: &[(&'a PlaybackData, etlp_sync::TraktHistoryItem)],
) {
    debug_assert_eq!(backfill_items.len(), backfill_meta.len());
    let current: std::collections::HashSet<_> = current_items
        .iter()
        .filter_map(|(data, _)| {
            data.index.map(|idx| episode_batch_identity(data, idx))
        })
        .collect();
    if current.is_empty() {
        return;
    }
    let mut kept_items = Vec::with_capacity(backfill_items.len());
    let mut kept_meta = Vec::with_capacity(backfill_meta.len());
    for (item, meta) in backfill_items.drain(..).zip(backfill_meta.drain(..)) {
        if !current.contains(&episode_batch_identity(meta.0, meta.1)) {
            kept_items.push(item);
            kept_meta.push(meta);
        }
    }
    *backfill_items = kept_items;
    *backfill_meta = kept_meta;
}

fn build_backfill_episode_items(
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
            });
        } else {
            items.push(BackfillEntry {
                primary: show_fallback,
                fallback: None,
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
    #[cfg_attr(not(test), allow(dead_code))]
    unmatched_nf_eps: usize,
}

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
    if total_added > 0 {
        info!(
            total_added,
            episodes = added_eps,
            movies = added_movies,
            "trakt: {label} added watched item(s) to history"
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
) -> Result<(serde_json::Value, u64), &'static str> {
    let resp = match api.add_to_history(primary_items).await {
        Ok(r) => r,
        Err(e) => {
            warn!("trakt {label} add error: {e}");
            return Err(crate::sync_notify::classify_sync_error(&e));
        }
    };
    let (added_eps, added_movies) = history_added_counts(&resp);
    let total_added = added_eps + added_movies;
    log_history_added(label, added_eps, added_movies);
    Ok((resp, total_added))
}

#[derive(Default)]
struct HistoryBatchOutcome {
    primary_err: Option<&'static str>,
    retry_errors: std::collections::HashMap<usize, &'static str>,
    succeeded_indices: std::collections::HashSet<usize>,
    unmatched_indices: std::collections::HashSet<usize>,
    had_global_unmatched: bool,
}

/// Whether the batch outcome should mark `idx` as unmatched in the report.
///
/// A succeeded item must never be reported as unmatched merely because another
/// item in the same batch could not be verified (`had_global_unmatched`).
fn outcome_marks_unmatched(outcome: &HistoryBatchOutcome, idx: usize) -> bool {
    !outcome.succeeded_indices.contains(&idx)
        && (outcome.unmatched_indices.contains(&idx)
            || outcome.had_global_unmatched)
}

/// Match every Trakt `not_found` bucket (`episodes`, `movies`, `shows`,
/// `seasons`) back to indices in `items`. Returns `(matched_indices, has_unattributed)`.
fn collect_all_not_found_indices(
    items: &[etlp_sync::TraktHistoryItem],
    resp: &serde_json::Value,
) -> (std::collections::HashSet<usize>, bool) {
    let mut matched = std::collections::HashSet::new();
    let mut has_unattributed = false;
    let Some(nf) = resp.get("not_found") else {
        return (matched, false);
    };

    if let Some(nf_eps) = nf.get("episodes").and_then(|v| v.as_array()) {
        for nf_ep in nf_eps {
            let Some(nf_ids) = nf_ep.get("ids") else {
                has_unattributed = true;
                continue;
            };
            let mut found = false;
            for (idx, item) in items.iter().enumerate() {
                if item.kind == etlp_sync::TraktItemKind::Episode
                    && item.episode.is_none()
                    && trakt_ids_overlap(&item.ids, nf_ids)
                {
                    found = true;
                    matched.insert(idx);
                }
            }
            if !found {
                has_unattributed = true;
            }
        }
    }

    if let Some(nf_movies) = nf.get("movies").and_then(|v| v.as_array()) {
        for nf_m in nf_movies {
            let Some(nf_ids) = nf_m.get("ids") else {
                has_unattributed = true;
                continue;
            };
            let mut found = false;
            for (idx, item) in items.iter().enumerate() {
                if item.kind == etlp_sync::TraktItemKind::Movie
                    && trakt_ids_overlap(&item.ids, nf_ids)
                {
                    found = true;
                    matched.insert(idx);
                }
            }
            if !found {
                has_unattributed = true;
            }
        }
    }

    for bucket in ["shows", "seasons"] {
        if let Some(entries) = nf.get(bucket).and_then(|v| v.as_array()) {
            for nf_s in entries {
                let Some(nf_ids) = nf_s.get("ids") else {
                    has_unattributed = true;
                    continue;
                };
                let mut found = false;
                for (idx, item) in items.iter().enumerate() {
                    if item.kind == etlp_sync::TraktItemKind::Episode
                        && item.episode.is_some()
                        && trakt_ids_overlap(&item.ids, nf_ids)
                    {
                        let ep_matches = nf_s
                            .get("seasons")
                            .and_then(|v| v.as_array())
                            .is_none_or(|seasons| {
                                seasons.iter().any(|s| {
                                    let Some(ep) = item.episode else {
                                        return false;
                                    };
                                    if s.get("number").and_then(|x| x.as_u64())
                                        != Some(u64::from(ep.season))
                                    {
                                        return false;
                                    }
                                    s.get("episodes")
                                        .and_then(|v| v.as_array())
                                        .is_none_or(|eps| {
                                            eps.iter().any(|e| {
                                                e.get("number")
                                                    .and_then(|x| x.as_u64())
                                                    == Some(u64::from(
                                                        ep.number,
                                                    ))
                                            })
                                        })
                                })
                            });
                        if ep_matches {
                            found = true;
                            matched.insert(idx);
                        }
                    }
                }
                if !found {
                    has_unattributed = true;
                }
            }
        }
    }

    (matched, has_unattributed)
}

#[derive(Hash, PartialEq, Eq)]
struct TraktHistoryItemKey<'a> {
    kind: u8,
    trakt: Option<u64>,
    tvdb: Option<u64>,
    tmdb: Option<u64>,
    imdb: Option<&'a str>,
    episode: Option<(u32, u32)>,
}

fn trakt_history_item_key(
    item: &etlp_sync::TraktHistoryItem,
) -> TraktHistoryItemKey<'_> {
    let kind = match item.kind {
        etlp_sync::TraktItemKind::Movie => 0,
        etlp_sync::TraktItemKind::Episode => 1,
    };
    TraktHistoryItemKey {
        kind,
        trakt: item.ids.trakt,
        tvdb: item.ids.tvdb,
        tmdb: item.ids.tmdb,
        imdb: item.ids.imdb.as_deref().filter(|s| !s.is_empty()),
        episode: item.episode.map(|e| (e.season, e.number)),
    }
}

#[allow(clippy::too_many_arguments)]
async fn finish_history_with_fallback(
    api: &etlp_sync::TraktApi,
    label: &str,
    retry_label: &str,
    primary_items: &[etlp_sync::TraktHistoryItem],
    resp: &serde_json::Value,
    total_added: u64,
    primary_unattributed: bool,
    unresolved_ep_count: usize,
    fallback_items: &[etlp_sync::TraktHistoryItem],
    fallback_orig_indices: &[usize],
    primary_ok_indices: Vec<usize>,
    mut outcome: HistoryBatchOutcome,
) -> HistoryBatchOutcome {
    let nf_shows = non_empty_not_found_count(resp, "shows");
    let nf_seasons = non_empty_not_found_count(resp, "seasons");
    let nf_movies = non_empty_not_found_count(resp, "movies");
    let has_top_nf = nf_shows > 0
        || nf_seasons > 0
        || nf_movies > 0
        || primary_unattributed
        || unresolved_ep_count > 0;
    if has_top_nf || (total_added == 0 && fallback_items.is_empty()) {
        let not_found = resp.get("not_found");
        warn!(
            ?not_found,
            "trakt: {label} had unmatched item(s) (added {total_added}, retrying {})",
            fallback_items.len()
        );
    }

    let unique_primary_ok = primary_ok_indices
        .iter()
        .filter_map(|&idx| primary_items.get(idx))
        .map(trakt_history_item_key)
        .collect::<std::collections::HashSet<_>>()
        .len() as u64;
    if !primary_ok_indices.is_empty() && total_added < unique_primary_ok {
        // Fewer added items than distinct remaining candidates: do not mark
        // unverified items done.
        for idx in primary_ok_indices {
            outcome.unmatched_indices.insert(idx);
        }
        outcome.had_global_unmatched = true;
    } else {
        for idx in primary_ok_indices {
            outcome.succeeded_indices.insert(idx);
        }
        if primary_unattributed {
            outcome.had_global_unmatched = true;
        }
    }

    if !fallback_items.is_empty() {
        let n = fallback_items.len();
        match api.add_to_history(fallback_items).await {
            Ok(retry_resp) => {
                log_history_response(retry_label, n, &retry_resp);
                let (re_eps, re_movies) = history_added_counts(&retry_resp);
                let retry_added = re_eps + re_movies;
                let (retry_nf_matched, retry_unattributed) =
                    collect_all_not_found_indices(fallback_items, &retry_resp);
                if retry_added == 0 {
                    for &orig in fallback_orig_indices {
                        outcome.unmatched_indices.insert(orig);
                    }
                } else if retry_added >= n as u64
                    && retry_nf_matched.is_empty()
                    && !retry_unattributed
                {
                    for &orig in fallback_orig_indices {
                        outcome.succeeded_indices.insert(orig);
                    }
                } else {
                    let mut ok_candidates = Vec::new();
                    for (local_i, &orig) in
                        fallback_orig_indices.iter().enumerate()
                    {
                        if retry_nf_matched.contains(&local_i) {
                            outcome.unmatched_indices.insert(orig);
                        } else {
                            ok_candidates.push((local_i, orig));
                        }
                    }
                    let unique_retry_ok = ok_candidates
                        .iter()
                        .filter_map(|&(local_i, _)| fallback_items.get(local_i))
                        .map(trakt_history_item_key)
                        .collect::<std::collections::HashSet<_>>()
                        .len() as u64;
                    if !ok_candidates.is_empty()
                        && retry_added < unique_retry_ok
                    {
                        for (_, orig) in ok_candidates {
                            outcome.unmatched_indices.insert(orig);
                        }
                        outcome.had_global_unmatched = true;
                    } else {
                        for (_, orig) in ok_candidates {
                            outcome.succeeded_indices.insert(orig);
                        }
                        if retry_unattributed {
                            outcome.had_global_unmatched = true;
                        }
                    }
                }
            }
            Err(e) => {
                warn!("trakt {retry_label} add error: {e}");
                let reason = crate::sync_notify::classify_sync_error(&e);
                for &orig in fallback_orig_indices {
                    outcome.retry_errors.insert(orig, reason);
                    outcome.unmatched_indices.insert(orig);
                }
            }
        }
    }
    outcome
}

async fn add_history_with_fallback_tracked(
    state: &SharedState,
    api: &etlp_sync::TraktApi,
    queued: &[(&PlaybackData, etlp_sync::TraktHistoryItem)],
    cache: &mut ShowIdsCache,
) -> HistoryBatchOutcome {
    let mut outcome = HistoryBatchOutcome::default();
    if queued.is_empty() {
        return outcome;
    }
    let primary_items: Vec<etlp_sync::TraktHistoryItem> =
        queued.iter().map(|(_, item)| item.clone()).collect();
    let (resp, total_added) =
        match send_primary_history(api, "history", &primary_items).await {
            Ok(ok) => ok,
            Err(reason) => {
                outcome.primary_err = Some(reason);
                return outcome;
            }
        };

    let matches = collect_not_found_episode_matches(&primary_items, &resp);
    let (all_nf_set, all_nf_unattributed) =
        collect_all_not_found_indices(&primary_items, &resp);
    let retry_set: std::collections::HashSet<usize> =
        matches.indices.iter().copied().collect();
    for &idx in &all_nf_set {
        if !retry_set.contains(&idx) {
            outcome.unmatched_indices.insert(idx);
        }
    }
    let primary_ok_indices: Vec<usize> = (0..queued.len())
        .filter(|i| !all_nf_set.contains(i) && !retry_set.contains(i))
        .collect();
    let mut fallback_items = Vec::new();
    let mut fallback_orig_indices = Vec::new();
    let mut unresolved_ep_count = 0usize;
    for idx in &matches.indices {
        if let Some((data, primary)) = queued.get(*idx) {
            match build_episode_show_fallback(state, data, cache).await {
                Ok(Some(mut fallback)) => {
                    debug!(
                        item = %data.media_title,
                        "trakt: retrying not_found episode with show ids + season/number"
                    );
                    // Local deviation (v12): the fallback carries the
                    // primary's fixed watched_at, so crash replay of
                    // a fallback-accepted item dedupes identically.
                    fallback.watched_at = primary.watched_at.clone();
                    fallback_items.push(fallback);
                    fallback_orig_indices.push(*idx);
                }
                Ok(None) => {
                    unresolved_ep_count += 1;
                    outcome.unmatched_indices.insert(*idx);
                }
                Err(reason) => {
                    outcome.retry_errors.insert(*idx, reason);
                    outcome.unmatched_indices.insert(*idx);
                }
            }
        }
    }

    finish_history_with_fallback(
        api,
        "add to history",
        "history fallback",
        &primary_items,
        &resp,
        total_added,
        all_nf_unattributed,
        unresolved_ep_count,
        &fallback_items,
        &fallback_orig_indices,
        primary_ok_indices,
        outcome,
    )
    .await
}

#[cfg(test)]
async fn add_history_with_fallback(
    state: &SharedState,
    api: &etlp_sync::TraktApi,
    queued: &[(&PlaybackData, etlp_sync::TraktHistoryItem)],
    cache: &mut ShowIdsCache,
) {
    let _ = add_history_with_fallback_tracked(state, api, queued, cache).await;
}

async fn add_backfill_history_with_fallback_tracked(
    api: &etlp_sync::TraktApi,
    entries: &[BackfillEntry],
) -> HistoryBatchOutcome {
    let mut outcome = HistoryBatchOutcome::default();
    if entries.is_empty() {
        return outcome;
    }
    let primary_items: Vec<etlp_sync::TraktHistoryItem> =
        entries.iter().map(|e| e.primary.clone()).collect();
    let (resp, total_added) =
        match send_primary_history(api, "backfill", &primary_items).await {
            Ok(ok) => ok,
            Err(reason) => {
                outcome.primary_err = Some(reason);
                return outcome;
            }
        };

    let matches = collect_not_found_episode_matches(&primary_items, &resp);
    let (all_nf_set, all_nf_unattributed) =
        collect_all_not_found_indices(&primary_items, &resp);
    let retry_set: std::collections::HashSet<usize> =
        matches.indices.iter().copied().collect();
    for &idx in &all_nf_set {
        if !retry_set.contains(&idx) {
            outcome.unmatched_indices.insert(idx);
        }
    }
    let primary_ok_indices: Vec<usize> = (0..entries.len())
        .filter(|i| !all_nf_set.contains(i) && !retry_set.contains(i))
        .collect();
    let mut fallback_items = Vec::new();
    let mut fallback_orig_indices = Vec::new();
    let mut unresolved_ep_count = 0usize;
    for idx in &matches.indices {
        if let Some(fallback) =
            entries.get(*idx).and_then(|e| e.fallback.clone())
        {
            debug!(
                "trakt: retrying not_found backfill episode with show ids + season/number"
            );
            fallback_items.push(fallback);
            fallback_orig_indices.push(*idx);
        } else {
            unresolved_ep_count += 1;
            outcome.unmatched_indices.insert(*idx);
        }
    }

    finish_history_with_fallback(
        api,
        "backfill",
        "backfill fallback",
        &primary_items,
        &resp,
        total_added,
        all_nf_unattributed,
        unresolved_ep_count,
        &fallback_items,
        &fallback_orig_indices,
        primary_ok_indices,
        outcome,
    )
    .await
}

#[cfg(test)]
async fn add_backfill_history_with_fallback(
    api: &etlp_sync::TraktApi,
    entries: &[BackfillEntry],
) {
    let _ = add_backfill_history_with_fallback_tracked(api, entries).await;
}

async fn scrobble_stop_with_fallback(
    state: &SharedState,
    api: &etlp_sync::TraktApi,
    data: &PlaybackData,
    item: &etlp_sync::TraktHistoryItem,
    progress: f64,
    cache: &mut ShowIdsCache,
) -> Option<&'static str> {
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
            None
        }
        Err(etlp_sync::SyncError::Api { status: 404, .. })
            if item.kind == etlp_sync::TraktItemKind::Episode
                && item.episode.is_none() =>
        {
            match build_episode_show_fallback(state, data, cache).await {
                Ok(Some(mut fallback)) => {
                    debug!(
                        item = %data.media_title,
                        progress,
                        "trakt: scrobble stop 404, retrying with show ids + season/number"
                    );
                    // Scrobble has no watched_at semantics (it is
                    // not a history write); copy anyway so the
                    // fallback never differs from the primary here.
                    fallback.watched_at = item.watched_at.clone();
                    match api
                        .scrobble(
                            etlp_sync::ScrobbleAction::Stop,
                            &fallback,
                            progress,
                        )
                        .await
                    {
                        Ok(_) => {
                            info!(
                                item = %data.media_title,
                                progress,
                                "trakt: scrobbled stop via show+episode fallback"
                            );
                            None
                        }
                        Err(e) => {
                            warn!("trakt scrobble stop fallback error: {e}");
                            // A scrobble 404 addresses the item itself:
                            // not found on Trakt, like resolve-not-found.
                            Some(trakt_resolve_failure_reason(
                                crate::sync_notify::classify_sync_error(&e),
                            ))
                        }
                    }
                }
                Ok(None) => {
                    warn!(
                        item = %data.media_title,
                        "trakt scrobble stop returned 404 and no show+episode fallback available"
                    );
                    Some(crate::sync_notify::REASON_TRAKT_UNMATCHED)
                }
                Err(reason) => {
                    warn!(
                        item = %data.media_title,
                        reason,
                        "trakt scrobble stop fallback lookup failed"
                    );
                    Some(reason)
                }
            }
        }
        Err(e) => {
            warn!("trakt scrobble stop error: {e}");
            Some(trakt_resolve_failure_reason(
                crate::sync_notify::classify_sync_error(&e),
            ))
        }
    }
}

/// Per-(series, season) Trakt backfill state for one settlement batch
/// (local deviation from upstream's `(trakt_ids_signature, season)` seen
/// set, which could only be keyed after the series-id lookup).
///
/// Keyed by local series identity ([`show_ids_cache_key`]: server kind,
/// scheme, netloc, user, series id) plus season, so the media-server
/// played list is fetched at most once per (series, season) per batch —
/// before any series-id lookup or error reporting. `played` is the
/// uncapped season list; `covered_up_to` is the highest entry index whose
/// earlier-played set has already been processed (queued or reported), so
/// a later entry only handles played episodes in
/// `[covered_up_to, cur_index)` — including the previous entry's own
/// episode when the server flags it played and it was not itself synced
/// as a current item (the Trakt history check and
/// `retain_backfill_not_in_current` drop it when it was).
struct TraktBackfillSeasonState {
    played: Vec<PlayedEpisode>,
    covered_up_to: Option<i64>,
}

type TraktBackfillSeasons =
    std::collections::HashMap<(ShowIdsKey, i64), TraktBackfillSeasonState>;

/// Local deviation (P1-5): per-settlement memo of Trakt show watch
/// history, keyed by Trakt show id and threaded through the whole
/// settlement pass. `backfill_trakt_episodes` runs per entry, and
/// entries of one show (several seasons, or one season's coverage
/// advancing entry by entry) each used to re-fetch the whole-show
/// history — one paginated `GET /sync/history/shows/{id}` per entry
/// instead of per show. Failures are memoized too (as the
/// classified report reason): a blackholed/failing history endpoint
/// is not re-hit per entry either; the next settlement retries.
/// Each entry still reports the memoized failure for itself, so
/// outcomes are unchanged — only the request count drops.
type TraktShowHistoryMemo = std::collections::HashMap<
    u64,
    Result<etlp_sync::TraktShowHistory, &'static str>,
>;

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
///
/// Local deviation (false-Partial fix): the earlier-played check runs
/// *before* the series-id lookup and any error reporting. When no earlier
/// episode needs backfilling, this returns silently — no series-id lookup
/// is spent and a current episode that synced via its own provider ids
/// stays a clean Succeeded even when the series carries no show ids.
/// Failures are only reported once earlier episodes actually exist.
#[allow(clippy::too_many_arguments)]
async fn backfill_trakt_episodes<'a>(
    state: &SharedState,
    api: &etlp_sync::TraktApi,
    data: &'a PlaybackData,
    seasons: &mut TraktBackfillSeasons,
    cache: &mut ShowIdsCache,
    history_memo: &mut TraktShowHistoryMemo,
    out: &mut Vec<BackfillEntry>,
    out_meta: &mut Vec<(&'a PlaybackData, i64, Option<String>)>,
    report: &mut SyncBatchReport,
) {
    let cur_index = data.index.unwrap_or_default();
    let Some(season_i) = data.season_number else {
        return;
    };
    let Ok(season) = u32::try_from(season_i) else {
        return;
    };

    // Earlier played episodes first (see the doc comment): the local
    // (series, season) key dedupes the media-server query across entries
    // before any id lookup, and an empty earlier set returns silently.
    let season_key = (show_ids_cache_key(data), season_i);
    if !seasons.contains_key(&season_key) {
        // The query also emits the media-server watch-history debug line.
        let (played, _) = emby_played_backfill_capped(state, data, false).await;
        seasons.insert(
            season_key.clone(),
            TraktBackfillSeasonState {
                played,
                covered_up_to: None,
            },
        );
    }
    let Some(season_state) = seasons.get_mut(&season_key) else {
        return;
    };
    let earlier_episodes: Vec<PlayedEpisode> = season_state
        .played
        .iter()
        .filter(|p| {
            p.index < cur_index
                && season_state
                    .covered_up_to
                    .is_none_or(|covered| p.index >= covered)
        })
        .cloned()
        .collect();
    // Advance coverage before processing: queued or reported, this
    // earlier set must not be handled again by a later entry. A failure
    // retries on the next settlement, not within this batch.
    season_state.covered_up_to = Some(
        season_state
            .covered_up_to
            .map_or(cur_index, |covered| covered.max(cur_index)),
    );
    if earlier_episodes.is_empty() {
        return;
    }

    // Earlier episodes exist, so a failure below means backfill did not
    // happen and must be reported (divergence from upstream's silent
    // skip) instead of showing a clean Succeeded. `push_error` dedupes
    // the shared reason, so when the current episode already reported
    // the same cause this adds nothing; when the current episode synced
    // via its own provider ids, the outcome correctly degrades to
    // Partial.
    //
    // Show-level ids drive both the watched lookup and the mark payload.
    let mut show_ids = match fetch_series_trakt_ids_cached(state, data, cache)
        .await
    {
        Ok(Some(ids)) => ids,
        Ok(None) => {
            debug!(item = %data.media_title, "trakt: no show ids, skip backfill");
            report
                .group_mut(data)
                .trakt_mut()
                .push_error(crate::sync_notify::REASON_TRAKT_UNMATCHED);
            return;
        }
        Err(reason) => {
            warn!(
                item = %data.media_title,
                reason,
                "trakt: series lookup failed, skip backfill"
            );
            report.group_mut(data).trakt_mut().push_error(reason);
            return;
        }
    };

    // The show's history on Trakt (one whole-show history query). Reuses a
    // known `trakt` ID without extra `/search/*` calls; when resolving from
    // external IDs, also caches the canonical `slug` if returned.
    // Not-found reports REASON_TRAKT_UNMATCHED; a transient resolve
    // failure reports its classified reason instead (local deviation).
    let resolved =
        resolve_and_cache_show_target(state, api, data, &mut show_ids, cache)
            .await;
    let show_id = match resolved {
        ShowTargetResolution::Resolved(resolved) => resolved.trakt,
        failure => {
            if let Some(reason) = failure.failure_reason() {
                debug!(
                    item = %data.media_title,
                    reason,
                    "trakt: show unresolved, skip backfill"
                );
                report.group_mut(data).trakt_mut().push_error(reason);
            }
            return;
        }
    };
    // Local deviation (P1-5): memoized per show for this settlement
    // pass (see `TraktShowHistoryMemo`) — result and failure alike,
    // so neither a long history nor a failing endpoint is re-fetched
    // for every entry of the same show.
    let show_history = match history_memo.get(&show_id) {
        Some(Ok(h)) => h.clone(),
        Some(Err(reason)) => {
            let reason = *reason;
            debug!(
                show_id,
                reason,
                "trakt: show watch history failure memoized this \
                 settlement, skip backfill without re-fetching"
            );
            let tg = report.group_mut(data).trakt_mut();
            tg.push_error(reason);
            if tg.url.is_none() {
                tg.url = crate::sync_notify::trakt_direct_url(&show_ids, false);
            }
            return;
        }
        None => match api.show_watch_history(show_id).await {
            Ok(h) => {
                history_memo.insert(show_id, Ok(h.clone()));
                h
            }
            Err(e) => {
                warn!(
                    "trakt: fetch show watch history failed, skip backfill: {e}"
                );
                // A history-endpoint 404 (mid-pagination) is not an
                // unmatched item; demote before memoizing/reporting.
                let reason = crate::sync_notify::reason_without_unmatched(
                    crate::sync_notify::classify_sync_error(&e),
                );
                history_memo.insert(show_id, Err(reason));
                let tg = report.group_mut(data).trakt_mut();
                tg.push_error(reason);
                if tg.url.is_none() {
                    tg.url =
                        crate::sync_notify::trakt_direct_url(&show_ids, false);
                }
                return;
            }
        },
    };

    let mut already_watched: Vec<i64> = Vec::new();
    let mut to_mark_eps: Vec<&PlayedEpisode> = Vec::new();

    for ep in &earlier_episodes {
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

    let url = crate::sync_notify::trakt_direct_url(&show_ids, false);
    let built = build_backfill_episode_items(&show_ids, season, &to_mark_eps);
    for ep in to_mark_eps
        .iter()
        .filter(|ep| u32::try_from(ep.index).is_ok())
    {
        out_meta.push((data, ep.index, url.clone()));
    }
    out.extend(built);
}

// ── Sync batch outcome aggregation ────────────────────────────────────────────

#[derive(Default)]
struct TraktGroupReport {
    target_title: String,
    url: Option<String>,
    current_eps: Vec<i64>,
    backfill_eps: Vec<i64>,
    movie_ok: bool,
    errors: Vec<&'static str>,
    unmatched: bool,
}

impl TraktGroupReport {
    fn has_progress(&self) -> bool {
        self.movie_ok
            || !self.current_eps.is_empty()
            || !self.backfill_eps.is_empty()
    }

    fn push_error(&mut self, reason: &'static str) {
        // Local deviation: only an explicit resolve-not-found (or a
        // no-usable-ids item) may report REASON_TRAKT_UNMATCHED, and
        // those callers pass it directly. A stray classified 404
        // reaching here came from auth/history/another endpoint, so it
        // demotes to a plain request failure instead of claiming the
        // item is unmatched — and the Bangumi mapping wording can
        // never surface on a Trakt outcome.
        let reason = crate::sync_notify::reason_without_unmatched(reason);
        if !self.errors.contains(&reason) {
            self.errors.push(reason);
        }
    }

    fn into_outcome(self, is_movie: bool) -> crate::sync_notify::SyncOutcome {
        use crate::sync_notify::{REASON_TRAKT_UNMATCHED, SyncOutcome};
        let has_err = self.unmatched || !self.errors.is_empty();
        let reason = if !self.errors.is_empty() {
            self.errors.join(" / ")
        } else {
            REASON_TRAKT_UNMATCHED.to_owned()
        };
        if self.has_progress() {
            let parts = crate::sync_notify::build_episode_summary_parts(
                &self.current_eps,
                &self.backfill_eps,
                is_movie,
            );
            if has_err {
                SyncOutcome::Partial {
                    target_title: self.target_title,
                    current_summary: parts.current_summary,
                    backfill_summary: parts.backfill_summary,
                    backfill_count: parts.backfill_count,
                    backfill_single_segment: parts.backfill_single_segment,
                    episodes_summary: parts.combined_summary,
                    url: self.url,
                    reason,
                }
            } else {
                SyncOutcome::Succeeded {
                    target_title: self.target_title,
                    current_summary: parts.current_summary,
                    backfill_summary: parts.backfill_summary,
                    backfill_count: parts.backfill_count,
                    backfill_single_segment: parts.backfill_single_segment,
                    episodes_summary: parts.combined_summary,
                    url: self.url,
                }
            }
        } else if has_err {
            SyncOutcome::Failed {
                target_title: self.target_title,
                reason,
                url: self.url,
                open_mapping: false,
                mapping_hint: None,
                search_url: None,
            }
        } else {
            SyncOutcome::NoOp
        }
    }
}

struct BangumiSubjectReport {
    subject_id: u64,
    target_title: String,
    current_eps: Vec<i64>,
    backfill_eps: Vec<i64>,
    already_watched_eps: Vec<i64>,
    /// Local deviation: history (backfill) episodes this subject
    /// consumed as already watched on Bangumi. They are not displayed
    /// (a backfill-only already-watched subject stays a silent NoOp,
    /// as upstream), but they prove the subject exists, so a later
    /// write-phase 404 for the same subject must not be misrouted to
    /// ID Mapping. Without this field that evidence was dropped at
    /// the recording sites, which only kept current-session
    /// already-watched episodes.
    backfill_already_watched_eps: Vec<i64>,
    /// Local deviation: a failed backfill chunk proved the subject
    /// collection exists (or added it) before failing on a later
    /// write. Display-silent; only keeps a following 404 from
    /// being misrouted to ID Mapping.
    collection_confirmed: bool,
    movie_ok: bool,
    movie_already_watched: bool,
    errors: Vec<&'static str>,
}

impl BangumiSubjectReport {
    fn new(subject_id: u64, fallback_title: &str) -> Self {
        Self {
            subject_id,
            target_title: fallback_title.to_owned(),
            current_eps: Vec::new(),
            backfill_eps: Vec::new(),
            already_watched_eps: Vec::new(),
            backfill_already_watched_eps: Vec::new(),
            collection_confirmed: false,
            movie_ok: false,
            movie_already_watched: false,
            errors: Vec::new(),
        }
    }

    fn has_progress(&self) -> bool {
        self.movie_ok
            || !self.current_eps.is_empty()
            || !self.backfill_eps.is_empty()
    }

    fn has_already_watched(&self) -> bool {
        self.movie_already_watched || !self.already_watched_eps.is_empty()
    }

    /// Whether this settlement already proved the subject exists on
    /// Bangumi: freshly marked progress (including a chunked backfill
    /// whose earlier chunks succeeded before a later chunk failed),
    /// current-session already-watched, or backfill-only
    /// already-watched episodes. A confirmed subject's 404 is a plain
    /// request failure, never an unmatched/mapping report.
    fn has_confirmed_existing(&self) -> bool {
        self.has_progress()
            || self.has_already_watched()
            || !self.backfill_already_watched_eps.is_empty()
            || self.collection_confirmed
    }

    fn push_error(&mut self, reason: &'static str) {
        if !self.errors.contains(&reason) {
            self.errors.push(reason);
        }
    }

    fn is_actionable(&self) -> bool {
        self.has_progress()
            || !self.errors.is_empty()
            || self.has_already_watched()
    }

    fn into_outcome(self, is_movie: bool) -> crate::sync_notify::SyncOutcome {
        use crate::sync_notify::SyncOutcome;
        let url =
            Some(crate::sync_notify::bangumi_subject_url(self.subject_id));
        let has_err = !self.errors.is_empty();
        if self.has_progress() {
            let parts = crate::sync_notify::build_episode_summary_parts(
                &self.current_eps,
                &self.backfill_eps,
                is_movie,
            );
            if has_err {
                SyncOutcome::Partial {
                    target_title: self.target_title,
                    current_summary: parts.current_summary,
                    backfill_summary: parts.backfill_summary,
                    backfill_count: parts.backfill_count,
                    backfill_single_segment: parts.backfill_single_segment,
                    episodes_summary: parts.combined_summary,
                    url,
                    reason: self.errors.join(" / "),
                }
            } else {
                SyncOutcome::Succeeded {
                    target_title: self.target_title,
                    current_summary: parts.current_summary,
                    backfill_summary: parts.backfill_summary,
                    backfill_count: parts.backfill_count,
                    backfill_single_segment: parts.backfill_single_segment,
                    episodes_summary: parts.combined_summary,
                    url,
                }
            }
        } else if has_err && self.has_already_watched() {
            // Local deviation: already-watched plus a failure is a
            // Partial, not a Failed that hides the watched side (and
            // whose reason must not promise a mapping entry).
            let parts = crate::sync_notify::build_episode_summary_parts(
                &self.already_watched_eps,
                &[],
                is_movie,
            );
            SyncOutcome::Partial {
                target_title: self.target_title,
                current_summary: parts.current_summary,
                backfill_summary: parts.backfill_summary,
                backfill_count: parts.backfill_count,
                backfill_single_segment: parts.backfill_single_segment,
                episodes_summary: parts.combined_summary,
                url,
                reason: self.errors.join(" / "),
            }
        } else if has_err {
            SyncOutcome::Failed {
                target_title: self.target_title,
                reason: self.errors.join(" / "),
                url,
                open_mapping: false,
                mapping_hint: None,
                search_url: None,
            }
        } else if self.has_already_watched() {
            let parts = crate::sync_notify::build_episode_summary_parts(
                &self.already_watched_eps,
                &[],
                is_movie,
            );
            SyncOutcome::AlreadyWatched {
                target_title: self.target_title,
                current_summary: parts.current_summary,
                episodes_summary: parts.combined_summary,
                url,
            }
        } else {
            SyncOutcome::NoOp
        }
    }
}

/// Build an optional Bangumi ID Mapping prefill prefix from media-server
/// provider IDs (stored under PascalCase keys `"Tmdb"`, `"Tvdb"`, `"Imdb"`).
///
/// Returns `None` when no usable provider ID is present or when a TV season is
/// `<= 0` (e.g. `S0` specials, which `bangumi_map` rejects).
fn build_bangumi_mapping_hint(
    provider_ids: &std::collections::BTreeMap<String, String>,
    season_number: Option<i64>,
    is_movie: bool,
) -> Option<String> {
    const PROVIDERS: [(&str, &str); 3] =
        [("Tmdb", "tmdb"), ("Tvdb", "tvdb"), ("Imdb", "imdb")];

    if !is_movie && matches!(season_number, Some(s) if s <= 0) {
        return None;
    }

    for &(key, dsl) in &PROVIDERS {
        let Some(raw_id) = provider_ids.get(key).map(|v| v.trim()) else {
            continue;
        };
        if raw_id.is_empty() {
            continue;
        }
        let prefix = if is_movie {
            format!("{dsl}:{raw_id}|type:movie -> bgm:")
        } else if let Some(s) = season_number {
            format!("{dsl}:{raw_id}|type:tv|S{s} -> bgm:")
        } else {
            format!("{dsl}:{raw_id}|type:tv -> bgm:")
        };
        // Validate against the authoritative `bangumi_map` parser so malformed
        // provider IDs (e.g. non-numeric TMDB or IMDb without `tt`) fall back
        // to the next valid provider or `None`.
        let probe = format!("{prefix}1");
        if etlp_sync::parse_mapping(&probe).is_ok() {
            return Some(prefix);
        }
    }
    None
}

/// Snapshot of the `[bangumi]` configuration keys that shape subject
/// resolution and are worth reporting inside a failure diagnostic.
#[derive(Clone)]
struct BangumiDiagConfig {
    date_preference: &'static str,
    genres: String,
    title_search_fallback: bool,
    history_follow_media_server: bool,
}

/// Build the sanitized diagnostic seed for one Bangumi entry from media-server
/// metadata plus the `[bangumi]` configuration snapshot.
///
/// `reason` and `timestamp_ms` are filled in when the record is finalised, so a
/// record that ends up succeeding never carries a diagnostic at all.
fn build_bangumi_diagnostic(
    data: &PlaybackData,
    diag_cfg: &BangumiDiagConfig,
) -> crate::sync_notify::BangumiSyncDiagnostic {
    let is_movie = data.item_type.eq_ignore_ascii_case("movie");
    let series_name = if is_movie {
        clean_movie_title(data)
    } else {
        crate::sync_notify::media_base_title(
            &data.series_name,
            &data.media_title,
        )
    };
    let original_title = Some(data.original_title.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let season_number = if is_movie {
        None
    } else {
        data.season_number.and_then(|s| u32::try_from(s).ok())
    };
    let episodes: Vec<u32> = data
        .index
        .filter(|i| *i > 0)
        .and_then(|i| u32::try_from(i).ok())
        .into_iter()
        .collect();
    let tmdb_id = data
        .provider_ids
        .get("Tmdb")
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .map(str::to_owned);
    let emby_episode_air_date = data
        .premiere_date
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(str::to_owned);
    crate::sync_notify::BangumiSyncDiagnostic {
        series_name,
        original_title,
        media_type: if is_movie {
            "movie".to_owned()
        } else {
            "episode".to_owned()
        },
        season_number,
        episodes,
        tmdb_id,
        emby_series_premiere: None,
        emby_episode_air_date,
        tmdb_series_premiere: None,
        tmdb_episode_air_date: None,
        date_preference: diag_cfg.date_preference.to_owned(),
        genres: diag_cfg.genres.clone(),
        title_search_fallback: diag_cfg.title_search_fallback,
        history_follow_media_server: diag_cfg.history_follow_media_server,
        subject_map_hit: false,
        reason: String::new(),
        timestamp_ms: 0,
    }
}

/// Join every Bangumi failure reason recorded for one sync group, or `None`
/// when nothing failed (so no diagnostic is attached to the record).
fn collect_bangumi_failure_reasons(
    group_errors: &[&'static str],
    bgm_results: &[crate::sync_notify::SyncPlatformResult],
) -> Option<String> {
    use crate::sync_notify::SyncOutcome;

    let mut reasons: Vec<String> = Vec::new();
    for err in group_errors {
        let trimmed = err.trim();
        if !trimmed.is_empty() && !reasons.iter().any(|r| r == trimmed) {
            reasons.push(trimmed.to_owned());
        }
    }
    for result in bgm_results {
        if let SyncOutcome::Failed { reason, .. }
        | SyncOutcome::Partial { reason, .. } = &result.outcome
        {
            let trimmed = reason.trim();
            if !trimmed.is_empty() && !reasons.iter().any(|r| r == trimmed) {
                reasons.push(trimmed.to_owned());
            }
        }
    }
    if reasons.is_empty() {
        None
    } else {
        Some(reasons.join(" / "))
    }
}

/// Add an episode number to a diagnostic's episode list, keeping it sorted and
/// duplicate-free. Non-positive or out-of-range numbers are ignored.
fn push_diag_episode(
    diag: &mut crate::sync_notify::BangumiSyncDiagnostic,
    index: i64,
) {
    let Ok(ep) = u32::try_from(index) else {
        return;
    };
    if ep == 0 || diag.episodes.contains(&ep) {
        return;
    }
    diag.episodes.push(ep);
    diag.episodes.sort_unstable();
}

struct SyncGroupReport {
    title: String,
    series_title: String,
    season_label: Option<String>,
    is_movie: bool,
    trakt: Option<TraktGroupReport>,
    bangumi_subjects: std::collections::BTreeMap<u64, BangumiSubjectReport>,
    bangumi_errors: Vec<&'static str>,
    allow_bangumi_search_fallback: bool,
    open_mapping: bool,
    mapping_hint: Option<String>,
    /// Local deviation: subjects whose write/resolve-phase 404
    /// contributed the group-level unmatched (`open_mapping`) report.
    /// Tracked per subject so aggregation can revoke the stale
    /// group Failed when the same subject later succeeds in this
    /// settlement, without revoking an unmatched that belongs to a
    /// different (or unknown) subject.
    bangumi_unmatched_subjects: std::collections::BTreeSet<u64>,
    /// Local deviation: the group unmatched also (or instead) came
    /// from a source with no subject id (search/movie unmatched), so
    /// no subject success can revoke it. Known residual: a Phase-1
    /// anchor that resolves unmatched and is then claimed by a
    /// subject another anchor opens in the same settlement keeps
    /// this group Failed(open_mapping) beside that subject's
    /// Succeeded — display-only (the episode is marked, guards
    /// commit, nothing repeats next settlement), recorded rather
    /// than threading anchor attribution through revocation.
    bangumi_unmatched_unattributed: bool,
    /// Sanitized Bangumi diagnostic seed for this group. Only emitted on the
    /// record when the group ends up with a failure, partial failure, or
    /// unmatched outcome.
    bangumi_diagnostic: Option<crate::sync_notify::BangumiSyncDiagnostic>,
    /// Safe media-server playback metadata for timeline jump-back and
    /// local-only history rendering.
    playback: Option<crate::sync_notify::PlaybackMeta>,
    /// Completed episode numbers observed locally in this settlement batch.
    local_watched_eps: Vec<i64>,
    /// Whether a completed movie was observed locally in this settlement batch.
    local_watched_movie: bool,
    /// Whether `record_local_playback` marked this group as a completed local
    /// playback (so local-only records are emitted even with no sync results).
    has_local_playback: bool,
}

fn build_playback_meta(
    data: &PlaybackData,
) -> Option<crate::sync_notify::PlaybackMeta> {
    let server = data.server.as_str().to_owned();
    let item_id = non_empty_trimmed(&data.item_id);
    let series_id = non_empty_trimmed(&data.series_id);
    let item_type = non_empty_trimmed(&data.item_type);
    let host_label = crate::sync_notify::sanitize_host_label(&data.netloc);
    let web_url = item_id.as_deref().and_then(|id| {
        crate::sync_notify::build_playback_web_url(
            &server,
            &data.scheme,
            &data.netloc,
            id,
        )
    });
    if item_id.is_none() && series_id.is_none() && host_label.is_none() {
        return None;
    }
    Some(crate::sync_notify::PlaybackMeta {
        server,
        item_id,
        series_id,
        season_number: data.season_number,
        index: data.index,
        item_type,
        host_label,
        web_url,
        // Opaque hashed account dimension so two accounts on one
        // server never share a toast dedup tag; the raw user id
        // itself is not persisted on the record.
        account_key: crate::sync_notify::toast_account_key(&data.user_id),
    })
}

fn non_empty_trimmed(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_owned())
    }
}

impl SyncGroupReport {
    fn new(data: &PlaybackData) -> Self {
        let is_movie = data.item_type.eq_ignore_ascii_case("movie");
        let series_title = if is_movie {
            clean_movie_title(data)
        } else {
            crate::sync_notify::media_base_title(
                &data.series_name,
                &data.media_title,
            )
        };
        let season_label =
            crate::sync_notify::format_season_tag(data.season_number, is_movie);
        let title = if let Some(s) = &season_label {
            format!("{series_title} {s}")
        } else {
            series_title.clone()
        };
        Self {
            title,
            series_title,
            season_label,
            is_movie,
            trakt: None,
            bangumi_subjects: std::collections::BTreeMap::new(),
            bangumi_errors: Vec::new(),
            allow_bangumi_search_fallback: false,
            open_mapping: false,
            mapping_hint: None,
            bangumi_unmatched_subjects: std::collections::BTreeSet::new(),
            bangumi_unmatched_unattributed: false,
            bangumi_diagnostic: None,
            playback: build_playback_meta(data),
            local_watched_eps: Vec::new(),
            local_watched_movie: false,
            has_local_playback: false,
        }
    }

    /// Store (or replace) the sanitized diagnostic for this group.
    fn store_bangumi_diagnostic(
        &mut self,
        diag: &crate::sync_notify::BangumiSyncDiagnostic,
    ) {
        self.bangumi_diagnostic = Some(diag.clone());
    }

    /// Seed the diagnostic for this group only when it carries none yet.
    ///
    /// An initial seed must never clobber an already-enriched snapshot of the
    /// same group (episodes, TMDB id, series premiere) written by an earlier
    /// pass.
    fn seed_bangumi_diagnostic(
        &mut self,
        diag: &crate::sync_notify::BangumiSyncDiagnostic,
    ) {
        if self.bangumi_diagnostic.is_none() {
            self.bangumi_diagnostic = Some(diag.clone());
        }
    }

    fn trakt_mut(&mut self) -> &mut TraktGroupReport {
        self.trakt.get_or_insert_with(|| TraktGroupReport {
            // Keep the clean series/movie title; season prefixes are composed
            // separately by Overview (`S1E10`) and notification formatting.
            target_title: self.series_title.clone(),
            ..TraktGroupReport::default()
        })
    }

    fn bangumi_subject_mut(
        &mut self,
        subject_id: u64,
    ) -> &mut BangumiSubjectReport {
        let title = self.series_title.clone();
        self.bangumi_subjects
            .entry(subject_id)
            .or_insert_with(|| BangumiSubjectReport::new(subject_id, &title))
    }

    fn push_bangumi_error(&mut self, reason: &'static str) {
        if !self.bangumi_errors.contains(&reason) {
            self.bangumi_errors.push(reason);
        }
    }

    /// Local deviation: a resolved subject that consumed none of the
    /// completed episodes is a visible unmatched failure, not a silent
    /// drop. Dedupe against any error already recorded for this subject
    /// (or the group-level unmatched) so one cause reports once. This
    /// never writes the negative cache — the caller keeps the guard
    /// uncommitted so the next settlement retries.
    ///
    /// The reason is `REASON_EPISODE_UNMATCHED`, not
    /// `REASON_UNMATCHED`: the outcome shows the subject entry with
    /// no mapping jump, so the wording must not promise one.
    fn push_bangumi_unconsumed(&mut self, subject_id: u64) {
        // Always record at subject level; aggregation drops this
        // error when a group-level unmatched survives (one cause,
        // one report), but keeps it when that unmatched is revoked
        // by a later success — deduping here against a revocable
        // group unmatched silently swallowed the unconsumed
        // episode when revocation removed the group report.
        let sr = self.bangumi_subject_mut(subject_id);
        if sr.errors.is_empty() {
            sr.push_error(crate::sync_notify::REASON_EPISODE_UNMATCHED);
        }
    }

    fn push_bangumi_search_error(
        &mut self,
        reason: &'static str,
        provider_ids: &std::collections::BTreeMap<String, String>,
        season_number: Option<i64>,
    ) {
        if reason == crate::sync_notify::REASON_UNMATCHED {
            self.push_bangumi_unmatched(provider_ids, season_number);
        } else {
            self.push_bangumi_error(reason);
            self.allow_bangumi_search_fallback = true;
        }
    }

    async fn record_bangumi_resolve_error(
        &mut self,
        api: &etlp_sync::BangumiApi,
        err: &etlp_sync::BangumiResolveError,
        provider_ids: &std::collections::BTreeMap<String, String>,
        season_number: Option<i64>,
    ) {
        let reason = crate::sync_notify::classify_sync_error(&err.error);
        if reason == crate::sync_notify::REASON_UNMATCHED {
            // Attribute the unmatched to the locked subject when one
            // is known, so a later success of that same subject in
            // this settlement revokes the stale group report at
            // aggregation instead of showing Failed(open_mapping)
            // beside its Succeeded.
            if let Some(hint) = &err.locked_subject {
                // Same routing as record_bangumi_subject_error: a
                // subject already confirmed existing keeps its entry
                // with a demoted reason; otherwise prior subject
                // errors migrate to the group so the resolve 404
                // does not produce two Failed entries for one cause.
                if self
                    .bangumi_subjects
                    .get(&hint.subject_id)
                    .is_some_and(|sr| sr.has_confirmed_existing())
                {
                    self.bangumi_subject_mut(hint.subject_id).push_error(
                        crate::sync_notify::reason_without_unmatched(reason),
                    );
                } else {
                    if let Some(prev) =
                        self.bangumi_subjects.remove(&hint.subject_id)
                    {
                        for e in prev.errors {
                            self.push_bangumi_error(e);
                        }
                    }
                    self.push_bangumi_unmatched_subject(
                        hint.subject_id,
                        provider_ids,
                        season_number,
                    );
                }
            } else {
                self.push_bangumi_unmatched(provider_ids, season_number);
            }
            return;
        }
        if let Some(hint) = &err.locked_subject {
            let fallback_title = self.series_title.clone();
            let hint_title = hint.title.trim().to_owned();
            let existing_title = self
                .bangumi_subject_mut(hint.subject_id)
                .target_title
                .clone();
            let next_title = if existing_title.is_empty()
                || existing_title == fallback_title
            {
                if !hint_title.is_empty() {
                    Some(hint_title)
                } else {
                    // Pure in-memory Moka cache read (zero network requests).
                    Some(
                        fetch_bangumi_title(
                            api,
                            hint.subject_id,
                            &fallback_title,
                        )
                        .await,
                    )
                }
            } else {
                None
            };
            let sr = self.bangumi_subject_mut(hint.subject_id);
            if let Some(title) = next_title {
                sr.target_title = title;
            }
            sr.push_error(reason);
        } else {
            self.push_bangumi_search_error(reason, provider_ids, season_number);
        }
    }

    fn push_bangumi_unmatched(
        &mut self,
        provider_ids: &std::collections::BTreeMap<String, String>,
        season_number: Option<i64>,
    ) {
        self.bangumi_unmatched_unattributed = true;
        self.note_bangumi_unmatched(provider_ids, season_number);
    }

    /// Group unmatched attributed to one subject (see
    /// `bangumi_unmatched_subjects`): revocable at aggregation if
    /// that subject later succeeds in this settlement.
    fn push_bangumi_unmatched_subject(
        &mut self,
        subject_id: u64,
        provider_ids: &std::collections::BTreeMap<String, String>,
        season_number: Option<i64>,
    ) {
        self.bangumi_unmatched_subjects.insert(subject_id);
        self.note_bangumi_unmatched(provider_ids, season_number);
    }

    fn note_bangumi_unmatched(
        &mut self,
        provider_ids: &std::collections::BTreeMap<String, String>,
        season_number: Option<i64>,
    ) {
        self.push_bangumi_error(crate::sync_notify::REASON_UNMATCHED);
        self.open_mapping = true;
        if self.mapping_hint.is_none() {
            self.mapping_hint = build_bangumi_mapping_hint(
                provider_ids,
                season_number,
                self.is_movie,
            );
        }
    }

    async fn record_bangumi_subject_error(
        &mut self,
        api: &etlp_sync::BangumiApi,
        subject_id: u64,
        fallback_title: &str,
        reason: &'static str,
        provider_ids: &std::collections::BTreeMap<String, String>,
        season_number: Option<i64>,
    ) {
        // Local deviation: a 404 for a subject this settlement has
        // not confirmed to exist routes to the group unmatched
        // (open_mapping + search), attributed to the subject so a
        // later success revokes it. Prior subject errors migrate to
        // the group so one cause still reports once, in one entry.
        // A confirmed subject (marked progress incl. chunked partial
        // success, current already-watched, or backfill-only
        // already-watched) instead keeps its subject entry and the
        // 404 demotes to a plain request failure: mapping cannot fix
        // a subject that demonstrably exists.
        if reason == crate::sync_notify::REASON_UNMATCHED
            && !self
                .bangumi_subjects
                .get(&subject_id)
                .is_some_and(|sr| sr.has_confirmed_existing())
        {
            if let Some(prev) = self.bangumi_subjects.remove(&subject_id) {
                for err in prev.errors {
                    self.push_bangumi_error(err);
                }
            }
            self.push_bangumi_unmatched_subject(
                subject_id,
                provider_ids,
                season_number,
            );
            return;
        }
        let reason = crate::sync_notify::reason_without_unmatched(reason);
        let title = fetch_bangumi_title(api, subject_id, fallback_title).await;
        let sr = self.bangumi_subject_mut(subject_id);
        if sr.target_title.is_empty()
            || sr.target_title == fallback_title
            || title != fallback_title
        {
            sr.target_title = title;
        }
        sr.push_error(reason);
    }

    /// Record one backfill collection result on its subject report,
    /// before any accompanying error is routed through
    /// `record_bangumi_subject_error` — the guard there must see
    /// every form of confirmed existence this result carries:
    /// freshly marked episodes (current vs backfill), current-session
    /// already-watched, and backfill-only already-watched (consumed
    /// but neither marked nor completed this session; recorded in
    /// `backfill_already_watched_eps`, display-silent). Chunked
    /// partial success arrives here as the earlier chunks'
    /// marked/consumed indices alongside the later chunk's error
    /// (see `process_backfill_collection`).
    async fn record_bangumi_backfill(
        &mut self,
        api: &etlp_sync::BangumiApi,
        subject_id: u64,
        fallback_title: &str,
        bf_res: &BackfillCollectionResult,
        season_completed_indices: &std::collections::HashSet<i64>,
    ) {
        let mut already_watched_current: Vec<i64> = Vec::new();
        let mut backfill_already_watched: Vec<i64> = Vec::new();
        for &idx in &bf_res.consumed_indices {
            if bf_res.marked_indices.contains(&idx) {
                continue;
            }
            if season_completed_indices.contains(&idx) {
                already_watched_current.push(idx);
            } else {
                backfill_already_watched.push(idx);
            }
        }
        // Failed-chunk evidence: already-watched indices gathered
        // before the failing write, split current vs backfill the
        // same way as consumed ones.
        for &idx in &bf_res.already_watched_indices {
            if season_completed_indices.contains(&idx) {
                if !already_watched_current.contains(&idx) {
                    already_watched_current.push(idx);
                }
            } else if !backfill_already_watched.contains(&idx) {
                backfill_already_watched.push(idx);
            }
        }
        if bf_res.marked_indices.is_empty()
            && already_watched_current.is_empty()
            && backfill_already_watched.is_empty()
            && !bf_res.collection_confirmed
        {
            return;
        }
        let title = fetch_bangumi_title(api, subject_id, fallback_title).await;
        let sr = self.bangumi_subject_mut(subject_id);
        sr.target_title = title;
        for &idx in &bf_res.marked_indices {
            if season_completed_indices.contains(&idx) {
                sr.current_eps.push(idx);
            } else {
                sr.backfill_eps.push(idx);
            }
        }
        sr.already_watched_eps.extend(already_watched_current);
        sr.backfill_already_watched_eps
            .extend(backfill_already_watched);
        sr.collection_confirmed |= bf_res.collection_confirmed;
    }
}

struct SyncBatchReport {
    groups: std::collections::BTreeMap<String, SyncGroupReport>,
    /// `[gui] local_playback_history` snapshot for this settlement
    /// (default on). Gates only local-only records in
    /// [`Self::into_summary`]: with it off, a group that produced no
    /// Bangumi / Trakt result emits nothing, so no local playback
    /// record is persisted. Groups with sync results always emit —
    /// including playback metadata and watched summary — so
    /// configured-sync JSONL history is unchanged by the opt-out.
    local_playback_history: bool,
}

impl Default for SyncBatchReport {
    fn default() -> Self {
        Self {
            groups: std::collections::BTreeMap::new(),
            local_playback_history: true,
        }
    }
}

/// Decide whether `candidate` should replace `existing` playback metadata on a
/// group record. Keeps jump-back deterministic even when `completed_entries()`
/// iterates a `HashMap` in arbitrary order: prefer metadata with a `web_url`
/// and the highest episode `index`, then break remaining ties (same episode
/// as multiple files, or both without an index) by a stable lexicographic
/// order over every other field, so the winner never depends on which
/// candidate happened to be visited first.
/// Lexicographic tie-breaker key for [`should_replace_playback`]:
/// season, item, jump URL, series, server, host, item type.
type PlaybackTieKey<'a> = (
    Option<i64>,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    &'a str,
    Option<&'a str>,
    Option<&'a str>,
);

fn should_replace_playback(
    existing: Option<&crate::sync_notify::PlaybackMeta>,
    candidate: &crate::sync_notify::PlaybackMeta,
) -> bool {
    let Some(old) = existing else {
        return true;
    };
    // Primary ranking: jumpable (`web_url`) first, then highest
    // episode index (`None` sorts below any `Some`).
    let primary =
        |m: &crate::sync_notify::PlaybackMeta| (m.web_url.is_some(), m.index);
    match primary(candidate).cmp(&primary(old)) {
        std::cmp::Ordering::Greater => return true,
        std::cmp::Ordering::Less => return false,
        std::cmp::Ordering::Equal => {}
    }
    // Total-order tie-breaker over the remaining identity fields;
    // the lexicographically greatest wins. Identical metadata
    // compares equal and keeps the existing entry.
    fn tie_key(m: &crate::sync_notify::PlaybackMeta) -> PlaybackTieKey<'_> {
        (
            m.season_number,
            m.item_id.as_deref(),
            m.web_url.as_deref(),
            m.series_id.as_deref(),
            m.server.as_str(),
            m.host_label.as_deref(),
            m.item_type.as_deref(),
        )
    }
    tie_key(candidate) > tie_key(old)
}

impl SyncBatchReport {
    fn group_mut(&mut self, data: &PlaybackData) -> &mut SyncGroupReport {
        let key = sync_group_key(data);
        self.groups
            .entry(key)
            .or_insert_with(|| SyncGroupReport::new(data))
    }

    /// Record a completed local playback entry into the batch report so even
    /// users without Bangumi/Trakt sync configured receive a deduplicated
    /// local timeline entry with a safe jump-back URL.
    fn record_local_playback(&mut self, data: &PlaybackData) {
        let g = self.group_mut(data);
        g.has_local_playback = true;
        if let Some(meta) = build_playback_meta(data)
            && should_replace_playback(g.playback.as_ref(), &meta)
        {
            g.playback = Some(meta);
        }
        if g.is_movie {
            g.local_watched_movie = true;
        } else if let Some(ep) = data.index
            && !g.local_watched_eps.contains(&ep)
        {
            g.local_watched_eps.push(ep);
        }
    }

    fn into_summary(self) -> crate::sync_notify::SyncBatchSummary {
        use crate::sync_notify::{
            SyncBatchSummary, SyncOutcome, SyncPlatform, SyncPlatformResult,
            SyncRecord, next_record_id, now_timestamp_ms,
        };
        let timestamp_ms = now_timestamp_ms();
        let mut items = Vec::new();
        for (_, g) in self.groups {
            let is_movie = g.is_movie;
            let base_title = g.title;
            let series_title = g.series_title;
            let season_label = g.season_label;
            let playback = g.playback;
            let has_local_playback = g.has_local_playback;

            let mut watched_eps: Vec<i64> = g.local_watched_eps;
            let mut watched_movie = g.local_watched_movie;
            for sr in g.bangumi_subjects.values() {
                watched_eps.extend_from_slice(&sr.current_eps);
                watched_eps.extend_from_slice(&sr.already_watched_eps);
                if sr.movie_ok || sr.movie_already_watched {
                    watched_movie = true;
                }
            }
            if let Some(trakt) = &g.trakt {
                watched_eps.extend_from_slice(&trakt.current_eps);
                if trakt.movie_ok {
                    watched_movie = true;
                }
            }
            let watched_summary = if is_movie {
                if watched_movie {
                    "电影".to_owned()
                } else {
                    String::new()
                }
            } else {
                crate::sync_notify::format_episode_ranges(&watched_eps)
            };

            // Local deviation: revoke a stale group unmatched
            // (Failed + open_mapping) when every subject it was
            // attributed to later confirmed existing in this same
            // settlement (404-then-success order; the reverse order
            // is already guarded in `record_bangumi_subject_error`).
            // An unattributed unmatched, or one attributed to a
            // subject that never confirmed, stays. Other group
            // errors (e.g. a migrated timeout) stay too, but lose
            // the mapping entry that only the revoked unmatched
            // justified.
            let mut bangumi_errors = g.bangumi_errors;
            let mut open_mapping = g.open_mapping;
            let mut mapping_hint = g.mapping_hint;
            let unmatched_revoked = !g.bangumi_unmatched_unattributed
                && !g.bangumi_unmatched_subjects.is_empty()
                && g.bangumi_unmatched_subjects.iter().all(|subject_id| {
                    g.bangumi_subjects
                        .get(subject_id)
                        .is_some_and(|sr| sr.has_confirmed_existing())
                });
            if unmatched_revoked {
                bangumi_errors
                    .retain(|r| *r != crate::sync_notify::REASON_UNMATCHED);
                open_mapping = false;
                mapping_hint = None;
            }
            // One cause, one report: a surviving group unmatched
            // already covers subject-level unconsumed errors; a
            // revoked one does not, so they stay visible then.
            let mut bangumi_subjects = g.bangumi_subjects;
            if bangumi_errors.contains(&crate::sync_notify::REASON_UNMATCHED) {
                for sr in bangumi_subjects.values_mut() {
                    sr.errors.retain(|r| {
                        *r != crate::sync_notify::REASON_EPISODE_UNMATCHED
                    });
                }
            }

            let mut bgm_results: Vec<SyncPlatformResult> = Vec::new();
            let mut bgm_backfill_total: usize = 0;

            for sr in bangumi_subjects.into_values() {
                if !sr.is_actionable() {
                    continue;
                }
                let outcome = sr.into_outcome(is_movie);
                if outcome.is_actionable() {
                    bgm_backfill_total = bgm_backfill_total
                        .saturating_add(outcome.backfill_count());
                    bgm_results.push(SyncPlatformResult {
                        platform: SyncPlatform::Bangumi,
                        outcome,
                    });
                }
            }
            if !bangumi_errors.is_empty() {
                let fallback_url =
                    if !open_mapping && g.allow_bangumi_search_fallback {
                        crate::sync_notify::bangumi_search_url(&series_title)
                    } else {
                        None
                    };
                let search_url = if open_mapping {
                    crate::sync_notify::bangumi_search_url(&series_title)
                } else {
                    None
                };
                bgm_results.push(SyncPlatformResult {
                    platform: SyncPlatform::Bangumi,
                    outcome: SyncOutcome::Failed {
                        target_title: series_title.clone(),
                        reason: bangumi_errors.join(" / "),
                        url: fallback_url,
                        open_mapping,
                        mapping_hint,
                        search_url,
                    },
                });
            }
            // Prioritize failures and current-session watched subjects ahead of
            // backfill-only entries while preserving subject_id order within
            // each tier.
            bgm_results.sort_by_key(|r| r.outcome.display_priority());

            // Attach the sanitized diagnostic only when this group actually
            // failed, partially failed, or went unmatched. Successful and
            // already-watched records stay diagnostic-free.
            // Local deviation: collect from the revocation-filtered
            // errors, so a revoked stale unmatched does not attach
            // a diagnostic (or its reason) to a succeeded record.
            let bangumi_diagnostic =
                collect_bangumi_failure_reasons(&bangumi_errors, &bgm_results)
                    .map(|reason| {
                        let mut diag = g.bangumi_diagnostic.unwrap_or_default();
                        diag.reason = reason;
                        diag.timestamp_ms = timestamp_ms;
                        diag
                    });

            let mut results = bgm_results;

            let trakt_outcome = g
                .trakt
                .map(|t| t.into_outcome(is_movie))
                .unwrap_or(SyncOutcome::NoOp);
            let trakt_backfill_total = trakt_outcome.backfill_count();
            if trakt_outcome.is_actionable() {
                results.push(SyncPlatformResult {
                    platform: SyncPlatform::Trakt,
                    outcome: trakt_outcome,
                });
            }

            if !results.is_empty()
                || (self.local_playback_history
                    && has_local_playback
                    && playback.is_some())
            {
                items.push(SyncRecord {
                    id: next_record_id(),
                    timestamp_ms,
                    title: base_title,
                    series_title,
                    season_label,
                    watched_summary,
                    backfill_count: bgm_backfill_total
                        .max(trakt_backfill_total),
                    is_movie,
                    results,
                    bangumi_diagnostic,
                    playback,
                });
            }
        }
        items.sort_by_key(SyncRecord::display_priority);
        SyncBatchSummary {
            timestamp_ms,
            items,
        }
    }
}

/// Whether a Trakt episode is an intentional S0/E0 no-op when no usable IDs
/// are available.
fn is_s0_or_e0_episode(
    kind: etlp_sync::TraktItemKind,
    data: &PlaybackData,
) -> bool {
    kind == etlp_sync::TraktItemKind::Episode
        && (data.season_number == Some(0) || data.index == Some(0))
}

fn sync_group_key(data: &PlaybackData) -> String {
    // Server-kind and account dimensions mirror `show_ids_cache_key` so
    // two accounts (or Emby vs Jellyfin) on one host never merge into a
    // single report group.
    if data.item_type.eq_ignore_ascii_case("movie") {
        format!(
            "movie:{}:{}:{}:{}",
            data.server.as_str(),
            data.netloc,
            data.user_id,
            data.item_id
        )
    } else {
        let series = if data.series_id.is_empty() {
            &data.item_id
        } else {
            &data.series_id
        };
        format!(
            "tv:{}:{}:{}:{}:{:?}",
            data.server.as_str(),
            data.netloc,
            data.user_id,
            series,
            data.season_number
        )
    }
}

/// Clean display title for Bangumi movie fallbacks: prefer the media server's
/// `item_name`; otherwise strip the filename suffix carried by `media_title`.
fn clean_movie_title(data: &PlaybackData) -> String {
    let item_name = data.item_name.trim();
    if !item_name.is_empty() {
        return item_name.to_owned();
    }
    let media = data.media_title.trim();
    let head = media.split('|').next().unwrap_or(media).trim();
    if head.is_empty() {
        media.to_owned()
    } else {
        head.to_owned()
    }
}

/// Best-effort Bangumi subject title lookup from the in-memory read cache
/// (prefers Chinese `name_cn`). Never issues extra network requests; falls
/// back to the media server title on cache miss.
async fn fetch_bangumi_title(
    api: &etlp_sync::BangumiApi,
    subject_id: u64,
    fallback: &str,
) -> String {
    api.cached_subject_title(subject_id)
        .await
        .unwrap_or_else(|| fallback.to_owned())
}

/// Owned form of [`SyncEntry`] for the background settlement task:
/// `SyncEntry` borrows the episode metadata from the player manager,
/// which is dropped when the play chain returns.
struct OwnedSyncEntry {
    stop_sec: i64,
    progress: f64,
    completed: bool,
    played_marked: bool,
    data: PlaybackData,
}

fn own_sync_entries(entries: &[SyncEntry<'_>]) -> Vec<OwnedSyncEntry> {
    entries
        .iter()
        .map(|e| OwnedSyncEntry {
            stop_sec: e.stop_sec,
            progress: e.progress,
            completed: e.completed,
            played_marked: e.played_marked,
            data: e.data.clone(),
        })
        .collect()
}

/// Hand post-playback settlement to a background task.
///
/// Test seam for the gate/serialization behavior; production
/// settlements go through `spawn_playback_settlement` (persisted
/// intent + account check), which shares the queue/lock below.
///
/// Local deviation from upstream's serial chain (sync awaited before
/// session cleanup): the local selector gates new plays on
/// `active_players`, so awaiting a slow/failing Trakt/Bangumi sync
/// there blocked the next play with a misleading 409 long after mpv
/// exited. Here `active_players` is decremented synchronously —
/// the player has exited and progress is written back — while the
/// sync itself runs serialized behind the process-global
/// `settlement_lock` so settlements still never overlap each other,
/// even across an in-process server restart. Pending settlements
/// are registered in the bounded/coalescing `settlement_queue`
/// (depth logged on enqueue/dequeue).
///
/// Crash recovery is *not* provided by the persisted active
/// session: that file only lets a restart reconnect to a still
/// running mpv, and an unreachable orphan is pruned without ever
/// settling. True settlement replay comes from the persisted
/// settlement intent (see [`SettlementIntent`]), written before
/// enqueueing and removed only after the sync completes.
///
/// Config is read when the queued sync actually runs, so it may
/// see a newer config than at player exit; the account-identity
/// fingerprint captured at enqueue (see
/// [`account_fingerprint`]) guards against settling into a
/// different Bangumi/Trakt account than the one current at player
/// exit. Callers must have incremented `active_players` and must
/// not decrement it again.
#[cfg(test)]
fn spawn_settlement<F>(
    state: SharedState,
    session_id: usize,
    sync: F,
) -> tokio::task::JoinHandle<()>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    state.active_players.fetch_sub(1, Ordering::Release);
    let Some(ticket) = state
        .settlement_queue
        .try_enqueue(&format!("session:{session_id}"))
    else {
        // Coalesced duplicate or queue full: this generic path has
        // no persisted intent to replay from, so clean up inline
        // rather than leaking the session. Production settlements
        // go through `spawn_playback_settlement`, whose intent
        // stays on disk in this situation.
        warn!(
            session_id,
            "settlement not enqueued (duplicate or queue full); \
             dropping generic settlement"
        );
        state.remove_active_session(session_id);
        return tokio::spawn(async {});
    };
    tokio::spawn(async move {
        let _ticket = ticket;
        let _guard = state.settlement_lock.lock().await;
        sync.await;
        state.remove_active_session(session_id);
    })
}

// ── Settlement intents: crash-safe replay without credentials ────────────────
//
// Local deviation. Before a settlement is enqueued, a minimal
// intent is persisted under the data dir (`state.working_dir`,
// which production passes as `platform::data_dir()`). The intent
// carries only what `sync_all` actually reads from
// `OwnedSyncEntry`/`PlaybackData` — identity and metadata fields —
// and *no* credential: no `api_key`, no headers, no stream/media
// URLs (which embed tokens), no play-session id. The one
// credential sync needs, the media-server token for series /
// backfill lookups, is re-resolved at replay time from the local
// selector's session store (the server must be a saved one, same
// user); Bangumi/Trakt credentials are read from config / token
// file at execution, as in the normal path.
//
// Shapes that cannot be re-resolved degrade honestly: a Plex
// settlement, or an Emby/Jellyfin server that was never saved in
// the local selector (userscript-only), or a saved entry whose
// user no longer matches, is skipped with a warning and its
// intent dropped on replay. The in-memory settlement still ran
// normally; only crash replay is unavailable for those shapes.
//
// Dedupe: enqueueing coalesces by intent id in the process-global
// queue, so drain-pump/startup replay cannot double-enqueue an
// intent this process is already settling, and the existing
// per-item `SyncGuard` throttle still applies within the process.
// Replay dedupe: every Trakt history item carries the intent's
// fixed `watched_at` (playback-end time), and Trakt dedupes
// history by item + watched_at, so a crash after Trakt accepted
// a history POST but before the intent removal landed replays
// into a server-side no-op instead of a duplicate play
// (Bangumi episode marks are set-state and idempotent).

/// Intent queue file under the data dir.
const SETTLEMENT_INTENTS_FILE: &str = "settlement_intents.json";
/// Local selector session store file (owned by `routes::local`;
/// read here only to re-resolve a saved server's token at replay).
const LOCAL_SESSION_FILE: &str = "local_browser_session.json";
/// Upper bound on persisted intents. Each intent is a few KB, so
/// whole-file rewrites stay small; beyond the cap the oldest
/// intent is dropped with a warning (its settlement is lost, but
/// unbounded growth on a permanently failing sync is worse).
const MAX_PERSISTED_INTENTS: usize = 256;

/// One persisted settlement: a whole batch from one playback
/// session, settled as a unit exactly like the in-memory path.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct SettlementIntent {
    /// Unique id; coalescing key in the settlement queue.
    id: String,
    /// Playback session to clean up after settlement, if any.
    session_id: Option<usize>,
    /// Unix seconds when the intent was enqueued.
    enqueued_at: u64,
    /// Bangumi/Trakt account identity fingerprint captured at
    /// enqueue (hash only, no secrets). Execution under a
    /// different account is skipped.
    account_fingerprint: String,
    /// Config-only part of the fingerprint (no Trakt token file).
    /// Lets execution distinguish "config account changed" (skip)
    /// from "only the Trakt token file changed" (refresh rotation
    /// or account switch — verified against the live account
    /// before any Trakt write). Empty in pre-v11 intents, which
    /// then require an exact full-fingerprint match.
    #[serde(default)]
    config_fingerprint: String,
    /// Per-platform fingerprints (v12) so the execution gate can
    /// drop one platform without losing the other. Empty in
    /// pre-v12 intents (combined/legacy gate applies then).
    #[serde(default)]
    bangumi_fingerprint: String,
    /// Trakt full fingerprint: config part + token-file hash.
    #[serde(default)]
    trakt_fingerprint: String,
    /// Trakt config-only part (username + client id).
    #[serde(default)]
    trakt_config_fingerprint: String,
    /// Fixed RFC-3339 playback-end timestamp stamped on every
    /// Trakt history item of this settlement, persisted so crash
    /// replay reuses it verbatim (Trakt dedupes item+watched_at).
    /// Empty in pre-v11 intents; derived from `enqueued_at`.
    #[serde(default)]
    watched_at: String,
    entries: Vec<SettlementIntentEntry>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct SettlementIntentEntry {
    stop_sec: i64,
    progress: f64,
    completed: bool,
    played_marked: bool,
    data: SettlementIntentData,
}

/// The `PlaybackData` subset `sync_all` reads, minus credentials.
/// Explicit fields (rather than a sanitized `PlaybackData` clone)
/// so a future credential-bearing field cannot leak into the
/// intent file by default.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct SettlementIntentData {
    /// `Server::as_str()` value ("emby" / "jellyfin" / "plex").
    server: String,
    scheme: String,
    /// Authority plus any path prefix, as in `PlaybackData`.
    netloc: String,
    user_id: String,
    item_id: String,
    media_source_id: String,
    rating_key: Option<String>,
    item_type: String,
    provider_ids: std::collections::BTreeMap<String, String>,
    series_id: String,
    series_name: String,
    original_title: String,
    item_name: String,
    season_number: Option<i64>,
    index: Option<i64>,
    premiere_date: Option<String>,
    genres: Vec<String>,
    media_title: String,
    total_sec: i64,
    completion_percent: f64,
}

impl SettlementIntentData {
    fn from_playback(data: &PlaybackData) -> Self {
        Self {
            server: data.server.as_str().to_owned(),
            scheme: data.scheme.clone(),
            netloc: data.netloc.clone(),
            user_id: data.user_id.clone(),
            item_id: data.item_id.clone(),
            media_source_id: data.media_source_id.clone(),
            rating_key: data.rating_key.clone(),
            item_type: data.item_type.clone(),
            provider_ids: data.provider_ids.clone(),
            series_id: data.series_id.clone(),
            series_name: data.series_name.clone(),
            original_title: data.original_title.clone(),
            item_name: data.item_name.clone(),
            season_number: data.season_number,
            index: data.index,
            premiere_date: data.premiere_date.clone(),
            genres: data.genres.clone(),
            media_title: data.media_title.clone(),
            total_sec: data.total_sec,
            completion_percent: data.completion_percent,
        }
    }

    /// Rebuild the `PlaybackData` sync reads, with the credential
    /// re-resolved at replay and the current device id. Every
    /// other field stays at its default; sync never reads them.
    fn into_playback(self, api_key: String, device_id: String) -> PlaybackData {
        PlaybackData {
            server: match self.server.as_str() {
                "jellyfin" => etlp_core::Server::Jellyfin,
                "plex" => etlp_core::Server::Plex,
                _ => etlp_core::Server::Emby,
            },
            scheme: self.scheme,
            netloc: self.netloc,
            api_key,
            device_id,
            user_id: self.user_id,
            item_id: self.item_id,
            media_source_id: self.media_source_id,
            rating_key: self.rating_key,
            media_title: self.media_title,
            total_sec: self.total_sec,
            completion_percent: self.completion_percent,
            item_type: self.item_type,
            provider_ids: self.provider_ids,
            series_id: self.series_id,
            series_name: self.series_name,
            original_title: self.original_title,
            item_name: self.item_name,
            season_number: self.season_number,
            premiere_date: self.premiere_date,
            genres: self.genres,
            index: self.index,
            ..PlaybackData::default()
        }
    }

    fn is_emby_like(&self) -> bool {
        self.server == "emby" || self.server == "jellyfin"
    }
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// RFC-3339 UTC timestamp for a Unix-seconds value (civil-from-days
/// algorithm; no chrono dependency for one formatter).
fn rfc3339_utc(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs = unix_secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

impl SettlementIntent {
    /// The fixed watched_at for this settlement, deriving it from
    /// `enqueued_at` for pre-v11 intents that lack the field.
    fn watched_at(&self) -> String {
        if self.watched_at.is_empty() {
            rfc3339_utc(self.enqueued_at)
        } else {
            self.watched_at.clone()
        }
    }
}

/// Identity fingerprint of the configured Bangumi/Trakt accounts.
///
/// Local deviation: captured when a settlement is enqueued and
/// re-checked against the execution snapshot, so a settlement
/// queued behind a long sync (or replayed after a crash) never
/// marks a different account than the one configured at player
/// exit. Only hashes are persisted. Both the configured username
/// *and* the credential hash are bound: a Bangumi token or Trakt
/// OAuth token swapped to another account reads as an account
/// change even when the configured username is untouched.
/// Regenerating a same-account Bangumi token between enqueue and
/// execution therefore skips the settlement rather than guessing;
/// Trakt refresh rotation is the one exception, verified against
/// the live account at execution (see [`settlement_gate`]).
#[cfg(test)]
fn account_fingerprint(state: &SharedState) -> String {
    let Ok(cfg) = state.config.read() else {
        return "unavailable".to_owned();
    };
    let config_fp = fingerprint_from_config(&cfg);
    drop(cfg);
    full_fingerprint(&config_fp, &trakt_token_hash(state))
}

/// Config-only fingerprint part (everything except the Trakt
/// token file, whose refresh rotation is expected churn).
fn bangumi_fingerprint_from_config(cfg: &etlp_config::Config) -> String {
    sha256_hex(&format!(
        "bangumi=user:{} token:{}",
        cfg.bangumi.username,
        if cfg.bangumi.access_token.is_empty() {
            "none".to_owned()
        } else {
            sha256_hex(&cfg.bangumi.access_token)
        }
    ))
}

fn trakt_config_fingerprint_from_config(cfg: &etlp_config::Config) -> String {
    sha256_hex(&format!(
        "trakt=user:{} client:{}",
        cfg.trakt.user_name,
        if cfg.trakt.client_id.is_empty() {
            "none".to_owned()
        } else {
            sha256_hex(&cfg.trakt.client_id)
        }
    ))
}

fn fingerprint_from_config(cfg: &etlp_config::Config) -> String {
    sha256_hex(&format!(
        "bangumi={}\ntrakt={}",
        bangumi_fingerprint_from_config(cfg),
        trakt_config_fingerprint_from_config(cfg)
    ))
}

/// Pre-v11 fingerprint formula (username *or* credential, never
/// both; no token-file binding). Only used to recognize intents
/// persisted by v10 and earlier: a legacy match accepts that
/// weaker one-time binding (both platforms still go through
/// live identity verification when a username is configured)
/// instead
/// of dropping every pending settlement on upgrade.
fn legacy_fingerprint_from_config(cfg: &etlp_config::Config) -> String {
    let bangumi = if !cfg.bangumi.username.is_empty() {
        format!("user:{}", cfg.bangumi.username)
    } else if !cfg.bangumi.access_token.is_empty() {
        format!("token:{}", sha256_hex(&cfg.bangumi.access_token))
    } else {
        "none".to_owned()
    };
    let trakt = if !cfg.trakt.user_name.is_empty() {
        format!("user:{}", cfg.trakt.user_name)
    } else if !cfg.trakt.client_id.is_empty() {
        format!("client:{}", sha256_hex(&cfg.trakt.client_id))
    } else {
        "none".to_owned()
    };
    sha256_hex(&format!("bangumi={bangumi}\ntrakt={trakt}"))
}

/// Hash of the Trakt refresh token in the token file (`"none"`
/// when absent/unparseable). The refresh token is the account
/// credential; hashing it binds the fingerprint to the actual
/// OAuth account without persisting the secret.
#[cfg(test)]
fn trakt_token_hash(state: &SharedState) -> String {
    trakt_token_hash_of(
        etlp_core::read_regular_file_to_string(
            &state.working_dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME),
        )
        .ok()
        .as_deref(),
    )
}

fn trakt_token_hash_of(file_content: Option<&str>) -> String {
    file_content
        .and_then(|text| {
            serde_json::from_str::<etlp_sync::TraktToken>(text).ok()
        })
        .map(etlp_sync::TraktToken::normalized)
        .filter(|tok| !tok.refresh_token.is_empty())
        .map(|tok| sha256_hex(&tok.refresh_token))
        .unwrap_or_else(|| "none".to_owned())
}

fn full_fingerprint(config_fp: &str, token_hash: &str) -> String {
    sha256_hex(&format!("config={config_fp}\ntrakt-token={token_hash}"))
}

/// Immutable settlement snapshot captured when execution starts:
/// config, the Bangumi read-cache handle paired with it, and the
/// Trakt token as of capture. `sync_trakt`/`sync_bangumi` read
/// only this snapshot, so switching accounts in Settings
/// mid-settlement (which does not take `settlement_lock`) cannot
/// redirect the second half of the batch to the new account.
struct SettlementSnapshot {
    cfg: etlp_config::Config,
    bgm_read_cache: etlp_sync::BgmReadCache,
    trakt_token: Option<etlp_sync::TraktToken>,
    trakt_token_file: Option<String>,
    config_fingerprint: String,
    bangumi_fingerprint: String,
    trakt_config_fingerprint: String,
    token_hash: String,
}

fn capture_settlement_snapshot(state: &SharedState) -> SettlementSnapshot {
    let (cfg, bgm_read_cache) = {
        let cfg_guard = state
            .config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Lock order: config -> bgm_read_cache, so credentials and
        // cache handle are observed as a matching pair.
        (cfg_guard.clone(), state.bgm_read_cache())
    };
    // Regular-file read: a FIFO token file snapshots as absent
    // instead of wedging settlement capture.
    let trakt_token_file = etlp_core::read_regular_file_to_string(
        &state.working_dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME),
    )
    .ok();
    let trakt_token = trakt_token_file.as_deref().and_then(|text| {
        serde_json::from_str::<etlp_sync::TraktToken>(text)
            .ok()
            .map(etlp_sync::TraktToken::normalized)
    });
    SettlementSnapshot {
        config_fingerprint: fingerprint_from_config(&cfg),
        bangumi_fingerprint: bangumi_fingerprint_from_config(&cfg),
        trakt_config_fingerprint: trakt_config_fingerprint_from_config(&cfg),
        token_hash: trakt_token_hash_of(trakt_token_file.as_deref()),
        cfg,
        bgm_read_cache,
        trakt_token,
        trakt_token_file,
    }
}

/// Per-platform execution gate verdict for one intent against
/// the snapshot (v12): one platform's account change no longer
/// drops the other's settlement.
#[derive(Debug, PartialEq, Eq)]
enum TraktGate {
    /// Trakt account unchanged; settle normally.
    Allow,
    /// Only the Trakt token file changed and a username is
    /// configured: settle, but `sync_trakt` must verify the live
    /// account username before writing (refresh rotation passes,
    /// an account switch is skipped there).
    VerifyIdentity,
    /// Trakt account changed (or token changed with no username
    /// to verify against — rotation and switch are then
    /// indistinguishable, so Trakt is dropped, Bangumi is not).
    Drop,
}

#[derive(Debug, PartialEq, Eq)]
struct SettlementGate {
    bangumi: bool,
    /// Legacy intents only (v13): the old fingerprint bound the
    /// configured Bangumi username but not the token, so
    /// `sync_bangumi` must check the `/me` username from its
    /// existing verify call against the configured name and skip
    /// Bangumi on mismatch/unknown shape (fail-closed, zero extra
    /// requests).
    bangumi_verify_identity: bool,
    trakt: TraktGate,
}

impl SettlementGate {
    fn all_dropped(&self) -> bool {
        !self.bangumi && self.trakt == TraktGate::Drop
    }
}

fn settlement_gate(
    intent: &SettlementIntent,
    snapshot: &SettlementSnapshot,
) -> SettlementGate {
    let trakt_full = full_fingerprint(
        &snapshot.trakt_config_fingerprint,
        &snapshot.token_hash,
    );
    // v12 intents carry per-platform fingerprints.
    if !intent.bangumi_fingerprint.is_empty()
        || !intent.trakt_fingerprint.is_empty()
    {
        let trakt = if intent.trakt_fingerprint == trakt_full {
            TraktGate::Allow
        } else if !intent.trakt_config_fingerprint.is_empty()
            && intent.trakt_config_fingerprint
                == snapshot.trakt_config_fingerprint
            && !snapshot.cfg.trakt.user_name.is_empty()
        {
            TraktGate::VerifyIdentity
        } else {
            TraktGate::Drop
        };
        return SettlementGate {
            bangumi: intent.bangumi_fingerprint == snapshot.bangumi_fingerprint,
            bangumi_verify_identity: false,
            trakt,
        };
    }
    // v11 intents: combined config fingerprint only. A config
    // match still separates token rotation; a config change
    // cannot be attributed to one platform, so both drop.
    if !intent.config_fingerprint.is_empty() {
        if intent.config_fingerprint != snapshot.config_fingerprint {
            return SettlementGate {
                bangumi: false,
                bangumi_verify_identity: false,
                trakt: TraktGate::Drop,
            };
        }
        let trakt = if full_fingerprint(
            &snapshot.config_fingerprint,
            &snapshot.token_hash,
        ) == intent.account_fingerprint
        {
            TraktGate::Allow
        } else if !snapshot.cfg.trakt.user_name.is_empty() {
            TraktGate::VerifyIdentity
        } else {
            TraktGate::Drop
        };
        return SettlementGate {
            bangumi: true,
            bangumi_verify_identity: false,
            trakt,
        };
    }
    // Pre-v11 (legacy) intents: old-formula fingerprint. A match
    // accepts the weaker one-time binding; both platforms
    // additionally verify live identity when a username is
    // configured, since the old formula bound username *or*
    // credential, never both (Bangumi via the `/me` username in
    // the existing verify response, Trakt via users/settings).
    //
    // Accepted residual (v12 review P2-2, decision recorded v13):
    // with no Trakt username configured the legacy formula binds
    // only the client_id, so an account switch between enqueue
    // and execution is invisible and the gate Allows. There is
    // no zero-cost fix — dropping Trakt for legacy +
    // empty-username would lose every such pending settlement
    // even when the account never changed, a certain loss larger
    // than the probabilistic one. One-time cohort only: v12+
    // intents bind the refresh-token hash.
    if legacy_fingerprint_from_config(&snapshot.cfg)
        == intent.account_fingerprint
    {
        let trakt = if snapshot.cfg.trakt.user_name.is_empty() {
            TraktGate::Allow
        } else {
            TraktGate::VerifyIdentity
        };
        return SettlementGate {
            bangumi: true,
            bangumi_verify_identity: !snapshot
                .cfg
                .bangumi
                .username
                .trim()
                .is_empty(),
            trakt,
        };
    }
    SettlementGate {
        bangumi: false,
        bangumi_verify_identity: false,
        trakt: TraktGate::Drop,
    }
}

/// Whether the currently configured accounts still match the
/// fingerprint captured at enqueue (exact, no rotation allowance).
#[cfg(test)]
fn settlement_account_matches(state: &SharedState, fingerprint: &str) -> bool {
    account_fingerprint(state) == fingerprint
}

/// Serializes intent-file read/modify/write across `AppState`
/// instances in this process (restart rebuilds share the file).
fn intent_file_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> =
        std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

fn settlement_intents_path(state: &SharedState) -> std::path::PathBuf {
    state.working_dir.join(SETTLEMENT_INTENTS_FILE)
}

/// Load persisted intents. A corrupt file is quarantined aside
/// (not silently overwritten) and treated as empty.
fn load_settlement_intents(state: &SharedState) -> Vec<SettlementIntent> {
    let path = settlement_intents_path(state);
    // Regular-file read (intent-file lock held by callers): a
    // FIFO intent file loads as empty instead of wedging every
    // persist/remove behind the lock. It is not quarantined —
    // only a regular file's corrupt content earns that.
    let Ok(text) = etlp_core::read_regular_file_to_string(&path) else {
        return Vec::new();
    };
    match serde_json::from_str(&text) {
        Ok(intents) => intents,
        Err(e) => {
            let quarantine = path.with_extension(format!(
                "json.corrupt-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0)
            ));
            warn!(
                path = %path.display(),
                quarantine = %quarantine.display(),
                "settlement intent file corrupt ({e}); quarantining, \
                 pending settlements in it are lost"
            );
            let _ = std::fs::rename(&path, &quarantine);
            Vec::new()
        }
    }
}

// Test seam (v13): force the next intent-file save on this
// thread to fail, so the suppression test exercises the real
// remove-failure path instead of inserting into the set by hand
// (which stayed green even with the insertion deleted).
#[cfg(test)]
thread_local! {
    static FAIL_NEXT_INTENT_SAVE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Atomically replace the intent file (tmp + rename), or remove
/// it when empty. Bounded by [`MAX_PERSISTED_INTENTS`].
fn save_settlement_intents(
    state: &SharedState,
    intents: &[SettlementIntent],
) -> bool {
    #[cfg(test)]
    if FAIL_NEXT_INTENT_SAVE.with(|f| f.replace(false)) {
        warn!("settlement intent save forced to fail (test seam)");
        return false;
    }
    let path = settlement_intents_path(state);
    if intents.is_empty() {
        // A failed delete leaves settled intents on disk to replay
        // (watched_at dedupe makes that a no-op for Trakt, but it
        // must not fail silently).
        if let Err(e) = std::fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            warn!(
                path = %path.display(),
                "failed to remove empty settlement intent file: {e}; \
                 settled intents may replay"
            );
            return false;
        }
        return true;
    }
    let Ok(text) = serde_json::to_string(intents) else {
        warn!("failed to serialize settlement intents");
        return false;
    };
    let tmp = path
        .with_extension(format!("json.tmp-{}", uuid::Uuid::new_v4().simple()));
    if let Err(e) = etlp_core::write_regular_file(&tmp, text.as_bytes()) {
        warn!(
            path = %tmp.display(),
            "failed to write settlement intent file: {e}"
        );
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    if let Err(e) = std::fs::rename(&tmp, &path) {
        warn!(
            path = %path.display(),
            "failed to install settlement intent file: {e}; \
             intents on disk may be stale"
        );
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

/// Persist one intent before enqueueing. Returns false when the
/// write failed; the in-memory settlement still runs, only crash
/// replay is unavailable for it.
fn persist_settlement_intent(
    state: &SharedState,
    intent: &SettlementIntent,
) -> bool {
    let _guard = intent_file_lock()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut intents = load_settlement_intents(state);
    intents.retain(|i| i.id != intent.id);
    intents.push(intent.clone());
    while intents.len() > MAX_PERSISTED_INTENTS {
        let dropped = intents.remove(0);
        warn!(
            intent_id = %dropped.id,
            cap = MAX_PERSISTED_INTENTS,
            "persisted settlement intents over cap; dropping oldest"
        );
        if let Some(session_id) = dropped.session_id {
            state.remove_active_session(session_id);
        }
    }
    let ok = save_settlement_intents(state, &intents);
    if !ok {
        warn!(
            intent_id = %intent.id,
            "failed to persist settlement intent; crash replay \
             unavailable for this settlement"
        );
    }
    ok
}

/// Remove a settled/dropped intent from disk. Called only after
/// the sync completes (or the intent is deliberately dropped), so
/// a crash before this point replays it.
/// Intent ids whose on-disk removal failed in this process.
/// Replay skips them until restart: without this, the drain
/// replay after every settlement would immediately re-enqueue
/// an intent that cannot be deleted, looping (Mismatch path:
/// busy loop holding settlement_lock; normal path: repeated
/// verify/scrobble) instead of replaying once on next start.
fn suppressed_intent_ids()
-> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static IDS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashSet<String>>,
    > = std::sync::OnceLock::new();
    IDS.get_or_init(|| std::sync::Mutex::new(Default::default()))
}

fn intent_replay_suppressed(intent_id: &str) -> bool {
    suppressed_intent_ids()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(intent_id)
}

fn remove_settlement_intent(state: &SharedState, intent_id: &str) -> bool {
    let _guard = intent_file_lock()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut intents = load_settlement_intents(state);
    let before = intents.len();
    intents.retain(|i| i.id != intent_id);
    if intents.len() != before && !save_settlement_intents(state, &intents) {
        suppressed_intent_ids()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(intent_id.to_owned());
        warn!(
            intent_id,
            "failed to persist settlement intent removal; suppressed \
             in this process, may replay on next start (Trakt \
             dedupes history by watched_at)"
        );
        return false;
    }
    true
}

/// Normalize a server address for saved-server matching: scheme
/// and authority are case-insensitive, the path prefix is not;
/// a default port spelled out matches the saved spelling without
/// it (mirrors `routes::local` playback-server resolution).
fn normalize_server_addr(addr: &str) -> String {
    let addr = addr.trim().trim_end_matches('/');
    let Some((scheme, rest)) = addr.split_once("://") else {
        return addr.to_owned();
    };
    let scheme = scheme.to_lowercase();
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let mut authority = authority.to_lowercase();
    let default_suffix = match scheme.as_str() {
        "https" => Some(":443"),
        "http" => Some(":80"),
        _ => None,
    };
    if let Some(suffix) = default_suffix
        && let Some(host) = authority.strip_suffix(suffix)
        && !host.is_empty()
    {
        authority = host.to_owned();
    }
    format!("{scheme}://{authority}{path}")
}

/// User-id comparison key, mirroring `routes::local::id_key`.
fn user_id_key(id: &str) -> String {
    let t = id.trim().to_lowercase().replace('-', "");
    if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) {
        let stripped = t.trim_start_matches('0');
        if stripped.is_empty() {
            "0".to_owned()
        } else {
            stripped.to_owned()
        }
    } else {
        t
    }
}

/// Re-resolve the media-server token for one intent entry from
/// the local selector's saved servers. `None` when the server is
/// not saved, the saved user differs, or the shape is not
/// Emby/Jellyfin (Plex tokens are never in the session store).
fn resolve_intent_credential(
    state: &SharedState,
    data: &SettlementIntentData,
) -> Option<String> {
    if !data.is_emby_like() || data.user_id.is_empty() || data.netloc.is_empty()
    {
        return None;
    }
    // Regular-file read: a FIFO session store resolves as
    // unsaved instead of wedging the settlement task.
    let text = etlp_core::read_regular_file_to_string(
        &state.working_dir.join(LOCAL_SESSION_FILE),
    )
    .ok()?;
    let store: Value = serde_json::from_str(&text).ok()?;
    let servers = store.get("servers")?.as_object()?;
    let candidate =
        normalize_server_addr(&format!("{}://{}", data.scheme, data.netloc));
    let uid = user_id_key(&data.user_id);
    for (saved, entry) in servers {
        if normalize_server_addr(saved) != candidate {
            continue;
        }
        let entry_uid =
            entry.get("user_id").and_then(Value::as_str).unwrap_or("");
        if user_id_key(entry_uid) != uid {
            continue;
        }
        let token = entry.get("token").and_then(Value::as_str).unwrap_or("");
        if !token.is_empty() {
            return Some(token.to_owned());
        }
    }
    None
}

/// Enqueue one settlement task for `intent`. Returns false when
/// coalesced with an already-pending task or the queue is full;
/// the persisted intent then remains for drain/startup replay.
fn enqueue_settlement_task(
    state: SharedState,
    intent: SettlementIntent,
    owned: Vec<OwnedSyncEntry>,
) -> bool {
    let Some(ticket) = state
        .settlement_queue
        .try_enqueue(&format!("intent:{}", intent.id))
    else {
        return false;
    };
    tokio::spawn(async move {
        let guard = state.settlement_lock.lock().await;
        // Capture the immutable snapshot first and gate against
        // it: config/token switches after this point cannot
        // redirect any part of the batch (Settings does not take
        // settlement_lock), and the gate cannot pass against one
        // account while the sync reads another.
        let snapshot = capture_settlement_snapshot(&state);
        let gate = settlement_gate(&intent, &snapshot);
        if gate.all_dropped() {
            warn!(
                intent_id = %intent.id,
                "settlement accounts changed since enqueue; skipping \
                 sync, local playback record still emitted"
            );
        } else {
            if !gate.bangumi {
                warn!(
                    intent_id = %intent.id,
                    "bangumi account changed since enqueue; skipping \
                     bangumi sync for this settlement"
                );
            }
            if gate.trakt == TraktGate::Drop {
                warn!(
                    intent_id = %intent.id,
                    "trakt account changed since enqueue; skipping \
                     trakt sync for this settlement"
                );
            }
        }
        // Always run `sync_all`, even when both platforms are
        // dropped: its per-platform gates skip every sync request,
        // but the local timeline record for a completed playback
        // is generated there and is unrelated to either sync
        // account. Skipping it lost that record whenever both
        // accounts changed after enqueue (or before crash
        // replay). The `local_playback_history` opt-out still
        // suppresses the local-only record inside `sync_all`.
        let entries: Vec<SyncEntry<'_>> = owned
            .iter()
            .map(|e| SyncEntry {
                stop_sec: e.stop_sec,
                progress: e.progress,
                completed: e.completed,
                played_marked: e.played_marked,
                data: &e.data,
            })
            .collect();
        sync_all(&state, &entries, &snapshot, &intent.watched_at(), &gate)
            .await;
        // Done (or deliberately dropped): the intent leaves disk
        // only now, so any earlier crash replays it.
        remove_settlement_intent(&state, &intent.id);
        if let Some(session_id) = intent.session_id {
            state.remove_active_session(session_id);
        }
        drop(guard);
        drop(ticket);
        // Queue drained by one: pick up intents that were refused
        // at capacity (coalescing makes this a no-op otherwise).
        replay_pending_settlements(state);
    });
    true
}

/// Replay persisted settlement intents through the same
/// serialized settlement path. Called on startup (from
/// [`recover_active_sessions`]) and whenever a settlement
/// dequeues. Entries whose server credential cannot be
/// re-resolved are skipped with a warning and dropped; intents
/// already pending coalesce, and overflow stays on disk.
pub fn replay_pending_settlements(state: SharedState) {
    let intents = {
        let _guard = intent_file_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        load_settlement_intents(&state)
    };
    for intent in intents {
        // Already settling in this process: the pending task owns
        // the intent. Skipping here (instead of relying on enqueue
        // coalescing alone) matters because the drop paths below
        // would otherwise race it — e.g. a userscript-only server
        // is unresolvable for replay yet its in-memory settlement
        // is legitimately still queued.
        if state
            .settlement_queue
            .contains(&format!("intent:{}", intent.id))
            || intent_replay_suppressed(&intent.id)
        {
            continue;
        }
        let mut owned: Vec<OwnedSyncEntry> = Vec::new();
        for entry in &intent.entries {
            match resolve_intent_credential(&state, &entry.data) {
                Some(api_key) => owned.push(OwnedSyncEntry {
                    stop_sec: entry.stop_sec,
                    progress: entry.progress,
                    completed: entry.completed,
                    played_marked: entry.played_marked,
                    data: entry
                        .data
                        .clone()
                        .into_playback(api_key, state.device_id.clone()),
                }),
                None => warn!(
                    intent_id = %intent.id,
                    server = %entry.data.server,
                    netloc = %entry.data.netloc,
                    item_id = %entry.data.item_id,
                    "settlement replay: server not resolvable from \
                     saved local sessions; dropping entry"
                ),
            }
        }
        if owned.is_empty() {
            warn!(
                intent_id = %intent.id,
                "settlement replay: no resolvable entries; dropping intent"
            );
            remove_settlement_intent(&state, &intent.id);
            if let Some(session_id) = intent.session_id {
                state.remove_active_session(session_id);
            }
            continue;
        }
        if enqueue_settlement_task(state.clone(), intent.clone(), owned) {
            info!(
                intent_id = %intent.id,
                "settlement replay enqueued"
            );
        }
    }
}

/// Production settlement: persist an intent, then sync owned
/// entries in the background; clean up inline when nothing
/// completed (no queueing behind an earlier sync).
fn spawn_playback_settlement(
    state: SharedState,
    owned: Vec<OwnedSyncEntry>,
    session_id: usize,
) {
    if owned.is_empty() {
        state.active_players.fetch_sub(1, Ordering::Release);
        state.remove_active_session(session_id);
        return;
    }
    // Capture account identity and persist the intent *before*
    // releasing the play gate, so a crash from here on replays.
    let enqueued_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // One snapshot derives every fingerprint, so an account
    // switch cannot splice config from one account with the
    // token hash of another (v12).
    let snapshot = capture_settlement_snapshot(&state);
    let intent = SettlementIntent {
        id: uuid::Uuid::new_v4().to_string(),
        session_id: Some(session_id),
        enqueued_at,
        account_fingerprint: full_fingerprint(
            &snapshot.config_fingerprint,
            &snapshot.token_hash,
        ),
        config_fingerprint: snapshot.config_fingerprint.clone(),
        bangumi_fingerprint: snapshot.bangumi_fingerprint.clone(),
        trakt_fingerprint: full_fingerprint(
            &snapshot.trakt_config_fingerprint,
            &snapshot.token_hash,
        ),
        trakt_config_fingerprint: snapshot.trakt_config_fingerprint.clone(),
        watched_at: rfc3339_utc(enqueued_at),
        entries: owned
            .iter()
            .map(|e| SettlementIntentEntry {
                stop_sec: e.stop_sec,
                progress: e.progress,
                completed: e.completed,
                played_marked: e.played_marked,
                data: SettlementIntentData::from_playback(&e.data),
            })
            .collect(),
    };
    let persisted = persist_settlement_intent(&state, &intent);
    let enqueued = enqueue_settlement_task(state.clone(), intent, owned);
    state.active_players.fetch_sub(1, Ordering::Release);
    if !enqueued && !persisted {
        // Neither queued nor replayable: do not leak the session.
        warn!(
            session_id,
            "settlement neither enqueued nor persisted; dropping"
        );
        state.remove_active_session(session_id);
    }
    // When enqueued, the task removes the session after sync.
    // When refused at capacity but persisted, the session stays
    // until drain/startup replay settles and removes it.
}

/// Run Trakt and Bangumi sync for one settlement batch and emit a single
/// aggregated [`crate::sync_notify::SyncBatchSummary`] to the host if present.
async fn sync_all(
    state: &SharedState,
    entries: &[SyncEntry<'_>],
    snapshot: &SettlementSnapshot,
    watched_at: &str,
    gate: &SettlementGate,
) {
    if entries.is_empty() {
        return;
    }
    // Snapshot config, like the sync reads below: toggling the
    // local-playback-history opt-out mid-settlement must not splice
    // two preferences into one batch.
    let mut report = SyncBatchReport {
        local_playback_history: snapshot.cfg.gui.local_playback_history,
        ..SyncBatchReport::default()
    };
    for entry in entries {
        if entry.completed {
            report.record_local_playback(entry.data);
        }
    }
    if gate.trakt != TraktGate::Drop {
        sync_trakt(
            state,
            entries,
            &mut report,
            snapshot,
            watched_at,
            gate.trakt == TraktGate::VerifyIdentity,
        )
        .await;
    }
    if gate.bangumi {
        sync_bangumi(
            state,
            entries,
            &mut report,
            snapshot,
            gate.bangumi_verify_identity,
        )
        .await;
    }
    state.emit_sync_batch(report.into_summary());
}

/// Sync all completed entries to Trakt.tv when configured.
///
/// Reads `trakt.enabled`, `trakt.enable_host` and the effective Client ID
/// (`[trakt].client_id`, falling back to the built-in public ID) from the
/// config; silently skips when disabled, no Client ID is available, or no entry
/// matches `enable_host`. A configured `[trakt].user_name` is optional — watch
/// history is read from the authenticated account (`users/me/...`).
async fn sync_trakt(
    state: &SharedState,
    entries: &[SyncEntry<'_>],
    report: &mut SyncBatchReport,
    snapshot: &SettlementSnapshot,
    watched_at: &str,
    verify_trakt_identity: bool,
) {
    use etlp_sync::{TraktApi, TraktHistoryItem, TraktItemKind};

    if entries.is_empty() {
        debug!("trakt: no watched entries to sync, skip");
        return;
    }

    let (
        client_id,
        client_id_is_custom,
        client_secret,
        user_name,
        enable_host,
        allow_duplicate,
        trakt_throttle,
        trakt_proxy,
        trakt_redirect_uri,
    ) = {
        // Snapshot config only: a mid-settlement account switch in
        // Settings must not redirect this batch.
        let cfg = &snapshot.cfg;
        if !cfg.trakt.enabled {
            debug!("trakt: disabled by master switch, skip");
            return;
        }
        // Prefer the user's own Client ID and fall back to the built-in public
        // one. A legacy `user_name` is no longer required: history lookups use
        // the authenticated account via `users/me/...`.
        let Some(client_id) = cfg.trakt.effective_client_id() else {
            debug!("trakt: no effective client_id (configured or built-in)");
            return;
        };
        (
            client_id.to_owned(),
            // Provenance decides legacy-token usability: an
            // unbound pre-binding token works only under the
            // user's custom app, never the built-in ID.
            cfg.trakt.using_custom_client_id(),
            cfg.trakt.effective_client_secret().to_owned(),
            cfg.trakt.user_name.clone(),
            cfg.trakt.enable_host.clone(),
            cfg.trakt.allow_duplicate,
            cfg.trakt.duplicate_throttle(),
            etlp_sync::SyncProxy::new(
                cfg.dev.proxy_http.clone(),
                cfg.dev.proxy_https.clone(),
                cfg.dev.proxy_enabled,
            ),
            cfg.trakt.redirect_uri.clone(),
        )
    };

    // Only report *whether* every host is enabled: the raw keyword list names
    // the user's private media-server hosts and must never reach the log.
    debug!(
        entries = entries.len(),
        enable_host_all = enable_host.trim() == ".",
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
    let Ok(api) = TraktApi::new(
        &client_id,
        &client_secret,
        &user_name,
        &token_path,
        TraktApi::DEFAULT_BASE_URL,
        trakt_proxy,
    ) else {
        return;
    };
    let mut api = api
        .with_custom_client_id(client_id_is_custom)
        .with_redirect_uri(trakt_redirect_uri);
    api.set_snapshot_token(
        snapshot.trakt_token.clone(),
        snapshot.trakt_token_file.clone(),
    );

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
            // An auth-endpoint 404 is not an unmatched item.
            let reason = crate::sync_notify::reason_without_unmatched(
                crate::sync_notify::classify_sync_error(&e),
            );
            if let Some(first) = entries
                .iter()
                .find(|e| host_enabled(&e.data.netloc, &enable_host))
            {
                report.group_mut(first.data).trakt_mut().push_error(reason);
            }
            return;
        }
    }

    // Token file changed between enqueue and execution: only a
    // refresh rotation may proceed. Verify the live account is
    // the configured username before any Trakt write; a switch
    // (or an unverifiable identity) skips Trakt for this batch.
    if verify_trakt_identity {
        match api.fetch_username().await {
            Ok(name) if name.eq_ignore_ascii_case(&user_name) => {
                debug!("trakt: token rotation verified for configured user");
            }
            Ok(_name) => {
                warn!(
                    "trakt: token belongs to a different account than \
                     configured; skipping Trakt sync for this settlement"
                );
                if let Some(first) = entries
                    .iter()
                    .find(|e| host_enabled(&e.data.netloc, &enable_host))
                {
                    report
                        .group_mut(first.data)
                        .trakt_mut()
                        .push_error("账号已变更，已跳过同步");
                }
                return;
            }
            Err(e) => {
                warn!(
                    "trakt: could not verify account after token \
                     change ({e}); skipping Trakt sync for this settlement"
                );
                if let Some(first) = entries
                    .iter()
                    .find(|e| host_enabled(&e.data.netloc, &enable_host))
                {
                    report.group_mut(first.data).trakt_mut().push_error(
                        crate::sync_notify::reason_without_unmatched(
                            crate::sync_notify::classify_sync_error(&e),
                        ),
                    );
                }
                return;
            }
        }
    }

    let mut current_items: Vec<(&PlaybackData, TraktHistoryItem)> = Vec::new();
    let mut current_guards: Vec<crate::state::SyncGuard> = Vec::new();
    let mut backfill_items: Vec<BackfillEntry> = Vec::new();
    let mut backfill_meta: Vec<(&PlaybackData, i64, Option<String>)> =
        Vec::new();
    let mut show_ids_cache: ShowIdsCache = ShowIdsCache::new();
    let mut backfill_seasons: TraktBackfillSeasons =
        std::collections::HashMap::new();
    // Local deviation (P1-5): one show-history fetch per show per
    // settlement pass, shared by every entry's backfill.
    let mut show_history_memo: TraktShowHistoryMemo =
        std::collections::HashMap::new();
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
        let is_movie = kind == TraktItemKind::Movie;

        let key = sync_guard_key("trakt", data);
        let window = if allow_duplicate {
            trakt_throttle
        } else {
            std::time::Duration::MAX
        };

        if entry.completed {
            if let Some(guard) = state.try_begin_sync(&key, window) {
                match build_trakt_item(state, kind, data, &mut show_ids_cache)
                    .await
                {
                    Ok(Some(mut item)) => {
                        // Fixed playback-end timestamp: crash replay
                        // reuses it and Trakt dedupes item+watched_at.
                        item.watched_at = Some(watched_at.to_owned());
                        info!(
                            item = %data.media_title,
                            "trakt: queued watched item for history"
                        );
                        current_items.push((data, item));
                        current_guards.push(guard);
                    }
                    Ok(None) => {
                        if is_s0_or_e0_episode(kind, data) {
                            debug!(
                                item = %data.media_title,
                                "trakt: S0/E0 special has no usable ids, skip"
                            );
                        } else {
                            report.group_mut(data).trakt_mut().push_error(
                                crate::sync_notify::REASON_TRAKT_UNMATCHED,
                            );
                        }
                    }
                    Err(reason) => {
                        report.group_mut(data).trakt_mut().push_error(reason);
                    }
                }
            } else {
                debug!(item = %data.media_title, "trakt: throttled, current skip");
            }
        } else {
            match build_trakt_item(state, kind, data, &mut show_ids_cache).await
            {
                Ok(Some(mut item)) => {
                    if item.episode.is_none() && item.ids.trakt.is_none() {
                        // Best-effort id enrichment for the scrobble: a
                        // not-found or transient resolve leaves the external
                        // ids in place and the scrobble itself reports any
                        // failure, so both kinds degrade to `None` here.
                        item.ids.trakt = api
                            .resolve_trakt_id(kind, &item.ids)
                            .await
                            .ok()
                            .flatten();
                    }
                    let progress = entry.progress.max(1.0);
                    if let Some(reason) = scrobble_stop_with_fallback(
                        state,
                        &api,
                        data,
                        &item,
                        progress,
                        &mut show_ids_cache,
                    )
                    .await
                    {
                        let url = cached_trakt_direct_url(
                            state,
                            data,
                            &item,
                            &show_ids_cache,
                            is_movie,
                        );
                        let tg = report.group_mut(data).trakt_mut();
                        tg.push_error(reason);
                        if tg.url.is_none() {
                            tg.url = url;
                        }
                    }
                }
                Ok(None) => {
                    // Below the completion threshold, an item lacking usable
                    // provider IDs is an intentional no-op, not a sync failure.
                    debug!(
                        item = %data.media_title,
                        "trakt: no usable ids, skip below completion threshold"
                    );
                }
                Err(reason) => {
                    report.group_mut(data).trakt_mut().push_error(reason);
                }
            }
        }

        if kind == TraktItemKind::Episode {
            backfill_trakt_episodes(
                state,
                &api,
                data,
                &mut backfill_seasons,
                &mut show_ids_cache,
                &mut show_history_memo,
                &mut backfill_items,
                &mut backfill_meta,
                report,
            )
            .await;
        }
    }

    retain_backfill_not_in_current(
        &mut backfill_items,
        &mut backfill_meta,
        &current_items,
    );
    for entry in &mut backfill_items {
        entry.primary.watched_at = Some(watched_at.to_owned());
        if let Some(fallback) = &mut entry.fallback {
            fallback.watched_at = Some(watched_at.to_owned());
        }
    }

    debug!(
        current = current_items.len(),
        backfill = backfill_items.len(),
        "trakt: built history items"
    );

    let cur_outcome = add_history_with_fallback_tracked(
        state,
        &api,
        &current_items,
        &mut show_ids_cache,
    )
    .await;
    for (idx, ((data, item), guard)) in
        current_items.iter().zip(current_guards).enumerate()
    {
        let is_movie = data.item_type.eq_ignore_ascii_case("movie");
        let need_url = report.group_mut(data).trakt_mut().url.is_none();
        let resolved_url = if need_url {
            if cur_outcome.primary_err.is_none()
                && cur_outcome.succeeded_indices.contains(&idx)
            {
                trakt_item_url(
                    state,
                    &api,
                    data,
                    item,
                    &mut show_ids_cache,
                    is_movie,
                )
                .await
            } else {
                // Upstream request failed, timed out on retry, or item was
                // unmatched; avoid issuing extra lookups and reuse cache only.
                cached_trakt_direct_url(
                    state,
                    data,
                    item,
                    &show_ids_cache,
                    is_movie,
                )
            }
        } else {
            None
        };
        let tg = report.group_mut(data).trakt_mut();
        if tg.url.is_none() {
            tg.url = resolved_url;
        }
        if let Some(reason) = cur_outcome.primary_err {
            tg.push_error(reason);
            continue;
        }
        if cur_outcome.succeeded_indices.contains(&idx) {
            guard.commit();
            if is_movie {
                tg.movie_ok = true;
            } else if let Some(ep_idx) = data.index {
                tg.current_eps.push(ep_idx);
            }
        }
        if let Some(&reason) = cur_outcome.retry_errors.get(&idx) {
            tg.push_error(reason);
        } else if outcome_marks_unmatched(&cur_outcome, idx) {
            tg.unmatched = true;
        }
    }

    let bf_outcome = if let Some(reason) = cur_outcome.primary_err {
        HistoryBatchOutcome {
            primary_err: Some(reason),
            ..HistoryBatchOutcome::default()
        }
    } else {
        add_backfill_history_with_fallback_tracked(&api, &backfill_items).await
    };
    for (idx, (data, ep_idx, url)) in backfill_meta.into_iter().enumerate() {
        let tg = report.group_mut(data).trakt_mut();
        if tg.url.is_none() {
            tg.url = url;
        }
        if let Some(reason) = bf_outcome.primary_err {
            tg.push_error(reason);
            continue;
        }
        if bf_outcome.succeeded_indices.contains(&idx) {
            tg.backfill_eps.push(ep_idx);
        }
        if let Some(&reason) = bf_outcome.retry_errors.get(&idx) {
            tg.push_error(reason);
        } else if outcome_marks_unmatched(&bf_outcome, idx) {
            tg.unmatched = true;
        }
    }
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
async fn sync_bangumi(
    state: &SharedState,
    entries: &[SyncEntry<'_>],
    report: &mut SyncBatchReport,
    snapshot: &SettlementSnapshot,
    verify_bangumi_identity: bool,
) {
    sync_bangumi_with_base_urls(
        state,
        entries,
        report,
        snapshot,
        etlp_sync::BangumiApi::DEFAULT_BASE_URL,
        etlp_sync::TmdbClient::DEFAULT_BASE_URL,
        verify_bangumi_identity,
    )
    .await;
}

async fn sync_bangumi_with_base_urls(
    state: &SharedState,
    entries: &[SyncEntry<'_>],
    report: &mut SyncBatchReport,
    snapshot: &SettlementSnapshot,
    bgm_base_url: &str,
    tmdb_base_url: &str,
    verify_bangumi_identity: bool,
) {
    use etlp_sync::{
        BangumiApi, MovieSyncOutcome, SubjectCache, SyncError,
        sync_movie_subject_outcome_with_wake_up,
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
        bgm_read_cache,
    ) = {
        // Snapshot config only (see sync_trakt).
        let cfg = &snapshot.cfg;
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
            // Cache handle captured paired with the snapshot config.
            snapshot.bgm_read_cache.clone(),
        )
    };
    // User-pinned subject mappings take priority over auto-resolution.
    let mappings = etlp_sync::parse_mappings(&subject_map);

    // `[bangumi]` keys reported inside failure diagnostics.
    let diag_cfg = BangumiDiagConfig {
        date_preference: date_preference.as_str(),
        genres: genres.clone(),
        title_search_fallback: title_fallback,
        history_follow_media_server: history_follow,
    };

    // Only report *whether* every host is enabled: the raw keyword list names
    // the user's private media-server hosts and must never reach the log.
    debug!(
        entries = entries.len(),
        enable_host_all = enable_host.trim() == ".",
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
        bgm_base_url,
        bgm_read_cache,
        sync_proxy.clone(),
    ) else {
        return;
    };

    // Validate the token once. On rejection, open the regeneration page so the
    // user can mint a fresh token instead of the sync silently failing.
    match api.verify_token().await {
        Ok(actual_username) => {
            // Local deviation (v13): legacy intents bound the
            // configured username but not the token, so a token
            // swapped to another account between enqueue and
            // execution is only visible here. Compare against the
            // `/me` username from this same response (zero extra
            // requests); mismatch or unknown shape fails closed
            // for that one-time cohort. Non-legacy settlements
            // bind the token hash in the fingerprint and skip
            // this check entirely. Trim the configured name
            // (v14): stray whitespace in config must not fail
            // closed as a phantom account switch.
            if verify_bangumi_identity
                && actual_username.as_deref().map(str::trim)
                    != Some(username.trim())
            {
                warn!(
                    "bangumi: /me username does not match the \
                     configured username for a legacy settlement; \
                     skipping Bangumi sync (account switch?)"
                );
                if let Some(first) = entries
                    .iter()
                    .find(|e| host_enabled(&e.data.netloc, &enable_host))
                {
                    let group = report.group_mut(first.data);
                    let diag = build_bangumi_diagnostic(first.data, &diag_cfg);
                    group.seed_bangumi_diagnostic(&diag);
                    group.push_bangumi_error("账号已变更，已跳过同步");
                }
                return;
            }
        }
        Err(e) => {
            if matches!(e, SyncError::Unauthorized) {
                warn!("bangumi: access token rejected; opening token page");
                let _ = crate::platform::open_url(BangumiApi::TOKEN_PAGE_URL);
            } else {
                warn!("bangumi: token verification failed: {e}");
            }
            // A verify (`/me`) 404 is not an unmatched subject: it
            // must not promise an ID Mapping entry this group-level
            // failure does not carry.
            let reason = crate::sync_notify::reason_without_unmatched(
                crate::sync_notify::classify_sync_error(&e),
            );
            if let Some(first) = entries
                .iter()
                .find(|e| host_enabled(&e.data.netloc, &enable_host))
            {
                let group = report.group_mut(first.data);
                let diag = build_bangumi_diagnostic(first.data, &diag_cfg);
                group.seed_bangumi_diagnostic(&diag);
                group.push_bangumi_error(reason);
            }
            return;
        }
    }

    let bangumi_cache_dir =
        crate::platform::cache_subdir_in(&state.working_dir, "bangumi");
    let _ = std::fs::create_dir_all(&bangumi_cache_dir);
    let cache_path = bangumi_cache_dir.join(BangumiApi::SUBJECT_CACHE_FILE);
    let mut cache = SubjectCache::load(&cache_path);

    // TMDB client used to look up episode air dates when Emby does not supply
    // PremiereDate. Constructed once and shared across all entries in this pass.
    let Ok(tmdb) =
        etlp_sync::TmdbClient::new(&tmdb_api_key, tmdb_base_url, sync_proxy)
    else {
        warn!("bangumi: failed to build TMDB client, air-date lookup disabled");
        return;
    };

    // Cache for series-level provider IDs fetched from Emby (keyed by
    // `show_ids_cache_key`, i.e. server/scheme/netloc/user/series — upstream
    // keys by series_id only, so two servers/accounts sharing a small
    // integer series_id in one batch would reuse each other's ids). Emby
    // stores the TMDB *series* id on the series item, not on
    // individual episode items, so a direct lookup of the episode's
    // ProviderIds["Tmdb"] returns an episode-specific id that never matches a
    // user mapping written with the series TMDB id. Fetching the series item
    // once — the same approach Trakt uses — gives us the correct series ids.
    let mut series_provider_cache: std::collections::HashMap<
        ShowIdsKey,
        std::collections::BTreeMap<String, String>,
    > = std::collections::HashMap::new();

    // Cache for the series-level `PremiereDate` read from the Emby/Jellyfin
    // series item (keyed like `series_provider_cache`). This is the show's
    // first air date, used as the Bangumi search floor; reading it from the
    // series item is robust
    // even when season 1 is not in the library. Cached once per series.
    let mut series_premiere_cache: std::collections::HashMap<
        ShowIdsKey,
        Option<String>,
    > = std::collections::HashMap::new();
    // Keyed like `series_provider_cache` (local deviation, see above).
    let mut series_lookup_errors: std::collections::HashMap<
        ShowIdsKey,
        &'static str,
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
            // Seed the sanitized diagnostic for this entry. It is only emitted
            // on the resulting record when the group fails, partially fails, or
            // goes unmatched, so successful syncs carry no diagnostic at all.
            let mut diag = build_bangumi_diagnostic(data, &diag_cfg);
            report.group_mut(data).seed_bangumi_diagnostic(&diag);
            let movie_title = clean_movie_title(data);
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
            let key = sync_guard_key("bangumi", data);
            let bangumi_window = if bangumi_allow_dup {
                bangumi_throttle
            } else {
                std::time::Duration::MAX
            };
            let Some(sync_guard) = state.try_begin_sync(&key, bangumi_window)
            else {
                debug!(item = %data.media_title, "bangumi: throttled, skip");
                continue;
            };
            let unmatched_key = bangumi_movie_unmatched_key(data);
            if state.is_bangumi_unmatched(&unmatched_key) {
                debug!(
                    item = %data.media_title,
                    "bangumi: movie recently unmatched, skip"
                );
                continue;
            }
            let series_provider_ids = std::collections::BTreeMap::new();
            let tmdb_errs_before = tmdb.degraded_error_count();
            let movie_outcome = resolve_bangumi_subject(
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
                &mut diag,
            )
            .await;
            report.group_mut(data).store_bangumi_diagnostic(&diag);
            let t = match movie_outcome {
                Ok(ResolveBangumiOutcome::Matched(t)) => t,
                Ok(ResolveBangumiOutcome::Unmatched { degraded }) => {
                    // Local deviation (P1-4): degraded unmatched is
                    // never negative-cached (legacy data may simply be
                    // incomplete); same for the TMDB-transient guard.
                    if !degraded
                        && tmdb.degraded_error_count() == tmdb_errs_before
                    {
                        state.mark_bangumi_unmatched(&unmatched_key);
                    }
                    report
                        .group_mut(data)
                        .push_bangumi_unmatched(&data.provider_ids, None);
                    continue;
                }
                Ok(ResolveBangumiOutcome::Skipped) => continue,
                Err(e) => {
                    report
                        .group_mut(data)
                        .record_bangumi_resolve_error(
                            &api,
                            &e,
                            &data.provider_ids,
                            None,
                        )
                        .await;
                    continue;
                }
            };
            match sync_movie_subject_outcome_with_wake_up(
                &api,
                t.subject_id,
                !t.degraded,
            )
            .await
            {
                Ok(MovieSyncOutcome::Marked(ids)) => {
                    // Local deviation: degraded match must not commit
                    // the MAX-window guard; re-resolve next settlement.
                    if !t.degraded {
                        sync_guard.commit();
                    }
                    info!(
                        "bangumi: movie marked {} episode(s) for subject {}",
                        ids.len(),
                        t.subject_id
                    );
                    // `Marked` always carries at least one id: an empty
                    // main-episode list returns `NoMainEpisodes` instead.
                    let resolved_title =
                        fetch_bangumi_title(&api, t.subject_id, &movie_title)
                            .await;
                    let sr = report
                        .group_mut(data)
                        .bangumi_subject_mut(t.subject_id);
                    sr.target_title = resolved_title;
                    sr.movie_ok = true;
                    if auto_mark_subject_watched
                        && let Err(e) = api
                            .maybe_mark_subject_watched_unless_degraded(
                                t.subject_id,
                                t.degraded,
                            )
                            .await
                    {
                        warn!(
                            "bangumi: Stage7 check failed for \
                             movie subject {}: {e}",
                            t.subject_id
                        );
                        let reason =
                            crate::sync_notify::classify_sync_error(&e);
                        report
                            .group_mut(data)
                            .record_bangumi_subject_error(
                                &api,
                                t.subject_id,
                                &movie_title,
                                reason,
                                &data.provider_ids,
                                None,
                            )
                            .await;
                    }
                }
                Ok(MovieSyncOutcome::AlreadyWatched) => {
                    if !t.degraded {
                        sync_guard.commit();
                    }
                    let resolved_title =
                        fetch_bangumi_title(&api, t.subject_id, &movie_title)
                            .await;
                    let sr = report
                        .group_mut(data)
                        .bangumi_subject_mut(t.subject_id);
                    sr.target_title = resolved_title;
                    sr.movie_already_watched = true;
                }
                Ok(MovieSyncOutcome::NoMainEpisodes) => {
                    // Divergence from upstream (commit + silent): nothing
                    // was marked, so committing would throttle this movie
                    // for the whole window — permanently when
                    // `allow_duplicate = false` — even after Bangumi adds
                    // main episodes. Drop the guard to roll the reservation
                    // back (a rewatch retries) and report the failure so
                    // the Overview shows why nothing synced.
                    drop(sync_guard);
                    info!(
                        "bangumi: movie subject {} has no main episodes",
                        t.subject_id
                    );
                    let resolved_title =
                        fetch_bangumi_title(&api, t.subject_id, &movie_title)
                            .await;
                    let sr = report
                        .group_mut(data)
                        .bangumi_subject_mut(t.subject_id);
                    sr.target_title = resolved_title;
                    sr.push_error("Bangumi 条目无主线集");
                }
                Err(e) => {
                    warn!(
                        "bangumi movie sync error for subject {}: {e}",
                        t.subject_id
                    );
                    let reason = crate::sync_notify::classify_sync_error(&e);
                    report
                        .group_mut(data)
                        .record_bangumi_subject_error(
                            &api,
                            t.subject_id,
                            &movie_title,
                            reason,
                            &data.provider_ids,
                            None,
                        )
                        .await;
                }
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

        // De-duplicate per season group so binge playlists or
        // multi-episode sessions are pre-aggregated and marked in single
        // PATCH calls. Local deviation: the group key/filter carry
        // server-kind/scheme/account dimensions (see
        // `bangumi_season_group_key`), so guards keyed by episode index
        // below only ever mix entries from one account on one server.
        if !seen_seasons.insert(bangumi_season_group_key(data)) {
            continue;
        }

        // Seed the sanitized diagnostic for this season. It is only stored once
        // the season is actually processed — a later episode of the same season
        // `continue`s above, so it can never overwrite the enriched snapshot
        // (episodes, TMDB id, series premiere) written by the first pass.
        let mut diag = build_bangumi_diagnostic(data, &diag_cfg);
        report.group_mut(data).seed_bangumi_diagnostic(&diag);

        // Collect all completed entries belonging to this season in this session.
        let season_entries: Vec<&SyncEntry<'_>> = entries
            .iter()
            .filter(|e| same_bangumi_season(data, e.data))
            .collect();

        let mut season_completed: Vec<(&PlaybackData, i64)> = Vec::new();
        let mut season_completed_guards: std::collections::HashMap<
            i64,
            Vec<crate::state::SyncGuard>,
        > = std::collections::HashMap::new();
        for e in &season_entries {
            let d = e.data;
            let Some(idx) = d.index else {
                continue;
            };
            if idx <= 0 || u32::try_from(idx).is_err() {
                continue;
            }
            let key = sync_guard_key("bangumi", d);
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
                season_completed_guards.entry(idx).or_default().push(guard);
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
        let (
            series_provider_ids,
            media_server_series_premiere,
            series_lookup_err,
        ) = if (!mappings.is_empty() || title_fallback)
            && !data.series_id.is_empty()
            && data.server.is_emby_like()
        {
            // Local deviation from upstream: caches keyed by
            // `show_ids_cache_key` (server/scheme/netloc/user/series),
            // not series_id alone — see declaration comment.
            let series_cache_key = show_ids_cache_key(data);
            if let (Some(ids), Some(prem)) = (
                series_provider_cache.get(&series_cache_key),
                series_premiere_cache.get(&series_cache_key),
            ) {
                (
                    ids.clone(),
                    prem.clone(),
                    series_lookup_errors.get(&series_cache_key).copied(),
                )
            } else {
                let base_url = format!("{}://{}", data.scheme, data.netloc);
                let emby = EmbyClient::new(
                    state.http_client(),
                    &base_url,
                    &data.api_key,
                    &data.user_id,
                )
                .with_device_id(data.device_id.clone());
                let (ids, prem, err_reason) = match emby
                    .item(&data.series_id)
                    .await
                {
                    Ok(item) => {
                        let prem = item.premiere_date.filter(|d| !d.is_empty());
                        (item.provider_ids, prem, None)
                    }
                    Err(e) => {
                        let reason =
                            crate::sync_notify::classify_media_server_error(&e);
                        warn!(
                            series_id = %data.series_id,
                            reason,
                            "bangumi: Emby series lookup failed: {e}"
                        );
                        (std::collections::BTreeMap::new(), None, Some(reason))
                    }
                };
                series_provider_cache
                    .insert(series_cache_key.clone(), ids.clone());
                series_premiere_cache
                    .insert(series_cache_key.clone(), prem.clone());
                if let Some(reason) = err_reason {
                    series_lookup_errors.insert(series_cache_key, reason);
                }
                (ids, prem, err_reason)
            }
        } else {
            (std::collections::BTreeMap::new(), None, None)
        };

        // Enrich the diagnostic with the series-level metadata resolved above:
        // the series TMDB id (series ids win over episode-level ones) and the
        // media server's series premiere date.
        if let Some(tmdb_id) = series_provider_ids
            .get("Tmdb")
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
        {
            diag.tmdb_id = Some(tmdb_id.to_owned());
        }
        if let Some(premiere) = media_server_series_premiere
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        {
            diag.emby_series_premiere = Some(premiere.to_owned());
        }
        // Every episode number this group is about to mark belongs in the
        // diagnostic's episode list.
        for ep in pending.keys() {
            push_diag_episode(&mut diag, *ep);
        }
        report.group_mut(data).store_bangumi_diagnostic(&diag);

        let tv_unmatched_key =
            |ep: i64| bangumi_tv_unmatched_key(data, ep, false);

        // Keep watching-only misses isolated from completed/backfill keys so a
        // silent below-threshold exit never suppresses the first completed
        // episode's `Unmatched` report and `open_mapping` badge.
        let watching_unmatched_key =
            |ep: i64| bangumi_tv_unmatched_key(data, ep, true);

        // Nothing to mark: register the subject as "watching" (enabled above).
        if pending.is_empty() {
            let watching_key = watching_unmatched_key(ep_index);
            let completed_key = tv_unmatched_key(ep_index);
            if state.is_bangumi_unmatched(&watching_key)
                || state.is_bangumi_unmatched(&completed_key)
            {
                debug!(
                    item = %data.media_title,
                    "bangumi: watching-only episode recently unmatched, skip"
                );
                continue;
            }
            let tmdb_errs_before = tmdb.degraded_error_count();
            let watching_outcome = resolve_bangumi_subject(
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
                &mut diag,
            )
            .await;
            report.group_mut(data).store_bangumi_diagnostic(&diag);
            match watching_outcome {
                Ok(ResolveBangumiOutcome::Matched(t)) if t.degraded => {
                    // Local deviation (P1-4): a watching-only registration
                    // is pure solidification of the resolution with no
                    // episode marking behind it, so a degraded match does
                    // not write the collection; a later v0 settlement will.
                    debug!(
                        subject_id = t.subject_id,
                        "bangumi: degraded match, skip watching registration"
                    );
                }
                Ok(ResolveBangumiOutcome::Matched(t)) => {
                    match api.ensure_collected_watching(t.subject_id).await {
                        Ok(()) => info!(
                            "bangumi: subject {} marked watching ({}%)",
                            t.subject_id, entry.progress as i64
                        ),
                        Err(e) => {
                            warn!(
                                "bangumi watching mark failed for {}: {e}",
                                t.subject_id
                            );
                            let fallback = crate::sync_notify::media_base_title(
                                &data.series_name,
                                &data.media_title,
                            );
                            let reason =
                                crate::sync_notify::classify_sync_error(&e);
                            report
                                .group_mut(data)
                                .record_bangumi_subject_error(
                                    &api,
                                    t.subject_id,
                                    &fallback,
                                    reason,
                                    &series_provider_ids,
                                    data.season_number,
                                )
                                .await;
                        }
                    }
                }
                Ok(ResolveBangumiOutcome::Unmatched { degraded }) => {
                    if let Some(reason) = series_lookup_err {
                        report.group_mut(data).push_bangumi_error(reason);
                    } else {
                        // Below watched threshold with no pending backfill:
                        // keep unmatched quiet (aligned with Trakt NoOp) and
                        // only suppress repeated watching-only probes.
                        // Local deviation (P1-4): degraded unmatched is
                        // never negative-cached (legacy data may simply be
                        // incomplete); same for the TMDB-transient guard.
                        if !degraded
                            && tmdb.degraded_error_count() == tmdb_errs_before
                        {
                            state.mark_bangumi_unmatched(&watching_key);
                        }
                        debug!(
                            item = %data.media_title,
                            "bangumi: below threshold watching-only unmatched, skip"
                        );
                    }
                }
                Ok(ResolveBangumiOutcome::Skipped) => {
                    if let Some(reason) = series_lookup_err {
                        report.group_mut(data).push_bangumi_error(reason);
                    }
                }
                Err(e) => {
                    report
                        .group_mut(data)
                        .record_bangumi_resolve_error(
                            &api,
                            &e,
                            &series_provider_ids,
                            data.season_number,
                        )
                        .await;
                }
            }
            continue;
        }

        let mut degraded_subjects: std::collections::HashSet<u64> =
            std::collections::HashSet::new();
        // Local deviation: subjects whose backfill write already failed
        // in this settlement. Their remaining candidates stay in
        // `pending`, so without this set Phase 2 would re-resolve the
        // same subject and repeat the failing PATCH once per remaining
        // episode. Skip the subject for the rest of the settlement;
        // guards stay uncommitted and the next settlement retries.
        // Other subjects still process. The failed subject's matched
        // candidate indices are remembered in `failed_anchor_indices`
        // (exposed by `process_backfill_collection`), so Phase 2
        // never selects those anchors — no repeated search POST
        // per remaining episode. They stay in `pending` (matched
        // is heuristic, not ownership), so another subject opened
        // by a different anchor can still claim them. Residual:
        // anchors that belong to the subject but did not match its
        // episode list (date mismatch), or whose matched set is
        // unknown because the episode-list fetch itself failed,
        // still resolve once and are skipped by subject id below;
        // those resolve-type skips are capped per settlement (see
        // `resolve_skips` in Phase 2) and rotate via the probe
        // cursor so the tail progresses across settlements.
        // Skipped anchors do not consume the MAX_COLLECTIONS
        // budget below.
        let mut failed_subjects: std::collections::HashSet<u64> =
            std::collections::HashSet::new();
        let mut failed_anchor_indices: std::collections::HashSet<i64> =
            std::collections::HashSet::new();
        // Local deviation: probe-rotation cursor key for this
        // series/season (see `next_phase2_anchor`).
        let probe_cursor_key = bangumi_tv_probe_cursor_key(data);
        let mut touched: std::collections::HashSet<u64> =
            std::collections::HashSet::new();
        // Local deviation: subjects that resolved but consumed no
        // pending episode (index/air-date mismatch). If completed
        // guards remain uncommitted after Phase 2, these report
        // REASON_UNMATCHED instead of dropping silently.
        let mut unconsumed_subjects: Vec<u64> = Vec::new();
        // Local deviation: the Phase 1 anchor episode when its
        // judgment was Unmatched, Skipped, or a negative-cache
        // hit. Phase 2 must not re-probe it within this
        // settlement (that would repeat the resolve Phase 1 just
        // made; Skipped and degraded / series-lookup-error
        // unmatched write no negative cache to stop it), so it
        // joins the anchor-exclusion set — excluded from
        // selection but NOT removed from `pending`, so a
        // different subject opened by another anchor can still
        // claim it (the anchor may belong to that subject even
        // though its own resolve was skipped/unmatched). Phase 1
        // deliberately does NOT advance the probe cursor: the
        // anchor is the highest completed episode (or a replayed
        // low one), unrelated to Phase 2 rotation order, so
        // persisting it would reset rotation every settlement
        // and starve the tail forever. Only Phase 2
        // resolve-skips rotate the cursor.
        let mut phase1_excluded_eps: std::collections::HashSet<i64> =
            std::collections::HashSet::new();
        let season_completed_indices: std::collections::HashSet<i64> =
            season_completed.iter().map(|(_, idx)| *idx).collect();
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
            let phase1_key = tv_unmatched_key(anchor_ep_index);
            let phase1_target = if state.is_bangumi_unmatched(&phase1_key) {
                debug!(
                    item = %anchor_data.media_title,
                    ep = anchor_ep_index,
                    "bangumi: Phase 1 episode recently unmatched, skip"
                );
                // Same exclusion as Unmatched/Skipped: Phase 2
                // must not select it as an anchor, but it stays
                // in `pending` claimable by another subject.
                phase1_excluded_eps.insert(anchor_ep_index);
                None
            } else {
                let tmdb_errs_before = tmdb.degraded_error_count();
                let anchor_outcome = resolve_bangumi_subject(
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
                    &mut diag,
                )
                .await;
                report
                    .group_mut(anchor_data)
                    .store_bangumi_diagnostic(&diag);
                match anchor_outcome {
                    Ok(ResolveBangumiOutcome::Matched(t)) => Some(t),
                    Ok(ResolveBangumiOutcome::Unmatched { degraded }) => {
                        phase1_excluded_eps.insert(anchor_ep_index);
                        if let Some(reason) = series_lookup_err {
                            report
                                .group_mut(anchor_data)
                                .push_bangumi_error(reason);
                        } else {
                            // Local deviation (P1-4): see movie site.
                            if !degraded
                                && tmdb.degraded_error_count()
                                    == tmdb_errs_before
                            {
                                state.mark_bangumi_unmatched(&phase1_key);
                            }
                            report
                                .group_mut(anchor_data)
                                .push_bangumi_unmatched(
                                    &series_provider_ids,
                                    anchor_data.season_number,
                                );
                        }
                        None
                    }
                    Ok(ResolveBangumiOutcome::Skipped) => {
                        phase1_excluded_eps.insert(anchor_ep_index);
                        if let Some(reason) = series_lookup_err {
                            report
                                .group_mut(anchor_data)
                                .push_bangumi_error(reason);
                        }
                        None
                    }
                    Err(e) => {
                        report
                            .group_mut(anchor_data)
                            .record_bangumi_resolve_error(
                                &api,
                                &e,
                                &series_provider_ids,
                                anchor_data.season_number,
                            )
                            .await;
                        // Transient API error: abort this season instead of
                        // re-hammering the failing search endpoint in Phase 2.
                        continue;
                    }
                }
            };
            if let Some(t) = phase1_target {
                let bf_res = process_backfill_collection(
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
                if t.degraded {
                    degraded_subjects.insert(t.subject_id);
                }
                if bf_res.error.is_some() {
                    failed_subjects.insert(t.subject_id);
                    failed_anchor_indices.extend(&bf_res.failed_indices);
                }
                if bf_res.consumed_indices.is_empty()
                    && bf_res.error.is_none()
                    && !season_completed.is_empty()
                    && !unconsumed_subjects.contains(&t.subject_id)
                {
                    unconsumed_subjects.push(t.subject_id);
                }
                for &idx in &bf_res.consumed_indices {
                    if let Some(guards) = season_completed_guards.remove(&idx) {
                        for guard in guards {
                            // Local deviation: degraded resolution
                            // drops the guard instead of committing
                            // the MAX window.
                            if !t.degraded {
                                guard.commit();
                            }
                        }
                    }
                }
                {
                    let fallback = crate::sync_notify::media_base_title(
                        &anchor_data.series_name,
                        &anchor_data.media_title,
                    );
                    report
                        .group_mut(anchor_data)
                        .record_bangumi_backfill(
                            &api,
                            t.subject_id,
                            &fallback,
                            &bf_res,
                            &season_completed_indices,
                        )
                        .await;
                }
                if let Some(reason) = bf_res.error {
                    let fallback = crate::sync_notify::media_base_title(
                        &anchor_data.series_name,
                        &anchor_data.media_title,
                    );
                    report
                        .group_mut(anchor_data)
                        .record_bangumi_subject_error(
                            &api,
                            t.subject_id,
                            &fallback,
                            reason,
                            &series_provider_ids,
                            anchor_data.season_number,
                        )
                        .await;
                }
                // If no episode belonged to the anchor collection (e.g. only
                // earlier split-arc episodes were pending) and the current
                // episode was not completed, still register the anchor subject
                // as watching when `mark_watching` is enabled.
                // Local deviation (P1-4): degraded anchor match does not
                // register Watching either (see watching-only site).
                if bf_res.consumed_indices.is_empty()
                    && season_completed.is_empty()
                    && mark_watching
                    && !t.degraded
                {
                    match api.ensure_collected_watching(t.subject_id).await {
                        Ok(()) => info!(
                            "bangumi: subject {} marked watching ({}%)",
                            t.subject_id, entry.progress as i64
                        ),
                        Err(e) => {
                            warn!(
                                "bangumi watching mark failed for {}: {e}",
                                t.subject_id
                            );
                            let fallback = crate::sync_notify::media_base_title(
                                &anchor_data.series_name,
                                &anchor_data.media_title,
                            );
                            let reason =
                                crate::sync_notify::classify_sync_error(&e);
                            report
                                .group_mut(anchor_data)
                                .record_bangumi_subject_error(
                                    &api,
                                    t.subject_id,
                                    &fallback,
                                    reason,
                                    &series_provider_ids,
                                    anchor_data.season_number,
                                )
                                .await;
                        }
                    }
                }
            }
        }

        // Phase 2 — remaining collections (for split arcs or backfilled history).
        // The budget counts only rounds that actually process a
        // collection; every selected anchor is removed from
        // `pending` (or the loop breaks), and excluded anchors
        // (failed-subject matched, Phase 1 judged) are never
        // selected, so the iteration cap derived from the
        // initial pending size still bounds the loop.
        let mut processed_collections = 0usize;
        // Local deviation: last anchor that actually processed a
        // collection, for cap-pressure rotation below.
        let mut last_processed_anchor: Option<i64> = None;
        // Local deviation: resolve-type skips (resolve unmatched /
        // skipped, or a failed subject recognized only after
        // resolve) each cost one resolve — search cache keys include
        // the episode date window, so a whole-season unmatched first
        // settlement would otherwise repeat search POSTs per
        // episode (pending-sized). Cap resolve-skip anchors at
        // MAX_COLLECTIONS per settlement (plus the Phase 1 anchor,
        // so at most 65 resolve-skip anchors; the search count per
        // resolve varies with keywords/stages, so 65 is an anchor
        // cap, not a search-request bound). Remaining episodes
        // retry next settlement: negative-cached ones skip cheaply,
        // and non-negative-cached shapes (degraded unmatched,
        // Skipped, unknown matched set) progress via the probe
        // cursor instead of re-probing the same head. Pre-resolve
        // skips (degraded, negative cache) cost no request and are
        // not capped; failed-subject matched anchors are excluded
        // from anchor selection outright (see `next_phase2_anchor`),
        // so a failed subject's remaining episodes never starve
        // other subjects.
        let mut resolve_skips = 0usize;
        let max_phase2_iterations = pending.len() + MAX_COLLECTIONS;
        let mut phase2_iterations = 0usize;
        while processed_collections < MAX_COLLECTIONS {
            phase2_iterations += 1;
            if phase2_iterations > max_phase2_iterations {
                break;
            }
            let Some(rem_index) = next_phase2_anchor(
                &pending,
                history_follow,
                &season_completed_indices,
                &[&failed_anchor_indices, &phase1_excluded_eps],
                state.bangumi_probe_cursor(&probe_cursor_key),
            ) else {
                break;
            };
            let phase2_key = tv_unmatched_key(rem_index);
            if state.is_bangumi_unmatched(&phase2_key) {
                debug!(
                    item = %anchor_data.media_title,
                    ep = rem_index,
                    "bangumi: Phase 2 episode recently unmatched, skip"
                );
                let _ = pending.remove(&rem_index);
                continue;
            }
            let rem_date = pending.get(&rem_index).cloned().flatten();
            let tmdb_errs_before = tmdb.degraded_error_count();
            let rem_outcome = resolve_bangumi_subject(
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
                &mut diag,
            )
            .await;
            report
                .group_mut(anchor_data)
                .store_bangumi_diagnostic(&diag);
            let t = match rem_outcome {
                Ok(ResolveBangumiOutcome::Matched(t)) => t,
                Ok(ResolveBangumiOutcome::Unmatched { degraded }) => {
                    if let Some(reason) = series_lookup_err {
                        report
                            .group_mut(anchor_data)
                            .push_bangumi_error(reason);
                    } else {
                        // Local deviation (P1-4): degraded unmatched is
                        // never negative-cached (legacy data may simply be
                        // incomplete); same for the TMDB-transient guard.
                        if !degraded
                            && tmdb.degraded_error_count() == tmdb_errs_before
                        {
                            state.mark_bangumi_unmatched(&phase2_key);
                        }
                        report.group_mut(anchor_data).push_bangumi_unmatched(
                            &series_provider_ids,
                            anchor_data.season_number,
                        );
                    }
                    // Rotation only: degraded/TMDB-transient
                    // unmatched still writes no negative cache.
                    state.mark_bangumi_probed(&probe_cursor_key, rem_index);
                    let _ = pending.remove(&rem_index);
                    resolve_skips += 1;
                    if resolve_skips >= MAX_COLLECTIONS {
                        break;
                    }
                    continue;
                }
                Ok(ResolveBangumiOutcome::Skipped) => {
                    if let Some(reason) = series_lookup_err {
                        report
                            .group_mut(anchor_data)
                            .push_bangumi_error(reason);
                    }
                    state.mark_bangumi_probed(&probe_cursor_key, rem_index);
                    let _ = pending.remove(&rem_index);
                    resolve_skips += 1;
                    if resolve_skips >= MAX_COLLECTIONS {
                        break;
                    }
                    continue;
                }
                Err(e) => {
                    report
                        .group_mut(anchor_data)
                        .record_bangumi_resolve_error(
                            &api,
                            &e,
                            &series_provider_ids,
                            anchor_data.season_number,
                        )
                        .await;
                    // Transient API error: stop Phase 2 immediately so
                    // remaining episodes do not repeat failing requests.
                    break;
                }
            };
            if failed_subjects.contains(&t.subject_id) {
                // Write already failed this settlement: drop this
                // anchor without repeating the PATCH or error report.
                // Matched anchors are excluded from selection; reaching
                // here means the anchor did not match the subject's
                // episode list or the matched set was unknown (see
                // the failed_subjects residual note), so resolve
                // already ran and this counts as a resolve-type
                // skip. The episode's guard stays uncommitted
                // (never consumed), so the next settlement retries;
                // the probe cursor keeps a long failed head from
                // starving the tail in the meantime.
                state.mark_bangumi_probed(&probe_cursor_key, rem_index);
                let _ = pending.remove(&rem_index);
                resolve_skips += 1;
                if resolve_skips >= MAX_COLLECTIONS {
                    break;
                }
                continue;
            }
            processed_collections += 1;
            last_processed_anchor = Some(rem_index);
            let bf_res = process_backfill_collection(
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
            if t.degraded {
                degraded_subjects.insert(t.subject_id);
            }
            if bf_res.error.is_some() {
                failed_subjects.insert(t.subject_id);
                failed_anchor_indices.extend(&bf_res.failed_indices);
            }
            if bf_res.consumed_indices.is_empty() && bf_res.error.is_none() {
                // Matched-but-unconsumed anchor (date/index
                // mismatch): no negative cache is written, so
                // rotate the probe cursor like other
                // resolve-skips or a >64-episode head of these
                // re-probes from the start every settlement and
                // starves the tail behind the processed cap.
                state.mark_bangumi_probed(&probe_cursor_key, rem_index);
                if !season_completed.is_empty()
                    && !unconsumed_subjects.contains(&t.subject_id)
                {
                    unconsumed_subjects.push(t.subject_id);
                }
            }
            for &idx in &bf_res.consumed_indices {
                if let Some(guards) = season_completed_guards.remove(&idx) {
                    for guard in guards {
                        if !t.degraded {
                            guard.commit();
                        }
                    }
                }
            }
            {
                let fallback = crate::sync_notify::media_base_title(
                    &anchor_data.series_name,
                    &anchor_data.media_title,
                );
                report
                    .group_mut(anchor_data)
                    .record_bangumi_backfill(
                        &api,
                        t.subject_id,
                        &fallback,
                        &bf_res,
                        &season_completed_indices,
                    )
                    .await;
            }
            if let Some(reason) = bf_res.error {
                let fallback = crate::sync_notify::media_base_title(
                    &anchor_data.series_name,
                    &anchor_data.media_title,
                );
                report
                    .group_mut(anchor_data)
                    .record_bangumi_subject_error(
                        &api,
                        t.subject_id,
                        &fallback,
                        reason,
                        &series_provider_ids,
                        anchor_data.season_number,
                    )
                    .await;
            }
            if pending.contains_key(&rem_index) {
                let _ = pending.remove(&rem_index);
            }
        }

        // Local deviation: consumed/error outcomes do not rotate
        // the probe cursor per anchor (the normal case needs no
        // rotation state), but under processed-cap pressure a
        // >64-distinct-subject head of them would re-process the
        // same 64 collections every settlement and starve the
        // tail. Only when the cap actually truncated Phase 2
        // with eligible pending remaining, mark the last
        // processed anchor so the next settlement resumes after
        // it in rotation order.
        if processed_collections >= MAX_COLLECTIONS
            && let Some(last) = last_processed_anchor
            && next_phase2_anchor(
                &pending,
                history_follow,
                &season_completed_indices,
                &[&failed_anchor_indices, &phase1_excluded_eps],
                state.bangumi_probe_cursor(&probe_cursor_key),
            )
            .is_some()
        {
            state.mark_bangumi_probed(&probe_cursor_key, last);
        }

        // Local deviation: completed episodes whose guard never
        // committed because every resolved subject consumed none of
        // them report unmatched (visible Partial/Failed) instead of
        // vanishing. Guards stay uncommitted and drop here, rolling
        // the reservation back so the next settlement retries; no
        // negative-cache write, degraded or not. Episodes already
        // reported via resolve error/unmatched/negative-cache have no
        // unconsumed candidate, so they are not double-reported.
        if !season_completed_guards.is_empty() {
            for subject_id in &unconsumed_subjects {
                report
                    .group_mut(anchor_data)
                    .push_bangumi_unconsumed(*subject_id);
            }
        }

        // Stage 7: auto-upgrade each touched subject to Watched when complete.
        if auto_mark_subject_watched {
            for subject_id in &touched {
                if let Err(e) = api
                    .maybe_mark_subject_watched_unless_degraded(
                        *subject_id,
                        degraded_subjects.contains(subject_id),
                    )
                    .await
                {
                    warn!(
                        "bangumi: Stage7 check failed for subject \
                         {subject_id}: {e}"
                    );
                    let fallback = crate::sync_notify::media_base_title(
                        &anchor_data.series_name,
                        &anchor_data.media_title,
                    );
                    let reason = crate::sync_notify::classify_sync_error(&e);
                    report
                        .group_mut(anchor_data)
                        .record_bangumi_subject_error(
                            &api,
                            *subject_id,
                            &fallback,
                            reason,
                            &series_provider_ids,
                            anchor_data.season_number,
                        )
                        .await;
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
///
/// Local deviation: `excluded` indices (matched candidates of a
/// subject whose write already failed this settlement, and the
/// Phase 1 anchor already judged Unmatched/Skipped/negative-
/// cached there) are never chosen as anchors but stay in
/// `pending`, so a different subject opened by another anchor
/// can still claim them — matched is a heuristic, not proof of
/// ownership (split-cour episodes can match the failed
/// subject's list yet belong to the next one), and a skipped
/// Phase 1 anchor may likewise belong to a later-opened
/// subject. Residual: if an excluded index is the only anchor
/// that could open its true subject, that subject waits for a
/// later settlement (or the failed subject recovering).
///
/// Local deviation: `probe_cursor` rotates selection across
/// settlements — the first eligible index after the cursor wins,
/// wrapping to the oldest. Resolve-skip outcomes advance the
/// cursor, so a deterministic skip head longer than the
/// per-settlement cap (degraded unmatched, Skipped, a failed
/// subject whose matched set is unknown, or a matched subject
/// that consumed nothing — none of which write a negative
/// cache) cannot starve the tail forever; the head is
/// re-probed once rotation wraps, preserving degraded
/// semantics. Consumed/error outcomes advance it only under
/// processed-cap pressure (see the Phase 2 loop tail).
fn next_phase2_anchor(
    pending: &std::collections::BTreeMap<i64, Option<String>>,
    history_follow: bool,
    season_completed_indices: &std::collections::HashSet<i64>,
    excluded: &[&std::collections::HashSet<i64>],
    probe_cursor: Option<i64>,
) -> Option<i64> {
    let eligible = |idx: &i64| {
        !excluded.iter().any(|set| set.contains(idx))
            && (history_follow || season_completed_indices.contains(idx))
    };
    if let Some(cursor) = probe_cursor
        && let Some(idx) =
            pending.keys().find(|idx| eligible(idx) && **idx > cursor)
    {
        return Some(*idx);
    }
    pending.keys().find(|idx| eligible(idx)).copied()
}

/// Mark every pending history episode that belongs to one resolved subject.
///
/// Matches the whole `pending` set against the subject's episode list by
/// air date (with a sort fallback), marks the not-yet-watched matches,
/// and removes the matched indices from `pending`. If any candidates
/// remain unconsumed and TMDB data is available, retries them with TMDB
/// air dates.
///
/// `touched` gains the subject id when at least one episode was freshly marked
/// (so the caller can run the Stage-7 completion check on it).
#[derive(Default)]
struct BackfillCollectionResult {
    consumed_indices: Vec<i64>,
    marked_indices: Vec<i64>,
    /// Local deviation: candidate indices that belong to this
    /// subject but were not consumed because a write chunk failed.
    /// The caller remembers them so Phase 2 skips those anchors
    /// before resolve instead of repeating one search POST per
    /// remaining episode. Not consumed: guards stay uncommitted
    /// and the next settlement retries.
    failed_indices: Vec<i64>,
    /// Local deviation: already-watched indices a failed chunk
    /// confirmed before its write failed, plus whether the subject
    /// collection was confirmed to exist. Preserved so the report
    /// guard does not route the chunk's 404 to ID Mapping.
    already_watched_indices: Vec<i64>,
    collection_confirmed: bool,
    error: Option<&'static str>,
}

/// Candidate chunk size for one `mark_backfill_in_subject` call.
/// Mirrors the Bangumi PATCH limit (100 episode ids) enforced inside
/// `mark_episodes_watched`, so one call can issue at most one PATCH.
const BACKFILL_CANDIDATE_CHUNK: usize = 100;

/// Mark backfill candidates in chunks of [`BACKFILL_CANDIDATE_CHUNK`],
/// accumulating consumed/marked indices into `result` and removing
/// them from `pending`. Returns the classified error of the first
/// failing chunk, if any; earlier chunks' success stays accumulated.
///
/// Local deviation: upstream passes all candidates in one call, and
/// the sync layer then PATCHes in 100-id chunks internally — a later
/// chunk's failure discards the whole outcome, so a >100-episode
/// backfill whose first PATCH chunk succeeded reported no progress
/// at all and its 404 was misrouted to ID Mapping as if the subject
/// did not exist. Chunking candidates here makes partial success
/// visible to the report guard. Request cost vs the upstream
/// single call, quantified: user-episode-collection pagination
/// is memoized per settlement on the client (see `BangumiApi`
/// memo) and the episode list is fetched once per pass as a
/// precompute snapshot reused by every chunk, so extra chunks
/// add at most one subject-collection GET each (that
/// check is deliberately unmemoized: a stale subject type could
/// downgrade Watched to Watching); PATCH count is
/// ceil(marked / 100) either way (the sync layer chunks PATCH ids
/// internally too), except a chunk whose matched set is partly
/// already-watched can split one upstream PATCH into two at the
/// boundary — at most ceil(candidates / 100) - 1 extra PATCHes in
/// the pathological alternating case. Claim arbitration is shared
/// across chunks via `BackfillBatchContext`, so a date-ambiguous
/// episode at a chunk boundary cannot steal the next chunk's sort.
#[allow(clippy::too_many_arguments)]
async fn mark_backfill_chunked(
    api: &etlp_sync::BangumiApi,
    subject_id: u64,
    candidates: &[etlp_sync::BackfillEpisode],
    ep_offset: i64,
    pending: &mut std::collections::BTreeMap<i64, Option<String>>,
    touched: &mut std::collections::HashSet<u64>,
    result: &mut BackfillCollectionResult,
    label: &str,
) -> Option<&'static str> {
    // Local deviation: learn which candidates belong to this
    // subject before writing, and reuse the precompute episode
    // list snapshot for every chunk: the list is fetched once
    // per pass, so a legacy-served list (not in the v0 read
    // cache) no longer retries the failing v0 episodes endpoint
    // once per chunk before the cached legacy fallback.
    // On a write failure the unconsumed matched indices are
    // exposed as `failed_indices` so Phase 2 can skip those
    // anchors before resolve. An empty match set means no chunk
    // would touch the collection either, so return early.
    let precompute = match etlp_sync::precompute_backfill(
        api, subject_id, candidates, ep_offset,
    )
    .await
    {
        Ok(precompute) => precompute,
        Err(e) => {
            warn!("bangumi {label} error for subject {subject_id}: {e}");
            return Some(crate::sync_notify::classify_sync_error(&e));
        }
    };
    let matched_indices = &precompute.matched_indices;
    if matched_indices.is_empty() {
        return None;
    }
    let mut ctx =
        etlp_sync::BackfillBatchContext::for_candidates(candidates, ep_offset);
    for chunk in candidates.chunks(BACKFILL_CANDIDATE_CHUNK) {
        match etlp_sync::mark_backfill_in_subject_ctx_episodes(
            api,
            subject_id,
            chunk,
            ep_offset,
            &mut ctx,
            &precompute.ep_list,
        )
        .await
        {
            Ok(outcome) => {
                for idx in &outcome.consumed {
                    let _ = pending.remove(idx);
                }
                result.consumed_indices.extend(outcome.consumed);
                if !outcome.marked.is_empty() {
                    info!(
                        "bangumi: {label} marked {} episode(s) for subject {}",
                        outcome.marked.len(),
                        subject_id
                    );
                    let _ = touched.insert(subject_id);
                    result.marked_indices.extend(outcome.marked_indices);
                }
            }
            Err(e) => {
                warn!(
                    "bangumi {label} error for subject {subject_id}: {}",
                    e.error
                );
                // Preserve the chunk's confirmed-existence evidence
                // for the report guard (see BackfillMarkError).
                result
                    .already_watched_indices
                    .extend(e.already_watched_indices);
                result.collection_confirmed |= e.collection_confirmed;
                result.failed_indices.extend(
                    matched_indices
                        .iter()
                        .filter(|idx| !result.consumed_indices.contains(idx)),
                );
                return Some(crate::sync_notify::classify_sync_error(&e.error));
            }
        }
    }
    None
}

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
) -> BackfillCollectionResult {
    let mut result = BackfillCollectionResult::default();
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
    if let Some(reason) = mark_backfill_chunked(
        api,
        subject_id,
        &candidates,
        ep_offset,
        pending,
        touched,
        &mut result,
        "backfill",
    )
    .await
    {
        result.error = Some(reason);
        return result;
    }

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
                    && let Some(reason) = mark_backfill_chunked(
                        api,
                        subject_id,
                        &emby_candidates,
                        ep_offset,
                        pending,
                        touched,
                        &mut result,
                        "backfill via Emby air_date fallback",
                    )
                    .await
                    && result.error.is_none()
                {
                    result.error = Some(reason);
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
                        && let Some(reason) = mark_backfill_chunked(
                            api,
                            subject_id,
                            &tmdb_candidates,
                            ep_offset,
                            pending,
                            touched,
                            &mut result,
                            "backfill via TMDB air_date fallback",
                        )
                        .await
                        && result.error.is_none()
                    {
                        result.error = Some(reason);
                    }
                }
            }
        }
    }

    result
}

enum ResolveBangumiOutcome {
    Matched(BangumiTarget),
    Skipped,
    /// Local deviation (P1-4): `degraded` marks a judgment legacy fallback
    /// data intervened in; it must not be written to the negative cache.
    Unmatched {
        degraded: bool,
    },
}

/// A resolved Bangumi subject plus the per-season episode offset to apply when
/// marking episodes. The offset is non-zero only for user-mapping matches.
struct BangumiTarget {
    subject_id: u64,
    ep_offset: i64,
    /// Local deviation (P1-4): legacy fallback data intervened in this
    /// resolution. The target may be marked this settlement (and the sync
    /// guard committed once that write is confirmed — the guard throttles
    /// duplicate marking of the item, it does not solidify the mapping),
    /// but must not be persisted to `bangumi_subjects.json` nor registered
    /// as Watching on a watching-only pass.
    ///
    /// Local deviation (P1-3): TMDB degraded errors (transient or
    /// auth) during the resolution set this flag too — the match was
    /// judged with missing/partial TMDB enrichment (air dates, alt
    /// titles, genres), so it gets exactly the legacy-degraded
    /// treatment: no subject-cache persist, no MAX-window guard
    /// commit, no Watching registration, no Stage-7 solidification.
    /// The next settlement re-resolves with TMDB hopefully back.
    degraded: bool,
}

impl BangumiTarget {
    /// A target resolved through auto-detection (no episode offset).
    fn auto(subject_id: u64, degraded: bool) -> Self {
        Self {
            subject_id,
            ep_offset: 0,
            degraded,
        }
    }
}

/// Local deviation: negative-cache key carries server/scheme/netloc/user
/// dimensions like `sync_guard_key` (netloc already embeds any path
/// prefix), so one account's unmatched result cannot suppress another's.
/// Extracted from the settlement loop so the dimensions are unit-testable.
fn bangumi_movie_unmatched_key(data: &PlaybackData) -> String {
    format!(
        "bangumi:movie:{}:{}:{}:{}:{}",
        data.server.as_str(),
        data.scheme,
        data.netloc,
        data.user_id,
        data.item_id
    )
}

/// TV counterpart of [`bangumi_movie_unmatched_key`]; `watching` selects
/// the isolated watching-only key space.
fn bangumi_tv_unmatched_key(
    data: &PlaybackData,
    ep: i64,
    watching: bool,
) -> String {
    let series = if data.series_id.is_empty() {
        &data.item_id
    } else {
        &data.series_id
    };
    let kind = if watching { "watching" } else { "tv" };
    format!(
        "bangumi:{kind}:{}:{}:{}:{}:{series}:{:?}:{ep}",
        data.server.as_str(),
        data.scheme,
        data.netloc,
        data.user_id,
        data.season_number
    )
}

/// Local deviation: per-series Phase 2 probe-rotation cursor key,
/// same identity dimensions as [`bangumi_tv_unmatched_key`] minus
/// the episode. See `AppState::mark_bangumi_probed`.
fn bangumi_tv_probe_cursor_key(data: &PlaybackData) -> String {
    let series = if data.series_id.is_empty() {
        &data.item_id
    } else {
        &data.series_id
    };
    format!(
        "bangumi:probe-cursor:{}:{}:{}:{}:{series}:{:?}",
        data.server.as_str(),
        data.scheme,
        data.netloc,
        data.user_id,
        data.season_number
    )
}

/// Local deviation (P1-3): whether TMDB recorded a degraded error
/// (transient failure or 401/403 auth failure — see
/// `TmdbClient::degraded_error_count`) since the snapshot taken at
/// Bangumi resolve entry. OR-ed into a matched target's `degraded`
/// flag so a match judged without full TMDB enrichment is not
/// solidified (subject cache / MAX guard / Watching / Stage 7),
/// consistent with the legacy-degraded rules. The unmatched
/// negative-cache rule is unchanged: callers keep their existing
/// transient-error snapshot guard, and this flag is not OR-ed into
/// `Unmatched`.
fn tmdb_degraded_since(
    tmdb: &etlp_sync::TmdbClient,
    degraded_before: usize,
) -> bool {
    // Local deviation (P2-1 precision): `degraded_error_count`
    // includes degraded *consumptions* (episode-date short-circuit,
    // per-id pinned alt-titles hit, auth-pinned None/empty hit), so
    // the snapshot-diff judges exactly entries that consumed
    // degraded data. OR-ing pass-level state tainted unrelated and
    // clean cache-hit entries in the same pass and, under permanent
    // TMDB auth failure, re-resolved them every settlement.
    tmdb.degraded_error_count() > degraded_before
}

/// Resolve the Bangumi subject for one entry.
///
/// Resolution order: a user-pinned `subject_map` mapping (highest priority,
/// carries an episode offset) → `provider_ids["Bangumi"]` → cache → title search
/// (gated to anime by `genres`). Returns `None` when the subject cannot be
/// determined.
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
    diag: &mut crate::sync_notify::BangumiSyncDiagnostic,
) -> Result<ResolveBangumiOutcome, etlp_sync::BangumiResolveError> {
    use etlp_sync::{MapProvider, match_mapping};

    // Local deviation (P1-3): snapshot TMDB degraded errors at
    // resolve entry; any transient/auth failure during this
    // resolution (genres gate, air dates, alt titles, original
    // title) marks a matched target degraded. Snapshot-diff, not
    // the absolute count, so an earlier entry's TMDB failure does
    // not taint this entry's judgment.
    let tmdb_degraded_before = tmdb.degraded_error_count();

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
            diag.subject_map_hit = true;
            return Ok(ResolveBangumiOutcome::Matched(BangumiTarget {
                subject_id: m.subject_id,
                ep_offset: m.ep_offset,
                // User-pinned mapping: no legacy data intervened.
                degraded: false,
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
    if let Some(tmdb_id) = tmdb_id_for_gate {
        diag.tmdb_id = Some(tmdb_id.to_string());
    }
    if !title_fallback {
        debug!(item = %data.media_title, "bangumi: no provider id, fallback off");
        return Ok(ResolveBangumiOutcome::Skipped);
    }
    let season = data.season_number.unwrap_or(1);

    // Season 0 in TMDB means "Specials / Extras". These do not map reliably
    // to any Bangumi subject via title search or the sequel chain.
    if season == 0 {
        info!(
            item = %data.media_title,
            series = %data.series_name,
            "bangumi: S0 specials are skipped — ID mappings cannot target \
             season 0 (bangumi_map rejects S0), so S0 needs separate handling"
        );
        return Ok(ResolveBangumiOutcome::Skipped);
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
        return Ok(ResolveBangumiOutcome::Skipped);
    }

    // Local deviation (P2-2): a persisted subject mapping is
    // consulted before the genres gate. The gate exists to keep
    // non-anime out of title search; a cache hit needs no search,
    // and gating it meant empty genres / TMDB down silently
    // Skipped an already-mapped series every settlement (and paid
    // a TMDB genres detail per pass for nothing). S0/episode-0
    // stay above: those never legitimately enter the cache.
    // Local deviation (P2-2 precision): explicit non-empty genres
    // that do not match are strong counter-evidence against a
    // persisted mapping (wrong-era write / series_id reuse /
    // metadata correction) — fall through to the gate instead of
    // solidifying it. Empty or matching genres keep the bypass.
    // Movies never use the TV subject cache.
    if !is_movie
        && (data.genres.is_empty() || genres_match(&data.genres, genres))
        && !data.series_id.is_empty()
        && let Some(id) = cache.get_scoped(
            data.server.as_str(),
            &data.scheme,
            &data.netloc,
            &data.user_id,
            &data.series_id,
            season,
            ep_index,
        )
    {
        // Log once per subject per pass: a many-episode backfill would
        // otherwise repeat this line for every episode and flood the log.
        if scrape_cache.cache_hit_logged.insert(id) {
            debug!(id, "bangumi: subject from cache");
        }
        // Previously persisted mapping: judged in an earlier pass
        // and independent of this pass's TMDB state, so it is not
        // degraded by an unrelated entry's TMDB failure (P2-1
        // precision / cache-hit exemption) and converges under
        // permanent TMDB auth failure with zero TMDB requests.
        let _ = tmdb_degraded_before;
        return Ok(ResolveBangumiOutcome::Matched(BangumiTarget::auto(
            id, false,
        )));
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
        if data.genres.is_empty() && tmdb_id_for_gate.is_none() {
            // Local deviation (P2): empty genres with no TMDB id to
            // check against skips every settlement until metadata
            // appears; surface it at info instead of debug so the
            // silent non-sync is diagnosable at default log levels.
            info!(
                item = %data.media_title,
                "bangumi: no genres and no TMDB id, cannot verify anime; \
                 skip title search (add genres/TMDB id or an explicit \
                 ID mapping in Settings → Bangumi)"
            );
        } else {
            debug!(item = %data.media_title, "bangumi: genres gate, skip fallback");
        }
        return Ok(ResolveBangumiOutcome::Skipped);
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
                if diag.tmdb_episode_air_date.is_none() {
                    diag.tmdb_episode_air_date = tmdb_date.clone();
                }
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
                    if diag.tmdb_episode_air_date.is_none() {
                        diag.tmdb_episode_air_date = date.clone();
                    }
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

        // Primary localized title first, then native `OriginalTitle`, then
        // TMDB's `original_title` — aligned with TV resolution order.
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
            return Ok(ResolveBangumiOutcome::Skipped);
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
        let mut degraded = false;
        let mut id =
            match etlp_sync::resolve_by_web_scrape_with_context_outcome(
                &req,
                scrape_cache,
                api,
            )
            .await
            {
                Ok(outcome) => {
                    // Local deviation (P1-4): OR across the
                    // alternate-date retry too — a degraded first
                    // attempt suppresses solidification of the
                    // final outcome (cost: one re-resolve later).
                    degraded |= outcome.degraded;
                    outcome.subject_id
                }
                Err(e) => {
                    warn!(
                        title = %data.media_title,
                        "bangumi: aborting movie resolution due to transient API error: {e}"
                    );
                    return Err(e);
                }
            };

        if id.is_none() && tmdb_movie_id > 0 {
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
                    id = match etlp_sync::resolve_by_web_scrape_with_context_outcome(
                        &retry_req,
                        scrape_cache,
                        api,
                    )
                    .await
                    {
                        Ok(outcome) => {
                            // Local deviation (P1-4): OR across the
                            // alternate-date retry too — a degraded first
                            // attempt suppresses solidification of the
                            // final outcome (cost: one re-resolve later).
                            degraded |= outcome.degraded;
                            outcome.subject_id
                        }
                        Err(e) => {
                            warn!(
                                title = %data.media_title,
                                "bangumi: aborting movie resolution retry due to transient API error: {e}"
                            );
                            return Err(e);
                        }
                    };
                }
                etlp_config::DatePreference::Emby
                    if ep_premiere_date.is_some() =>
                {
                    let tmdb_date =
                        tmdb.movie_release_date(tmdb_movie_id).await;
                    if diag.tmdb_episode_air_date.is_none() {
                        diag.tmdb_episode_air_date = tmdb_date.clone();
                    }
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
                            match etlp_sync::resolve_by_web_scrape_with_context_outcome(
                                &retry_req,
                                scrape_cache,
                                api,
                            )
                            .await
                            {
                                Ok(outcome) => {
                            // Local deviation (P1-4): OR across the
                            // alternate-date retry too — a degraded first
                            // attempt suppresses solidification of the
                            // final outcome (cost: one re-resolve later).
                            degraded |= outcome.degraded;
                            outcome.subject_id
                        }
                                Err(e) => {
                                    warn!(
                                        title = %data.media_title,
                                        "bangumi: aborting movie resolution retry due to transient API error: {e}"
                                    );
                                    return Err(e);
                                }
                            };
                    }
                }
                _ => {}
            }
        }

        let Some(id) = id else {
            // Local deviation (P2-1): an unmatched judged in a
            // degraded TMDB pass must not be negative-cached either.
            let degraded =
                degraded || tmdb_degraded_since(tmdb, tmdb_degraded_before);
            return Ok(ResolveBangumiOutcome::Unmatched { degraded });
        };
        info!(
            subject_id = id,
            title = %data.media_title,
            "bangumi: movie subject resolved"
        );
        // Movies never persist to bangumi_subjects.json (TV-only cache
        // below), so a degraded movie match has nothing to suppress here;
        // the flag still travels for the watching/marking audit in callers.
        // Local deviation (P1-3): TMDB degraded errors during this
        // resolution degrade the match like legacy data does.
        let degraded =
            degraded || tmdb_degraded_since(tmdb, tmdb_degraded_before);
        return Ok(ResolveBangumiOutcome::Matched(BangumiTarget::auto(
            id, degraded,
        )));
    }

    // ── TV episode resolution ──────────────────────────────────────────────────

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
        return Ok(ResolveBangumiOutcome::Skipped);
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
            if diag.tmdb_episode_air_date.is_none() {
                diag.tmdb_episode_air_date = tmdb_date.clone();
            }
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
                if diag.tmdb_episode_air_date.is_none() {
                    diag.tmdb_episode_air_date = date.clone();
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
            let series_date = tmdb.series_first_air_date(tid).await;
            if diag.tmdb_series_premiere.is_none() {
                diag.tmdb_series_premiere = series_date.clone();
            }
            series_date.or_else(|| season_premiere_date.clone())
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

    let mut degraded = false;
    let mut id = match etlp_sync::resolve_by_web_scrape_with_context_outcome(
        &req,
        scrape_cache,
        api,
    )
    .await
    {
        Ok(outcome) => {
            // Local deviation (P1-4): OR across the
            // alternate-date retry too — a degraded first
            // attempt suppresses solidification of the
            // final outcome (cost: one re-resolve later).
            degraded |= outcome.degraded;
            outcome.subject_id
        }
        Err(e) => {
            warn!(
                series = %data.series_name,
                season,
                episode = ep_index,
                "bangumi: aborting TV resolution due to transient API error: {e}"
            );
            return Err(e);
        }
    };

    if id.is_none() {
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
                id =
                    match etlp_sync::resolve_by_web_scrape_with_context_outcome(
                        &retry_req,
                        scrape_cache,
                        api,
                    )
                    .await
                    {
                        Ok(outcome) => {
                            // Local deviation (P1-4): OR across the
                            // alternate-date retry too — a degraded first
                            // attempt suppresses solidification of the
                            // final outcome (cost: one re-resolve later).
                            degraded |= outcome.degraded;
                            outcome.subject_id
                        }
                        Err(e) => {
                            warn!(
                                series = %data.series_name,
                                season,
                                episode = ep_index,
                                "bangumi: aborting TV resolution retry due to transient API error: {e}"
                            );
                            return Err(e);
                        }
                    };
            }
            etlp_config::DatePreference::Emby
                if ep_premiere_date.is_some()
                    && let (Some(tid), Some(ep), Some(s)) =
                        (tmdb_series_id, ep_u32, s_u32) =>
            {
                let tmdb_ep_date = tmdb.episode_air_date(tid, s, ep).await;
                if diag.tmdb_episode_air_date.is_none() {
                    diag.tmdb_episode_air_date = tmdb_ep_date.clone();
                }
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
                    id = match etlp_sync::resolve_by_web_scrape_with_context_outcome(
                        &retry_req,
                        scrape_cache,
                        api,
                    )
                    .await
                    {
                        Ok(outcome) => {
                            // Local deviation (P1-4): OR across the
                            // alternate-date retry too — a degraded first
                            // attempt suppresses solidification of the
                            // final outcome (cost: one re-resolve later).
                            degraded |= outcome.degraded;
                            outcome.subject_id
                        }
                        Err(e) => {
                            warn!(
                                series = %data.series_name,
                                season,
                                episode = ep_index,
                                "bangumi: aborting TV resolution retry due to transient API error: {e}"
                            );
                            return Err(e);
                        }
                    };
                }
            }
            _ => {}
        }
    }

    let Some(id) = id else {
        // Local deviation (P2-1): see the movie branch.
        let degraded =
            degraded || tmdb_degraded_since(tmdb, tmdb_degraded_before);
        return Ok(ResolveBangumiOutcome::Unmatched { degraded });
    };

    info!(
        subject_id = id,
        series = %data.series_name,
        season,
        episode = ep_index,
        "bangumi: TV subject resolved"
    );
    // Local deviation (P1-3): TMDB degraded errors during this
    // resolution degrade the match like legacy data does, before
    // the persist decision below.
    let degraded = degraded || tmdb_degraded_since(tmdb, tmdb_degraded_before);
    // Local deviation (P1-4): a degraded (legacy-judged) match is marked
    // this settlement but never persisted to bangumi_subjects.json; the
    // next settlement re-resolves against v0 and persists only then.
    if !degraded
        && !data.series_id.is_empty()
        && let Err(e) = cache.insert_scoped(
            data.server.as_str(),
            &data.scheme,
            &data.netloc,
            &data.user_id,
            &data.series_id,
            season,
            ep_index,
            id,
            cache_path,
        )
    {
        warn!("bangumi: subject cache write failed: {e}");
    }
    Ok(ResolveBangumiOutcome::Matched(BangumiTarget::auto(
        id, degraded,
    )))
}

/// Whether any of `item_genres` matches the `|`-separated `pattern`.
///
/// Matching is case-insensitive substring on each alternative. An empty
/// pattern allows everything.
///
/// Local deviation (P1-3): an item with no genres does *not* pass a
/// non-empty pattern. Empty means unknown — missing media-server
/// genre metadata, or a TMDB genres fetch that failed/was rejected
/// and returned empty — not "is anime". Passing unknown genres let
/// non-anime items (or anime judged with TMDB down) through the
/// title-search gate and solidify the result; now the gate falls
/// through to the TMDB genres check, and skips title search when
/// neither source knows the genres.
fn genres_match(item_genres: &[String], pattern: &str) -> bool {
    let alternatives: Vec<String> = pattern
        .split('|')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if alternatives.is_empty() {
        return true;
    }
    if item_genres.is_empty() {
        return false;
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

/// Local selection page / toast play entry with the
/// single-play gate already CAS-reserved by the caller
/// (`try_reserve_play`, before any payload fetch, so a
/// double-click cannot issue two play requests). This
/// function never releases the reservation: on error
/// the caller's RAII guard releases it on drop; on
/// success the caller disarms the guard and the
/// playback chain owns the count, decrementing it at
/// player exit.
pub(crate) fn play_local_payload_reserved(
    state: &SharedState,
    payload: serde_json::Value,
) -> Result<(), (u16, String)> {
    let received: ReceivedData = match serde_json::from_value(payload) {
        Ok(r) => r,
        Err(e) => {
            return Err((500, format!("播放启动失败，看本地日志: {e}")));
        }
    };
    let _ = state.reload_config_from_disk();
    tokio::spawn(start_emby_play_inner(state.clone(), received, true));
    Ok(())
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::player_proxy_url;
    use axum::body::Body;

    #[test]
    fn player_proxy_falls_back_to_https_only_legacy_config() {
        assert_eq!(
            player_proxy_url(None, Some("https://proxy.example.com:8443"))
                .as_deref(),
            Some("https://proxy.example.com:8443")
        );
        assert_eq!(
            player_proxy_url(Some("  "), Some("http://127.0.0.1:7890"))
                .as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            player_proxy_url(
                Some("http://127.0.0.1:7890"),
                Some("https://proxy.example.com:8443")
            )
            .as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(player_proxy_url(None, None), None);
        assert_eq!(player_proxy_url(Some(""), Some(" ")), None);
    }
    use axum::http::{Method, Request, StatusCode};
    use etlp_core::{PlaybackData, Server};
    use tower::ServiceExt as _;

    use crate::router::{ROUTE_EMBY, ROUTE_ETLP, ROUTE_PLEX, build_router};
    use crate::state::SharedState;
    use crate::state::test_helpers::test_state;
    use etlp_metrics::PlayMetrics;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use super::PlayerKind;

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

    fn save_test_session(state: &SharedState, session_id: usize) {
        state.save_active_session(etlp_core::ActiveSession {
            session_id,
            ipc_path: "/tmp/test-ipc".into(),
            player_kind: PlayerKind::Mpv,
            data: PlaybackData::default(),
            episode_list: Vec::new(),
            ordered_episodes: Vec::new(),
            disable_progress_report: false,
            created_at: None,
        });
    }

    fn session_present(state: &SharedState, session_id: usize) -> bool {
        state
            .active_sessions
            .lock()
            .expect("sessions lock")
            .contains_key(&session_id)
    }

    /// Local deviation: the selector play gate tracks the player,
    /// not the settlement sync. While the player runs a second play
    /// is 409; once settlement is handed to the background the gate
    /// releases even though the sync is still blocked, and the
    /// persisted session survives until the sync completes.
    #[tokio::test]
    async fn settlement_releases_play_gate_while_sync_blocked() {
        let (state, _dir) = test_state();
        state.active_players.store(1, Ordering::Release);
        save_test_session(&state, 41);

        // Player still running: gate holds — a second
        // click cannot reserve it.
        assert!(!state.try_reserve_play());

        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let handle = super::spawn_settlement(state.clone(), 41, async move {
            let _ = rx.await;
        });

        // Player exited, sync blocked: gate released (payload parse
        // error now surfaces instead of 409), session still present.
        assert_eq!(state.active_players.load(Ordering::Acquire), 0);
        assert!(state.try_reserve_play());
        // Double-click: the second reservation fails while
        // the first payload is still being built.
        assert!(!state.try_reserve_play());
        let err =
            super::play_local_payload_reserved(&state, serde_json::json!("x"))
                .expect_err("invalid payload still rejected");
        assert_eq!(err.0, 500);
        // Single ownership: the payload entry does not
        // release on error — the caller does, exactly
        // once. (Releasing in both places double-freed
        // the count on the toast path.)
        assert_eq!(state.active_players.load(Ordering::Acquire), 1);
        state.release_play_reservation();
        assert_eq!(state.active_players.load(Ordering::Acquire), 0);
        assert!(session_present(&state, 41));

        tx.send(()).expect("release sync");
        handle.await.expect("settlement task");
        assert!(!session_present(&state, 41));
        assert_eq!(state.active_players.load(Ordering::Acquire), 0);
    }

    /// Settlements serialize with each other even though playback
    /// is unblocked: the second sync must not start until the
    /// first finishes, and each session is removed only after its
    /// own sync.
    #[tokio::test]
    async fn settlements_serialize_behind_settlement_lock() {
        use std::sync::atomic::AtomicBool;
        let (state, _dir) = test_state();
        state.active_players.store(2, Ordering::Release);
        save_test_session(&state, 51);
        save_test_session(&state, 52);

        let order = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let second_started = std::sync::Arc::new(AtomicBool::new(false));
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();

        let order1 = order.clone();
        let first = super::spawn_settlement(state.clone(), 51, async move {
            let _ = rx.await;
            order1.lock().expect("order lock").push(1usize);
        });
        let order2 = order.clone();
        let started2 = second_started.clone();
        let second = super::spawn_settlement(state.clone(), 52, async move {
            started2.store(true, Ordering::Release);
            order2.lock().expect("order lock").push(2usize);
        });

        // Both players exited: gate fully released, but the second
        // sync is queued behind the blocked first.
        assert_eq!(state.active_players.load(Ordering::Acquire), 0);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!second_started.load(Ordering::Acquire));
        assert!(session_present(&state, 51));
        assert!(session_present(&state, 52));

        tx.send(()).expect("release first sync");
        first.await.expect("first settlement");
        second.await.expect("second settlement");
        assert_eq!(*order.lock().expect("order lock"), vec![1, 2]);
        assert!(!session_present(&state, 51));
        assert!(!session_present(&state, 52));
    }

    fn intent_test_entry() -> super::OwnedSyncEntry {
        super::OwnedSyncEntry {
            stop_sec: 1400,
            progress: 97.0,
            completed: true,
            played_marked: true,
            data: PlaybackData {
                server: Server::Emby,
                scheme: "https".into(),
                netloc: "emby.example.com:443".into(),
                api_key: "SECRET-TOKEN".into(),
                headers: [("Authorization".into(), "SECRET-HEADER".into())]
                    .into_iter()
                    .collect(),
                play_session_id: "SECRET-SESSION".into(),
                stream_url: "https://emby.example.com/stream?api_key=SECRET"
                    .into(),
                media_path: "https://emby.example.com/stream?api_key=SECRET"
                    .into(),
                user_id: "user-1".into(),
                item_id: "ep1".into(),
                item_type: "Episode".into(),
                series_id: "series1".into(),
                series_name: "Series".into(),
                season_number: Some(1),
                index: Some(3),
                media_title: "Series S01E03".into(),
                total_sec: 1440,
                ..PlaybackData::default()
            },
        }
    }

    fn intent_test_intent(
        state: &SharedState,
        session_id: usize,
    ) -> super::SettlementIntent {
        let owned = intent_test_entry();
        let snapshot = super::capture_settlement_snapshot(state);
        super::SettlementIntent {
            id: format!("test-intent-{session_id}"),
            session_id: Some(session_id),
            enqueued_at: 1_700_000_000,
            account_fingerprint: super::full_fingerprint(
                &snapshot.config_fingerprint,
                &snapshot.token_hash,
            ),
            config_fingerprint: snapshot.config_fingerprint.clone(),
            bangumi_fingerprint: snapshot.bangumi_fingerprint.clone(),
            trakt_fingerprint: super::full_fingerprint(
                &snapshot.trakt_config_fingerprint,
                &snapshot.token_hash,
            ),
            trakt_config_fingerprint: snapshot.trakt_config_fingerprint.clone(),
            watched_at: super::rfc3339_utc(1_700_000_000),
            entries: vec![super::SettlementIntentEntry {
                stop_sec: owned.stop_sec,
                progress: owned.progress,
                completed: owned.completed,
                played_marked: owned.played_marked,
                data: super::SettlementIntentData::from_playback(&owned.data),
            }],
        }
    }

    fn write_saved_server(state: &SharedState) {
        // Saved spelling without the default port; the intent's
        // playback address carries :443 and must still resolve.
        std::fs::write(
            state.working_dir.join(super::LOCAL_SESSION_FILE),
            serde_json::json!({
                "servers": {
                    "https://emby.example.com": {
                        "user_id": "user-1",
                        "token": "saved-token",
                    }
                }
            })
            .to_string(),
        )
        .expect("write session store");
    }

    async fn wait_intents_empty(state: &SharedState) {
        for _ in 0..200 {
            if super::load_settlement_intents(state).is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("settlement intents never drained");
    }

    /// Non-regular-file closure: FIFO token / intent / session
    /// files snapshot and load as absent promptly instead of
    /// wedging settlement capture or the intent-file lock.
    /// Thread + timeout so a regression fails instead of
    /// hanging the suite.
    #[cfg(unix)]
    #[test]
    fn settlement_fifo_state_files_load_as_absent_without_blocking() {
        let (state, _dir) = test_state();
        for name in [
            etlp_sync::TraktApi::TOKEN_FILE_NAME,
            super::SETTLEMENT_INTENTS_FILE,
            super::LOCAL_SESSION_FILE,
        ] {
            let path = state.working_dir.join(name);
            let status = std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .expect("run mkfifo");
            assert!(status.success(), "mkfifo {}", path.display());
        }
        let data = super::SettlementIntentData::from_playback(
            &intent_test_entry().data,
        );
        let thread_state = state.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let snapshot = super::capture_settlement_snapshot(&thread_state);
            let _ = tx.send((
                snapshot.trakt_token.is_none()
                    && snapshot.trakt_token_file.is_none(),
                super::load_settlement_intents(&thread_state).is_empty(),
                super::resolve_intent_credential(&thread_state, &data)
                    .is_none(),
            ));
        });
        let (snapshot_absent, intents_empty, credential_none) = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("settlement FIFO read blocked (regression?)");
        assert!(snapshot_absent, "FIFO token snapshots as absent");
        assert!(intents_empty, "FIFO intent file loads as empty");
        assert!(credential_none, "FIFO session store resolves unsaved");
        // The FIFO intent file is not quarantined as corrupt.
        assert!(
            !state
                .working_dir
                .join(super::SETTLEMENT_INTENTS_FILE)
                .is_file()
        );
    }

    /// Local deviation: the persisted intent carries no credential
    /// material, survives a restart (fresh load), replays through
    /// the settlement path with the token re-resolved from the
    /// saved local session, and is removed once settled.
    #[tokio::test]
    async fn settlement_intent_persist_replay_roundtrip_and_done_removal() {
        let (state, _dir) = test_state();
        write_saved_server(&state);
        save_test_session(&state, 71);
        let intent = intent_test_intent(&state, 71);
        assert!(super::persist_settlement_intent(&state, &intent));

        let text =
            std::fs::read_to_string(super::settlement_intents_path(&state))
                .expect("intent file");
        for secret in [
            "SECRET-TOKEN",
            "SECRET-HEADER",
            "SECRET-SESSION",
            "api_key=SECRET",
        ] {
            assert!(!text.contains(secret), "intent leaked {secret}");
        }
        // Roundtrip: a fresh load sees the same intent.
        let loaded = super::load_settlement_intents(&state);
        assert_eq!(loaded.len(), 1);
        let loaded_intent = loaded.first().expect("one intent");
        let loaded_entry = loaded_intent.entries.first().expect("one entry");
        assert_eq!(loaded_intent.id, intent.id);
        assert_eq!(loaded_entry.data.item_id, "ep1");
        assert_eq!(loaded_entry.data.index, Some(3));
        assert!(loaded_entry.completed);

        // Credential re-resolves from the saved session (default
        // port variant), never from the intent itself.
        assert_eq!(
            super::resolve_intent_credential(&state, &loaded_entry.data)
                .as_deref(),
            Some("saved-token")
        );

        super::replay_pending_settlements(state.clone());
        wait_intents_empty(&state).await;
        assert!(
            !super::settlement_intents_path(&state).exists(),
            "done intent file removed"
        );
        assert!(!session_present(&state, 71));
    }

    /// Local deviation: an intent whose server cannot be resolved
    /// from saved local sessions (never saved / Plex / user
    /// mismatch) is dropped with its session, not replayed.
    #[tokio::test]
    async fn settlement_intent_unresolvable_server_dropped() {
        let (state, _dir) = test_state();
        // No saved servers at all.
        save_test_session(&state, 72);
        let intent = intent_test_intent(&state, 72);
        assert!(super::persist_settlement_intent(&state, &intent));
        assert!(
            super::resolve_intent_credential(
                &state,
                &intent.entries.first().expect("entry").data
            )
            .is_none()
        );

        super::replay_pending_settlements(state.clone());
        assert!(super::load_settlement_intents(&state).is_empty());
        assert!(!session_present(&state, 72));

        // Saved server but a different user must not resolve either.
        write_saved_server(&state);
        let mut other = intent_test_intent(&state, 73);
        other.entries.first_mut().expect("entry").data.user_id =
            "someone-else".into();
        assert!(
            super::resolve_intent_credential(
                &state,
                &other.entries.first().expect("entry").data
            )
            .is_none()
        );
    }

    /// Local deviation: the account fingerprint captured at
    /// enqueue gates execution — a settlement queued/replayed
    /// under a different Bangumi/Trakt account is skipped and its
    /// intent dropped instead of marking the wrong account.
    #[tokio::test]
    async fn settlement_account_mismatch_skips_and_drops() {
        let (state, _dir) = test_state();
        write_saved_server(&state);
        save_test_session(&state, 74);
        let mut intent = intent_test_intent(&state, 74);
        // Fingerprint of some other account than the configured one.
        intent.account_fingerprint = super::sha256_hex("other-account");
        intent.config_fingerprint = String::new();
        intent.bangumi_fingerprint = String::new();
        intent.trakt_fingerprint = String::new();
        intent.trakt_config_fingerprint = String::new();
        assert!(!super::settlement_account_matches(
            &state,
            &intent.account_fingerprint
        ));
        assert!(super::persist_settlement_intent(&state, &intent));

        super::replay_pending_settlements(state.clone());
        wait_intents_empty(&state).await;
        assert!(!session_present(&state, 74));

        // Fingerprint identity rules: username AND credential hash
        // are bound — swapping the Bangumi token reads as an
        // account change even with the username untouched.
        let (cfg_state, _cfg_dir) = test_state();
        let base = super::account_fingerprint(&cfg_state);
        {
            let mut cfg = cfg_state.config.write().expect("config");
            cfg.bangumi.username = "alice".into();
            cfg.bangumi.access_token = "token-1".into();
        }
        let alice = super::account_fingerprint(&cfg_state);
        assert_ne!(base, alice);
        {
            let mut cfg = cfg_state.config.write().expect("config");
            cfg.bangumi.access_token = "token-2".into();
        }
        assert_ne!(alice, super::account_fingerprint(&cfg_state));
        {
            let mut cfg = cfg_state.config.write().expect("config");
            cfg.bangumi.username = "bob".into();
        }
        assert_ne!(alice, super::account_fingerprint(&cfg_state));
    }

    /// Local deviation (v11): execution snapshot is immutable —
    /// switching accounts in config after capture does not change
    /// what the settlement syncs with; the gate distinguishes a
    /// Trakt token-only change (verify live identity) from a
    /// config account change (mismatch).
    #[test]
    fn settlement_snapshot_and_gate_token_rotation() {
        let (state, _dir) = test_state();
        {
            let mut cfg = state.config.write().expect("config");
            cfg.trakt.user_name = "alice".into();
            cfg.trakt.client_id = "client-1".into();
            cfg.bangumi.username = "alice-bgm".into();
            cfg.bangumi.access_token = "bgm-tok-1".into();
        }
        let write_token = |refresh: &str| {
            std::fs::write(
                state.working_dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME),
                serde_json::json!({
                    "access_token": "acc",
                    "token_type": "bearer",
                    "expires_in": 86400,
                    "refresh_token": refresh,
                    "created_at": 1_700_000_000u64,
                })
                .to_string(),
            )
            .expect("write token");
        };
        write_token("refresh-1");
        let intent = intent_test_intent(&state, 75);

        // Unchanged: exact match.
        let snapshot = super::capture_settlement_snapshot(&state);
        assert_eq!(
            super::settlement_gate(&intent, &snapshot),
            super::SettlementGate {
                bangumi: true,
                bangumi_verify_identity: false,
                trakt: super::TraktGate::Allow,
            }
        );

        // Token file rotated (refresh or switch): config part
        // still matches and a username is configured, so the
        // gate defers to live identity verification; Bangumi is
        // unaffected (per-platform gate, v12).
        write_token("refresh-2");
        let snapshot = super::capture_settlement_snapshot(&state);
        assert_eq!(
            super::settlement_gate(&intent, &snapshot),
            super::SettlementGate {
                bangumi: true,
                bangumi_verify_identity: false,
                trakt: super::TraktGate::VerifyIdentity,
            }
        );

        // Snapshot immutability: switch every account in live
        // config after capture; snapshot still holds alice.
        {
            let mut cfg = state.config.write().expect("config");
            cfg.trakt.user_name = "bob".into();
            cfg.bangumi.username = "bob-bgm".into();
            cfg.bangumi.access_token = "bgm-tok-2".into();
        }
        assert_eq!(snapshot.cfg.trakt.user_name, "alice");
        assert_eq!(snapshot.cfg.bangumi.access_token, "bgm-tok-1");
        // A fresh snapshot sees bob and mismatches the intent.
        let snapshot = super::capture_settlement_snapshot(&state);
        assert_eq!(
            super::settlement_gate(&intent, &snapshot),
            super::SettlementGate {
                bangumi: false,
                bangumi_verify_identity: false,
                trakt: super::TraktGate::Drop,
            }
        );

        // Bangumi-only change drops Bangumi, Trakt still settles.
        {
            let mut cfg = state.config.write().expect("config");
            cfg.trakt.user_name = "alice".into();
            cfg.bangumi.username = "alice-bgm".into();
            cfg.bangumi.access_token = "bgm-tok-2".into();
        }
        write_token("refresh-1");
        let snapshot = super::capture_settlement_snapshot(&state);
        assert_eq!(
            super::settlement_gate(&intent, &snapshot),
            super::SettlementGate {
                bangumi: false,
                bangumi_verify_identity: false,
                trakt: super::TraktGate::Allow,
            }
        );
    }

    /// Local deviation (v12): a real pre-v11 intent file (old
    /// fingerprint formula bytes, no config_fingerprint /
    /// watched_at / per-platform fields) survives upgrade: the
    /// legacy fingerprint matches, Bangumi settles subject to
    /// the /me identity check (v13), Trakt goes through live
    /// identity verification, and watched_at is
    /// derived from enqueued_at. The fingerprint below is
    /// sha256("bangumi=user:alice-bgm\ntrakt=user:alice"), the
    /// exact v10 formula output for this config.
    #[test]
    fn settlement_legacy_v10_intent_fixture_survives_upgrade() {
        let (state, _dir) = test_state();
        {
            let mut cfg = state.config.write().expect("config");
            cfg.trakt.user_name = "alice".into();
            cfg.trakt.client_id = "client-1".into();
            cfg.bangumi.username = "alice-bgm".into();
            cfg.bangumi.access_token = "bgm-tok-1".into();
        }
        let legacy_json = r#"[{
            "id": "legacy-intent-1",
            "session_id": 99,
            "enqueued_at": 1700000000,
            "account_fingerprint":
                "5fd30092fa742e7a0316aed4f466ee3472b31732120ca497c1e207d077486f08",
            "entries": []
        }]"#;
        let intents: Vec<super::SettlementIntent> =
            serde_json::from_str(legacy_json).expect("legacy JSON loads");
        let intent = intents.first().expect("one legacy intent");
        assert!(intent.config_fingerprint.is_empty());
        assert_eq!(intent.watched_at(), "2023-11-14T22:13:20.000Z");
        let snapshot = super::capture_settlement_snapshot(&state);
        assert_eq!(
            super::settlement_gate(intent, &snapshot),
            super::SettlementGate {
                bangumi: true,
                // v13: legacy formula bound the username, not the
                // token, so Bangumi identity is verified against
                // the /me username at sync time.
                bangumi_verify_identity: true,
                trakt: super::TraktGate::VerifyIdentity,
            }
        );
        // Token swapped to another account (username untouched):
        // the legacy fingerprint still matches, so the gate must
        // keep demanding the /me identity check.
        {
            let mut cfg = state.config.write().expect("config");
            cfg.bangumi.access_token = "bgm-tok-other-account".into();
        }
        let snapshot = super::capture_settlement_snapshot(&state);
        assert!(
            super::settlement_gate(intent, &snapshot).bangumi_verify_identity
        );
        // Account actually changed since enqueue: legacy gate
        // still drops both platforms.
        {
            let mut cfg = state.config.write().expect("config");
            cfg.bangumi.username = "mallory".into();
        }
        let snapshot = super::capture_settlement_snapshot(&state);
        assert!(super::settlement_gate(intent, &snapshot).all_dropped());
    }

    /// Local deviation (v12): an intent whose on-disk removal
    /// failed is suppressed in-process — drain replay must not
    /// immediately re-enqueue it in a loop.
    #[tokio::test]
    async fn settlement_remove_failure_suppresses_replay() {
        let (state, _dir) = test_state();
        write_saved_server(&state);
        save_test_session(&state, 77);
        let intent = intent_test_intent(&state, 77);
        assert!(super::persist_settlement_intent(&state, &intent));
        // Real remove-failure path (v13): the save inside
        // remove_settlement_intent fails, which must insert the
        // id into the suppression set itself.
        super::FAIL_NEXT_INTENT_SAVE.with(|f| f.set(true));
        assert!(!super::remove_settlement_intent(&state, &intent.id));
        assert!(
            super::intent_replay_suppressed(&intent.id),
            "failed removal must suppress replay in-process"
        );
        super::replay_pending_settlements(state.clone());
        tokio::time::sleep(Duration::from_millis(100)).await;
        // Still on disk, session untouched: not re-enqueued.
        assert_eq!(super::load_settlement_intents(&state).len(), 1);
        assert!(session_present(&state, 77));
        super::suppressed_intent_ids()
            .lock()
            .expect("suppressed lock")
            .remove(&intent.id);
    }

    /// Local deviation (v11): watched_at is fixed at enqueue,
    /// persisted in the intent, and derived from enqueued_at for
    /// pre-v11 intents — replay therefore reuses the identical
    /// timestamp Trakt dedupes on.
    #[test]
    fn settlement_watched_at_fixed_and_legacy_derived() {
        assert_eq!(
            super::rfc3339_utc(1_700_000_000),
            "2023-11-14T22:13:20.000Z"
        );
        assert_eq!(super::rfc3339_utc(0), "1970-01-01T00:00:00.000Z");
        let (state, _dir) = test_state();
        let intent = intent_test_intent(&state, 76);
        assert_eq!(intent.watched_at(), "2023-11-14T22:13:20.000Z");
        // Legacy JSON without watched_at/config_fingerprint loads
        // and derives the same timestamp.
        let mut value =
            serde_json::to_value(&intent).expect("serialize intent");
        let obj = value.as_object_mut().expect("intent object");
        obj.remove("watched_at");
        obj.remove("config_fingerprint");
        let loaded: super::SettlementIntent =
            serde_json::from_value(value).expect("legacy intent loads");
        assert_eq!(loaded.watched_at(), intent.watched_at());
        assert!(loaded.config_fingerprint.is_empty());
    }

    /// Early return (poisoned config) decrements `active_players`
    /// exactly once — no double-decrement from the settlement path.
    #[tokio::test]
    async fn early_return_decrements_active_players_once() {
        let (state, _dir) = test_state();
        let poison_state = state.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poison_state.config.write().expect("config write");
            panic!("poison config lock");
        })
        .join();
        state.active_players.store(1, Ordering::Release);
        super::run_player_chain(
            state.clone(),
            PlaybackData::default(),
            super::PendingPlaylist::Ready(Vec::new()),
            61,
            PlayMetrics::new(61),
        )
        .await;
        assert_eq!(state.active_players.load(Ordering::Acquire), 0);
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
        assert!(super::genres_match(&[], ""));
        // Local deviation (P1-3): missing genre data is unknown, not
        // a pass — a non-empty pattern rejects empty genres so the
        // gate falls through to TMDB (or skips) instead of letting
        // unjudged items into title search.
        assert!(!super::genres_match(&[], "动画|anime"));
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
        .expect("lookup should succeed")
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
        let items = super::build_backfill_episode_items(&show_ids, 1, &refs);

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
        let entries =
            super::build_backfill_episode_items(&show_ids, 1, &[&ep25]);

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
        let entries =
            super::build_backfill_episode_items(&show_ids, 1, &[&ep24, &ep25]);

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
                .expect("lookup should succeed")
                .and_then(|i| i.tvdb),
            Some(111)
        );
        assert_eq!(
            super::fetch_series_trakt_ids_cached(&state, &data_b, &mut cache)
                .await
                .expect("lookup should succeed")
                .and_then(|i| i.tvdb),
            Some(222)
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
        let empty: std::collections::HashSet<i64> =
            std::collections::HashSet::new();

        // history_follow = true: picks earliest remaining episode (1).
        assert_eq!(
            super::next_phase2_anchor(
                &pending,
                true,
                &completed,
                &[&empty],
                None
            ),
            Some(1)
        );

        // history_follow = false: picks E12 (completed in this session) while
        // leaving E01..E11 in `pending` so E12's collection can backfill them.
        assert_eq!(
            super::next_phase2_anchor(
                &pending,
                false,
                &completed,
                &[&empty],
                None
            ),
            Some(12)
        );

        // After E12's collection (E05..E12) is consumed, only untouched earlier
        // collection episodes (E01..E04) remain → stops when history_follow=false.
        for i in 5..=12 {
            pending.remove(&i);
        }
        assert_eq!(
            super::next_phase2_anchor(
                &pending,
                false,
                &completed,
                &[&empty],
                None
            ),
            None
        );
        assert_eq!(
            super::next_phase2_anchor(
                &pending,
                true,
                &completed,
                &[&empty],
                None
            ),
            Some(1)
        );

        // Empty season_completed with history_follow = false: never opens Phase 2.
        assert_eq!(
            super::next_phase2_anchor(&pending, false, &empty, &[&empty], None),
            None
        );

        // Excluded (failed-subject matched) indices are never
        // chosen but stay in pending for another subject to claim;
        // all-excluded yields no anchor.
        let excluded: std::collections::HashSet<i64> =
            [1, 2].into_iter().collect();
        assert_eq!(
            super::next_phase2_anchor(
                &pending,
                true,
                &completed,
                &[&excluded],
                None
            ),
            Some(3)
        );
        let all_excluded: std::collections::HashSet<i64> =
            pending.keys().copied().collect();
        assert_eq!(
            super::next_phase2_anchor(
                &pending,
                true,
                &completed,
                &[&all_excluded],
                None
            ),
            None
        );
        assert_eq!(pending.len(), 4, "exclusion must not remove pending");

        // Probe cursor resumes after the last probed index and
        // wraps to the oldest eligible.
        assert_eq!(
            super::next_phase2_anchor(
                &pending,
                true,
                &completed,
                &[&empty],
                Some(2)
            ),
            Some(3)
        );
        assert_eq!(
            super::next_phase2_anchor(
                &pending,
                true,
                &completed,
                &[&empty],
                Some(4)
            ),
            Some(1)
        );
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
    fn tail_watch_arms_only_before_roster_tail() {
        let eps: Vec<PlaybackData> = (10..=12)
            .map(|i| {
                let mut ep = make_ep(&format!("id-{i}"), i);
                ep.series_id = "s100".into();
                ep.season_id = "s200".into();
                ep.series_name = "Show".into();
                ep.season_number = Some(1);
                ep
            })
            .collect();
        let first = eps.first().expect("first");
        let last = eps.last().expect("last");
        // Start before tail, window reaches roster end: armed.
        let watch = super::tail_watch_target(first, &eps, &eps).expect("armed");
        assert_eq!(watch.beyond_index, 12);
        assert_eq!(watch.tail_titles, vec!["Ep 12".to_owned()]);
        assert_eq!(watch.series_name, "Show");
        // Start at tail: new episode would already be in
        // the playlist, never armed. (Full window, so
        // this exercises start_index >= beyond_index,
        // not the short-window branch.)
        assert!(super::tail_watch_target(last, &eps, &eps).is_none());
        // Multi-version tail rows share the tail index:
        // starting on either version is starting at the
        // tail; starting before arms with both titles.
        let mut multi = eps.clone();
        let mut alt = last.clone();
        alt.item_id = "id-12b".into();
        alt.media_title = "Ep 12 alt".into();
        multi.push(alt);
        let alt = multi.last().expect("alt");
        assert!(super::tail_watch_target(alt, &multi, &multi).is_none());
        let watch =
            super::tail_watch_target(first, &multi, &multi).expect("armed");
        assert_eq!(
            watch.tail_titles,
            vec!["Ep 12".to_owned(), "Ep 12 alt".to_owned()]
        );
        // Tail row without IndexNumber: the max index
        // belongs to an earlier row, so arming would
        // report the in-playlist tail itself as new.
        let mut no_tail_index = eps.clone();
        no_tail_index.last_mut().expect("last").index = None;
        assert!(
            super::tail_watch_target(first, &no_tail_index, &no_tail_index)
                .is_none()
        );
        // Window truncated by playlist limit: episodes past
        // it are known, not new; never armed.
        let truncated = eps.get(..2).expect("window");
        assert!(super::tail_watch_target(first, &eps, truncated).is_none());
        // Playing payload without SeasonId (userscript
        // shape): backfilled from the roster and armed.
        let mut no_season = first.clone();
        no_season.season_id.clear();
        let watch =
            super::tail_watch_target(&no_season, &eps, &eps).expect("armed");
        assert_eq!(watch.season_id, "s200");
        // No season identity anywhere: no roster check
        // possible, never armed.
        let bare: Vec<PlaybackData> = eps
            .iter()
            .map(|e| PlaybackData {
                season_id: String::new(),
                ..e.clone()
            })
            .collect();
        assert!(super::tail_watch_target(&no_season, &bare, &bare).is_none());
    }

    #[tokio::test]
    async fn tail_notify_held_until_player_exit() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        // Already exited (check finished after a quick
        // exit): delivery proceeds immediately.
        let done = Arc::new(AtomicBool::new(true));
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            super::wait_for_player_exit(&done),
        )
        .await
        .expect("already-exited must not block");

        // Still playing: held until the exit flag flips.
        let done = Arc::new(AtomicBool::new(false));
        let waiter = {
            let done = Arc::clone(&done);
            tokio::spawn(async move {
                super::wait_for_player_exit(&done).await;
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!waiter.is_finished(), "must hold while playing");
        done.store(true, Ordering::Release);
        tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
            .await
            .expect("released on exit")
            .expect("waiter task");
    }

    #[test]
    fn tail_done_guard_sets_done_on_drop() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let done = Arc::new(AtomicBool::new(false));
        let guard = super::TailDoneGuard(Arc::clone(&done));
        assert!(!done.load(Ordering::Acquire));
        drop(guard);
        assert!(done.load(Ordering::Acquire));
    }

    #[test]
    fn temp_playlist_names_are_unpredictable_and_cleaned_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        // A symlink pre-placed at the old predictable session-id
        // name must not be followed or touched.
        let target = dir.path().join("victim.txt");
        std::fs::write(&target, "victim").unwrap();
        let predictable = dir.path().join("etlp_playlist_0_init.m3u8");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &predictable).unwrap();

        let first =
            super::write_temp_playlist_in(dir.path(), "#EXTM3U\nfirst\n")
                .unwrap();
        let second =
            super::write_temp_playlist_in(dir.path(), "#EXTM3U\nsecond\n")
                .unwrap();
        assert_ne!(&*first, &*second, "random names must differ");
        for (path, content) in
            [(&first, "#EXTM3U\nfirst\n"), (&second, "#EXTM3U\nsecond\n")]
        {
            assert_ne!(&**path, predictable.as_path());
            assert_eq!(path.extension().and_then(|e| e.to_str()), Some("m3u8"));
            assert_eq!(std::fs::read_to_string(&**path).unwrap(), content);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode =
                    std::fs::metadata(&**path).unwrap().permissions().mode()
                        & 0o777;
                assert_eq!(mode, 0o600, "playlist may carry stream URLs");
            }
        }
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "victim");

        let first_path = first.to_path_buf();
        drop(first);
        assert!(!first_path.exists(), "dropping the TempPath cleans up");
        assert!(second.exists(), "sibling playlist stays alive");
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

    #[tokio::test]
    async fn build_emby_playlist_version_prefer_end_to_end_both_shapes()
    -> Result<(), Box<dyn std::error::Error>> {
        // Local-selector payload (versionHandPicked in extraData)
        // through build_emby_playlist, caller roster path (no
        // network): default start re-applies version_prefer per
        // episode, hand-picked start is followed — in both the
        // legacy one-item-per-version shape and the collapsed
        // AlternateMediaSources shape.
        let (state, _dir) = test_state();
        let parse_cfg = etlp_media_server::EmbyParseConfig {
            version_prefer: vec!["VersionA".into(), "VersionB".into()],
            version_prefer_for_playlist: true,
            ..etlp_media_server::EmbyParseConfig::default()
        };
        let legacy_ep = |id: &str, idx: i64, label: &str| {
            serde_json::json!({
                "Id": id, "Name": format!("Ep {idx}"),
                "IndexNumber": idx, "ParentIndexNumber": 1,
                "Path": format!("/media/Show S01E0{idx} {label}.mkv"),
                "RunTimeTicks": 12_000_000_000_i64,
                "MediaSources": [{
                    "Id": format!("src_{id}"), "ItemId": id,
                    "Name": label,
                    "Path": format!("/media/Show S01E0{idx} {label}.mkv"),
                    "Container": "mkv", "MediaStreams": []
                }]
            })
        };
        let alt_ep = |id: &str, idx: i64, versions: &[(&str, &str)]| {
            serde_json::json!({
                "Id": id, "Name": format!("Ep {idx}"),
                "IndexNumber": idx, "ParentIndexNumber": 1,
                "Path": format!("/media/Show S01E0{idx}.strm"),
                "RunTimeTicks": 12_000_000_000_i64,
                "MediaSources": versions.iter().map(|(item, label)| {
                    serde_json::json!({
                        "Id": format!("src_{item}"), "ItemId": item,
                        "Name": label,
                        "Path": format!(
                            "/media/Show S01E0{idx} {label}.mkv"),
                        "Container": "mkv", "MediaStreams": []
                    })
                }).collect::<Vec<_>>()
            })
        };
        let run = |episodes: serde_json::Value,
                   item_id: &'static str,
                   source_id: &'static str,
                   file_path: &'static str,
                   hand_picked: bool| {
            let state = state.clone();
            let parse_cfg = parse_cfg.clone();
            async move {
                let data = PlaybackData {
                    server: Server::Emby,
                    scheme: "http".into(),
                    netloc: "127.0.0.1:9".into(),
                    api_key: "k".into(),
                    user_id: "u1".into(),
                    item_id: item_id.into(),
                    media_source_id: source_id.into(),
                    file_path: file_path.into(),
                    ..PlaybackData::default()
                };
                let received: etlp_media_server::ReceivedData =
                    serde_json::from_value(serde_json::json!({
                        "playbackUrl":
                            "http://127.0.0.1:9/emby/Items/x/PlaybackInfo",
                        "ApiClient": {
                            "_serverAddress": "http://127.0.0.1:9",
                            "_serverVersion": "4.9.5.0"
                        },
                        "extraData": {
                            "mainEpInfo": {
                                "SeriesId": "show1",
                                "SeasonId": "season1",
                                "IndexNumber": 1
                            },
                            "episodesInfo": episodes,
                            "gmInfo": {"scriptHandler": "localBrowser"},
                            "versionHandPicked": hand_picked
                        }
                    }))
                    .expect("received payload");
                let list = super::build_emby_playlist(
                    &state, &received, &data, &parse_cfg,
                )
                .await
                .expect("playlist");
                list.iter().map(|e| e.item_id.clone()).collect::<Vec<_>>()
            }
        };

        // Legacy, default: E1 only B -> E2 plays preferred A.
        let ids = run(
            serde_json::json!([
                legacy_ep("e1_b", 1, "VersionB"),
                legacy_ep("e2_b", 2, "VersionB"),
                legacy_ep("e2_a", 2, "VersionA"),
            ]),
            "e1_b",
            "src_e1_b",
            "/media/Show S01E01 VersionB.mkv",
            false,
        )
        .await;
        assert_eq!(ids, vec!["e1_b", "e2_a"]);
        // Legacy, hand-picked B -> E2 follows B.
        let ids = run(
            serde_json::json!([
                legacy_ep("e1_a", 1, "VersionA"),
                legacy_ep("e1_b", 1, "VersionB"),
                legacy_ep("e2_b", 2, "VersionB"),
                legacy_ep("e2_a", 2, "VersionA"),
            ]),
            "e1_b",
            "src_e1_b",
            "/media/Show S01E01 VersionB.mkv",
            true,
        )
        .await;
        assert_eq!(ids, vec!["e1_b", "e2_b"]);
        // Alternate, default: E1 only B -> E2 plays preferred A.
        let ids =
            run(
                serde_json::json!([
                    alt_ep("ep1", 1, &[("e1_b", "VersionB")]),
                    alt_ep(
                        "ep2",
                        2,
                        &[("e2_b", "VersionB"), ("e2_a", "VersionA")],
                    ),
                ]),
                "ep1",
                "src_e1_b",
                "/media/Show S01E01 VersionB.mkv",
                false,
            )
            .await;
        assert_eq!(ids, vec!["e1_b", "e2_a"]);
        // Alternate, hand-picked B -> E2 follows B.
        let ids =
            run(
                serde_json::json!([
                    alt_ep(
                        "ep1",
                        1,
                        &[("e1_a", "VersionA"), ("e1_b", "VersionB")],
                    ),
                    alt_ep(
                        "ep2",
                        2,
                        &[("e2_b", "VersionB"), ("e2_a", "VersionA")],
                    ),
                ]),
                "ep1",
                "src_e1_b",
                "/media/Show S01E01 VersionB.mkv",
                true,
            )
            .await;
        assert_eq!(ids, vec!["e1_b", "e2_b"]);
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
                            r#"{"original_name":"","first_air_date":"2024-05-01","genres":[]}"#.to_owned(),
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

    #[tokio::test]
    async fn resolve_bangumi_subject_propagates_transient_err_without_date_retry()
     {
        let Ok((base_url, search_calls)) = spawn_mock_http_server(
            500,
            r#"{"title":"Internal Error"}"#,
            "2024-05-01",
        )
        .await
        else {
            return;
        };
        let proxy = etlp_sync::SyncProxy::new(None, None, false);
        let Ok(api) = etlp_sync::BangumiApi::new(
            "u",
            "t",
            false,
            &base_url,
            etlp_sync::new_bgm_read_cache(),
            proxy.clone(),
        ) else {
            return;
        };
        let Ok(tmdb) = etlp_sync::TmdbClient::new("k", &base_url, proxy) else {
            return;
        };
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
        let mut diag = crate::sync_notify::BangumiSyncDiagnostic::default();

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
            &mut diag,
        )
        .await;

        assert!(res.is_err());
        assert_eq!(search_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        // The TMDB id known before the failing search is captured for the
        // failure diagnostic.
        assert_eq!(diag.tmdb_id.as_deref(), Some("12345"));
        assert!(!diag.subject_map_hit);
    }

    #[tokio::test]
    async fn resolve_bangumi_subject_returns_ok_none_on_empty_search() {
        let Ok((base_url, search_calls)) = spawn_mock_http_server(
            200,
            r#"{"total":0,"data":[]}"#,
            "2024-05-01",
        )
        .await
        else {
            return;
        };
        let proxy = etlp_sync::SyncProxy::new(None, None, false);
        let Ok(api) = etlp_sync::BangumiApi::new(
            "u",
            "t",
            false,
            &base_url,
            etlp_sync::new_bgm_read_cache(),
            proxy.clone(),
        ) else {
            return;
        };
        let Ok(tmdb) = etlp_sync::TmdbClient::new("k", &base_url, proxy) else {
            return;
        };
        let mut data = PlaybackData {
            item_type: "Episode".into(),
            series_name: "MissingSeries".into(),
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

        let mut diag = crate::sync_notify::BangumiSyncDiagnostic::default();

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
            &mut diag,
        )
        .await;

        assert!(matches!(
            res,
            Ok(super::ResolveBangumiOutcome::Unmatched { degraded: false })
        ));
        assert_eq!(diag.tmdb_id.as_deref(), Some("12345"));
        // Stage 1/2/3 all ran and returned empty cleanly (3 calls; alternate
        // date retry hits scrape_cache with the same search floor window).
        assert_eq!(search_calls.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn resolve_bangumi_subject_subject_cache_is_scoped_by_server() {
        let Ok((base_url, search_calls)) = spawn_mock_http_server(
            200,
            r#"{"total":0,"data":[]}"#,
            "2024-05-01",
        )
        .await
        else {
            return;
        };
        let proxy = etlp_sync::SyncProxy::new(None, None, false);
        let Ok(api) = etlp_sync::BangumiApi::new(
            "u",
            "t",
            false,
            &base_url,
            etlp_sync::new_bgm_read_cache(),
            proxy.clone(),
        ) else {
            return;
        };
        let Ok(tmdb) = etlp_sync::TmdbClient::new("k", &base_url, proxy) else {
            return;
        };

        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("bgm_subjects.json");
        let mut cache = etlp_sync::SubjectCache::default();
        // Local deviation: the persisted key carries the full
        // media-server identity, stricter than upstream's
        // netloc-only key.
        cache
            .insert_scoped(
                "emby",
                "",
                "SERVER-A.TEST",
                "",
                "42",
                1,
                1,
                777,
                &cache_path,
            )
            .unwrap();

        let mut data = PlaybackData {
            item_type: "Episode".into(),
            netloc: "SERVER-A.TEST".into(),
            series_name: "TestSeries".into(),
            series_id: "42".into(),
            season_number: Some(1),
            index: Some(1),
            ..Default::default()
        };
        data.genres.push("Animation".into());
        let mut series_ids = std::collections::BTreeMap::new();
        series_ids.insert("Tmdb".into(), "12345".into());
        let mut scrape_cache = etlp_sync::bangumi_web::ScrapeCache::default();
        let mut diag = crate::sync_notify::BangumiSyncDiagnostic::default();

        let hit = super::resolve_bangumi_subject(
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
            &mut diag,
        )
        .await;
        assert!(matches!(
            hit,
            Ok(super::ResolveBangumiOutcome::Matched(
                super::BangumiTarget {
                    subject_id: 777,
                    ..
                }
            ))
        ));
        assert_eq!(search_calls.load(std::sync::atomic::Ordering::SeqCst), 0);

        // The same series_id on a different server must not reuse server A's
        // cached subject.
        data.netloc = "server-b.test".into();
        let miss = super::resolve_bangumi_subject(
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
            &mut diag,
        )
        .await;
        assert!(matches!(
            miss,
            Ok(super::ResolveBangumiOutcome::Unmatched { .. })
        ));
        assert!(search_calls.load(std::sync::atomic::Ordering::SeqCst) > 0);
    }

    #[test]
    fn collect_all_not_found_indices_maps_movies_shows_and_unattributed() {
        let items = vec![
            etlp_sync::TraktHistoryItem {
                kind: etlp_sync::TraktItemKind::Movie,
                ids: etlp_sync::TraktIds {
                    tmdb: Some(111),
                    ..Default::default()
                },
                episode: None,
                watched_at: None,
            },
            etlp_sync::TraktHistoryItem {
                kind: etlp_sync::TraktItemKind::Episode,
                ids: etlp_sync::TraktIds {
                    tmdb: Some(222),
                    ..Default::default()
                },
                episode: Some(etlp_sync::TraktEpisode {
                    season: 1,
                    number: 3,
                }),
                watched_at: None,
            },
            etlp_sync::TraktHistoryItem {
                kind: etlp_sync::TraktItemKind::Episode,
                ids: etlp_sync::TraktIds {
                    tmdb: Some(222),
                    ..Default::default()
                },
                episode: Some(etlp_sync::TraktEpisode {
                    season: 1,
                    number: 4,
                }),
                watched_at: None,
            },
        ];
        let resp = serde_json::json!({
            "not_found": {
                "movies": [{ "ids": { "tmdb": 111 } }],
                "shows": [{
                    "ids": { "tmdb": 222 },
                    "seasons": [{ "number": 1, "episodes": [{ "number": 4 }] }]
                }],
                "episodes": [{ "ids": { "tvdb": 999 } }]
            }
        });
        let (matched, unattributed) =
            super::collect_all_not_found_indices(&items, &resp);
        assert!(matched.contains(&0));
        assert!(!matched.contains(&1));
        assert!(matched.contains(&2));
        assert!(unattributed);
    }

    #[test]
    fn collect_all_not_found_episodes_ignores_show_plus_episode_items() {
        let items = vec![
            // Episode-id item (episode: None) with tvdb=42.
            etlp_sync::TraktHistoryItem {
                kind: etlp_sync::TraktItemKind::Episode,
                ids: etlp_sync::TraktIds {
                    tvdb: Some(42),
                    ..Default::default()
                },
                episode: None,
                watched_at: None,
            },
            // Show+episode item (episode: Some) whose show also has tvdb=42.
            etlp_sync::TraktHistoryItem {
                kind: etlp_sync::TraktItemKind::Episode,
                ids: etlp_sync::TraktIds {
                    tvdb: Some(42),
                    ..Default::default()
                },
                episode: Some(etlp_sync::TraktEpisode {
                    season: 1,
                    number: 1,
                }),
                watched_at: None,
            },
        ];
        let resp = serde_json::json!({
            "not_found": {
                "episodes": [{ "ids": { "tvdb": 42 } }]
            }
        });
        let (matched, unattributed) =
            super::collect_all_not_found_indices(&items, &resp);
        assert!(matched.contains(&0));
        assert!(!matched.contains(&1));
        assert!(!unattributed);
    }

    #[tokio::test]
    async fn history_fallback_success_not_polluted_by_attributed_movie_not_found()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        // Primary batch: Ep A (idx 0) in not_found.episodes + Movie B (idx 1) in not_found.movies.
        Mock::given(method("POST"))
            .and(path("/sync/history"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "episodes": [{ "ids": { "tvdb": 1001 } }],
                "movies": [{ "ids": { "tmdb": 2002 } }]
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                serde_json::json!({
                    "added": { "movies": 0, "episodes": 0 },
                    "not_found": {
                        "movies": [{ "ids": { "tmdb": 2002 } }],
                        "shows": [],
                        "episodes": [{ "ids": { "tvdb": 1001 } }]
                    }
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        // Fallback batch: Ep A succeeds via show ids + S1E5.
        Mock::given(method("POST"))
            .and(path("/sync/history"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "shows": [{
                    "ids": { "tvdb": 9001 },
                    "seasons": [{ "number": 1, "episodes": [{ "number": 5 }] }]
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

        let ep_data = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: "emby.test".into(),
            series_id: "99".into(),
            season_number: Some(1),
            index: Some(5),
            item_type: "Episode".into(),
            media_title: "Show S1E5".into(),
            ..PlaybackData::default()
        };
        let movie_data = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: "emby.test".into(),
            item_type: "Movie".into(),
            media_title: "Missing Movie".into(),
            ..PlaybackData::default()
        };
        let queued = vec![
            (
                &ep_data,
                etlp_sync::TraktHistoryItem {
                    kind: etlp_sync::TraktItemKind::Episode,
                    ids: etlp_sync::TraktIds {
                        tvdb: Some(1001),
                        ..Default::default()
                    },
                    episode: None,
                    watched_at: None,
                },
            ),
            (
                &movie_data,
                etlp_sync::TraktHistoryItem {
                    kind: etlp_sync::TraktItemKind::Movie,
                    ids: etlp_sync::TraktIds {
                        tmdb: Some(2002),
                        ..Default::default()
                    },
                    episode: None,
                    watched_at: None,
                },
            ),
        ];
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
                tvdb: Some(9001),
                ..Default::default()
            }),
        );

        let outcome = super::add_history_with_fallback_tracked(
            &state, &api, &queued, &mut cache,
        )
        .await;
        assert!(outcome.primary_err.is_none());
        assert!(outcome.retry_errors.is_empty());
        assert!(!outcome.had_global_unmatched);
        assert!(outcome.succeeded_indices.contains(&0));
        assert!(!outcome.unmatched_indices.contains(&0));
        assert!(outcome.unmatched_indices.contains(&1));
        assert!(!outcome.succeeded_indices.contains(&1));
        Ok(())
    }

    #[tokio::test]
    async fn history_retry_error_is_scoped_to_fallback_indices_only()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        // Primary batch: Movie A (idx 0) not_found.movies + Ep B (idx 1) not_found.episodes.
        Mock::given(method("POST"))
            .and(path("/sync/history"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "movies": [{ "ids": { "tmdb": 3001 } }],
                "episodes": [{ "ids": { "tvdb": 3002 } }]
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                serde_json::json!({
                    "added": { "movies": 0, "episodes": 0 },
                    "not_found": {
                        "movies": [{ "ids": { "tmdb": 3001 } }],
                        "shows": [],
                        "episodes": [{ "ids": { "tvdb": 3002 } }]
                    }
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        // Fallback batch for Ep B fails with 400 (non-retriable HTTP error).
        Mock::given(method("POST"))
            .and(path("/sync/history"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "shows": [{
                    "ids": { "tvdb": 9002 },
                    "seasons": [{ "number": 2, "episodes": [{ "number": 3 }] }]
                }]
            })))
            .respond_with(ResponseTemplate::new(400))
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

        let movie_data = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: "emby.test".into(),
            item_type: "Movie".into(),
            media_title: "Missing Movie".into(),
            ..PlaybackData::default()
        };
        let ep_data = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: "emby.test".into(),
            series_id: "88".into(),
            season_number: Some(2),
            index: Some(3),
            item_type: "Episode".into(),
            media_title: "Show S2E3".into(),
            ..PlaybackData::default()
        };
        let queued = vec![
            (
                &movie_data,
                etlp_sync::TraktHistoryItem {
                    kind: etlp_sync::TraktItemKind::Movie,
                    ids: etlp_sync::TraktIds {
                        tmdb: Some(3001),
                        ..Default::default()
                    },
                    episode: None,
                    watched_at: None,
                },
            ),
            (
                &ep_data,
                etlp_sync::TraktHistoryItem {
                    kind: etlp_sync::TraktItemKind::Episode,
                    ids: etlp_sync::TraktIds {
                        tvdb: Some(3002),
                        ..Default::default()
                    },
                    episode: None,
                    watched_at: None,
                },
            ),
        ];
        let mut cache = super::ShowIdsCache::new();
        cache.insert(
            (
                "emby".into(),
                "http".into(),
                "emby.test".into(),
                "".into(),
                "88".into(),
            ),
            Some(etlp_sync::TraktIds {
                tvdb: Some(9002),
                ..Default::default()
            }),
        );

        let outcome = super::add_history_with_fallback_tracked(
            &state, &api, &queued, &mut cache,
        )
        .await;
        assert!(outcome.primary_err.is_none());
        assert!(!outcome.had_global_unmatched);
        assert!(outcome.succeeded_indices.is_empty());
        // Movie A (idx 0): unmatched only, no retry_error bleed-over.
        assert!(outcome.unmatched_indices.contains(&0));
        assert!(!outcome.retry_errors.contains_key(&0));
        // Ep B (idx 1): has retry_error attributed specifically to idx 1.
        assert!(outcome.retry_errors.contains_key(&1));
        Ok(())
    }

    #[test]
    fn outcome_marks_unmatched_never_flags_succeeded_items() {
        let mut outcome = super::HistoryBatchOutcome {
            had_global_unmatched: true,
            ..Default::default()
        };
        outcome.succeeded_indices.insert(0);
        outcome.unmatched_indices.insert(1);
        assert!(!super::outcome_marks_unmatched(&outcome, 0));
        assert!(super::outcome_marks_unmatched(&outcome, 1));
        // Without the global flag, only explicitly unmatched indices count.
        outcome.had_global_unmatched = false;
        assert!(!super::outcome_marks_unmatched(&outcome, 2));
        assert!(super::outcome_marks_unmatched(&outcome, 1));
    }

    #[tokio::test]
    async fn history_successful_fallback_not_polluted_by_unattributed_items()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        // Primary batch: Ep A (tvdb 4001) not_found; Movie B is neither added
        // nor listed in not_found (unverifiable), so had_global_unmatched is
        // set while Ep A's fallback later succeeds.
        Mock::given(method("POST"))
            .and(path("/sync/history"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "movies": [{ "ids": { "tmdb": 4002 } }],
                "episodes": [{ "ids": { "tvdb": 4001 } }]
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                serde_json::json!({
                    "added": { "movies": 0, "episodes": 0 },
                    "not_found": {
                        "movies": [],
                        "shows": [],
                        "episodes": [{ "ids": { "tvdb": 4001 } }]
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
                    "ids": { "tvdb": 9401 },
                    "seasons": [{ "number": 1, "episodes": [{ "number": 1 }] }]
                }]
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                serde_json::json!({
                    "added": { "movies": 0, "episodes": 1 },
                    "not_found": {
                        "movies": [],
                        "shows": [],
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

        let ep_data = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: "emby.test".into(),
            series_id: "91".into(),
            season_number: Some(1),
            index: Some(1),
            item_type: "Episode".into(),
            media_title: "Show S1E1".into(),
            ..PlaybackData::default()
        };
        let movie_data = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: "emby.test".into(),
            item_type: "Movie".into(),
            media_title: "Unverifiable Movie".into(),
            ..PlaybackData::default()
        };
        let queued = vec![
            (
                &ep_data,
                etlp_sync::TraktHistoryItem {
                    kind: etlp_sync::TraktItemKind::Episode,
                    ids: etlp_sync::TraktIds {
                        tvdb: Some(4001),
                        ..Default::default()
                    },
                    episode: None,
                    watched_at: None,
                },
            ),
            (
                &movie_data,
                etlp_sync::TraktHistoryItem {
                    kind: etlp_sync::TraktItemKind::Movie,
                    ids: etlp_sync::TraktIds {
                        tmdb: Some(4002),
                        ..Default::default()
                    },
                    episode: None,
                    watched_at: None,
                },
            ),
        ];
        let mut cache = super::ShowIdsCache::new();
        cache.insert(
            (
                "emby".into(),
                "http".into(),
                "emby.test".into(),
                "".into(),
                "91".into(),
            ),
            Some(etlp_sync::TraktIds {
                tvdb: Some(9401),
                ..Default::default()
            }),
        );

        let outcome = super::add_history_with_fallback_tracked(
            &state, &api, &queued, &mut cache,
        )
        .await;
        assert!(outcome.primary_err.is_none());
        assert!(outcome.had_global_unmatched);
        assert!(outcome.succeeded_indices.contains(&0));
        assert!(!outcome.unmatched_indices.contains(&0));
        assert!(outcome.unmatched_indices.contains(&1));
        assert!(!outcome.succeeded_indices.contains(&1));
        assert!(!super::outcome_marks_unmatched(&outcome, 0));
        assert!(super::outcome_marks_unmatched(&outcome, 1));
        Ok(())
    }

    #[tokio::test]
    async fn shared_show_ids_cache_prevents_repeat_media_server_lookup() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/emby/Users/U/Items/S1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "Id": "S1",
                    "ProviderIds": { "Tvdb": "459627", "Tmdb": "79123" }
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let (state, _dir) = test_state();
        let data = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: server.address().to_string(),
            api_key: "tok".into(),
            user_id: "U".into(),
            series_id: "S1".into(),
            ..PlaybackData::default()
        };

        // Simulate two separate settlement batches (fresh per-sync cache each).
        let mut cache1 = super::ShowIdsCache::new();
        let ids1 =
            super::fetch_series_trakt_ids_cached(&state, &data, &mut cache1)
                .await
                .expect("lookup should succeed")
                .expect("first lookup should resolve series ids");
        let mut cache2 = super::ShowIdsCache::new();
        let ids2 =
            super::fetch_series_trakt_ids_cached(&state, &data, &mut cache2)
                .await
                .expect("lookup should succeed")
                .expect("second lookup should hit shared cache");
        assert_eq!(ids1.tvdb, Some(459627));
        assert_eq!(ids2.tvdb, Some(459627));
        assert_eq!(ids2.tmdb, Some(79123));
    }

    #[tokio::test]
    async fn shared_show_ids_cache_does_not_cache_failed_lookups() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/emby/Users/U/Items/S1"))
            .respond_with(ResponseTemplate::new(404))
            .expect(2)
            .mount(&server)
            .await;

        let (state, _dir) = test_state();
        let data = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: server.address().to_string(),
            api_key: "tok".into(),
            user_id: "U".into(),
            series_id: "S1".into(),
            ..PlaybackData::default()
        };

        // A failed lookup must not be negatively cached across settlements:
        // both attempts must reach the media server so recovery is immediate.
        let mut cache1 = super::ShowIdsCache::new();
        assert_eq!(
            super::fetch_series_trakt_ids_cached(&state, &data, &mut cache1)
                .await
                .err(),
            Some(crate::sync_notify::REASON_MEDIA_SERVER_NOT_FOUND)
        );
        let mut cache2 = super::ShowIdsCache::new();
        assert_eq!(
            super::fetch_series_trakt_ids_cached(&state, &data, &mut cache2)
                .await
                .err(),
            Some(crate::sync_notify::REASON_MEDIA_SERVER_NOT_FOUND)
        );
    }

    #[tokio::test]
    async fn show_ids_cache_memoizes_failed_lookup_per_sync() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/emby/Users/U/Items/S1"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;

        let (state, _dir) = test_state();
        let data = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: server.address().to_string(),
            api_key: "tok".into(),
            user_id: "U".into(),
            series_id: "S1".into(),
            ..PlaybackData::default()
        };

        let mut cache = super::ShowIdsCache::new();
        assert_eq!(
            super::fetch_series_trakt_ids_cached(&state, &data, &mut cache)
                .await
                .err(),
            Some(crate::sync_notify::REASON_MEDIA_SERVER_NOT_FOUND)
        );
        // A second lookup in the same settlement must reuse the memoized
        // failure without hitting the media server again.
        assert_eq!(
            super::fetch_series_trakt_ids_cached(&state, &data, &mut cache)
                .await
                .err(),
            Some(crate::sync_notify::REASON_MEDIA_SERVER_NOT_FOUND)
        );
    }

    #[test]
    fn retain_backfill_skips_episodes_already_queued_as_current() {
        let data = PlaybackData {
            scheme: "http".into(),
            netloc: "emby.test".into(),
            series_id: "S1".into(),
            series_name: "Show".into(),
            season_number: Some(1),
            index: Some(6),
            ..PlaybackData::default()
        };
        let current_item = etlp_sync::TraktHistoryItem {
            kind: etlp_sync::TraktItemKind::Episode,
            ids: etlp_sync::TraktIds::default(),
            episode: None,
            watched_at: None,
        };
        let current_items = vec![(&data, current_item.clone())];
        let mut backfill_items = vec![
            super::BackfillEntry {
                primary: current_item.clone(),
                fallback: None,
            },
            super::BackfillEntry {
                primary: current_item,
                fallback: None,
            },
        ];
        let mut backfill_meta = vec![(&data, 5, None), (&data, 6, None)];

        super::retain_backfill_not_in_current(
            &mut backfill_items,
            &mut backfill_meta,
            &current_items,
        );

        assert_eq!(backfill_items.len(), 1);
        assert_eq!(backfill_meta.len(), 1);
        assert_eq!(backfill_meta.first().map(|m| m.1), Some(5));
    }

    // ── Trakt backfill ordering (local deviation: earlier-check first) ──

    fn backfill_test_data(
        server: &wiremock::MockServer,
        index: i64,
    ) -> PlaybackData {
        PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: server
                .uri()
                .strip_prefix("http://")
                .unwrap_or_default()
                .to_owned(),
            api_key: "tok".into(),
            user_id: "U".into(),
            item_id: format!("ep-{index}"),
            item_type: "Episode".into(),
            series_id: "series-1".into(),
            series_name: "Show".into(),
            media_title: "Show".into(),
            season_number: Some(1),
            index: Some(index),
            ..PlaybackData::default()
        }
    }

    async fn mount_emby_episodes(
        server: &wiremock::MockServer,
        played: &[i64],
        expect: u64,
    ) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let items: Vec<serde_json::Value> = (1..=6)
            .map(|i| {
                serde_json::json!({
                    "Id": format!("ep-{i}"),
                    "IndexNumber": i,
                    "ParentIndexNumber": 1,
                    "ProviderIds": {},
                    "UserData": { "Played": played.contains(&i) },
                })
            })
            .collect();
        Mock::given(method("GET"))
            .and(path("/emby/Shows/series-1/Episodes"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "Items": items })),
            )
            .expect(expect)
            .mount(server)
            .await;
    }

    async fn mount_series_item(
        server: &wiremock::MockServer,
        provider_ids: serde_json::Value,
        expect: u64,
    ) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        Mock::given(method("GET"))
            .and(path("/emby/Users/U/Items/series-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "Id": "series-1",
                    "ProviderIds": provider_ids,
                }),
            ))
            .expect(expect)
            .mount(server)
            .await;
    }

    fn backfill_test_api(
        server: &wiremock::MockServer,
        dir: &tempfile::TempDir,
    ) -> Result<etlp_sync::TraktApi, Box<dyn std::error::Error>> {
        let token_path = dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        Ok(etlp_sync::TraktApi::new(
            "cid",
            "csec",
            "user",
            &token_path,
            server.uri(),
            etlp_sync::SyncProxy::default(),
        )?)
    }

    /// The single Trakt outcome of a report whose current episode synced.
    fn trakt_outcome(
        report: super::SyncBatchReport,
    ) -> crate::sync_notify::SyncOutcome {
        let summary = report.into_summary();
        summary
            .items
            .first()
            .and_then(|item| item.results.first())
            .map(|r| r.outcome.clone())
            .unwrap_or(crate::sync_notify::SyncOutcome::NoOp)
    }

    #[tokio::test]
    async fn backfill_no_earlier_no_show_ids_stays_succeeded_without_id_lookup()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::MockServer;

        let server = MockServer::start().await;
        // Current E3 synced via its own ids; E1/E2 not played on Emby, so
        // there is nothing to backfill. The series item (show ids) must
        // not even be fetched (`expect(0)`), and no Partial is reported.
        mount_emby_episodes(&server, &[3], 1).await;
        mount_series_item(&server, serde_json::json!({}), 0).await;

        let (state, dir) = test_state();
        let api = backfill_test_api(&server, &dir)?;
        let data = backfill_test_data(&server, 3);
        let mut report = super::SyncBatchReport::default();
        report.group_mut(&data).trakt_mut().current_eps.push(3);
        let mut seasons: super::TraktBackfillSeasons =
            std::collections::HashMap::new();
        let mut cache = super::ShowIdsCache::new();
        let mut history_memo: super::TraktShowHistoryMemo =
            std::collections::HashMap::new();
        let mut out = Vec::new();
        let mut out_meta = Vec::new();
        super::backfill_trakt_episodes(
            &state,
            &api,
            &data,
            &mut seasons,
            &mut cache,
            &mut history_memo,
            &mut out,
            &mut out_meta,
            &mut report,
        )
        .await;
        assert!(out.is_empty());
        assert!(matches!(
            trakt_outcome(report),
            crate::sync_notify::SyncOutcome::Succeeded { .. }
        ));
        Ok(())
    }

    #[tokio::test]
    async fn backfill_earlier_without_show_ids_reports_partial_unmatched()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::MockServer;

        let server = MockServer::start().await;
        // E1/E2 played on Emby, current E3 synced, but the series carries
        // no show ids: backfill cannot happen → Partial unmatched.
        mount_emby_episodes(&server, &[1, 2, 3], 1).await;
        mount_series_item(&server, serde_json::json!({}), 1).await;

        let (state, dir) = test_state();
        let api = backfill_test_api(&server, &dir)?;
        let data = backfill_test_data(&server, 3);
        let mut report = super::SyncBatchReport::default();
        report.group_mut(&data).trakt_mut().current_eps.push(3);
        let mut seasons: super::TraktBackfillSeasons =
            std::collections::HashMap::new();
        let mut cache = super::ShowIdsCache::new();
        let mut history_memo: super::TraktShowHistoryMemo =
            std::collections::HashMap::new();
        let mut out = Vec::new();
        let mut out_meta = Vec::new();
        super::backfill_trakt_episodes(
            &state,
            &api,
            &data,
            &mut seasons,
            &mut cache,
            &mut history_memo,
            &mut out,
            &mut out_meta,
            &mut report,
        )
        .await;
        assert!(out.is_empty());
        assert!(matches!(
            trakt_outcome(report),
            crate::sync_notify::SyncOutcome::Partial { reason, .. }
                if reason == crate::sync_notify::REASON_TRAKT_UNMATCHED
        ));
        Ok(())
    }

    #[tokio::test]
    async fn backfill_transient_resolve_reports_classified_not_unmatched()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        mount_emby_episodes(&server, &[1, 2, 3], 1).await;
        mount_series_item(&server, serde_json::json!({ "Tmdb": "123" }), 1)
            .await;
        // Transient Trakt search failure (500 is not retried).
        Mock::given(method("GET"))
            .and(path("/search/tmdb/123"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&server)
            .await;

        let (state, dir) = test_state();
        let api = backfill_test_api(&server, &dir)?;
        let data = backfill_test_data(&server, 3);
        let mut report = super::SyncBatchReport::default();
        report.group_mut(&data).trakt_mut().current_eps.push(3);
        let mut seasons: super::TraktBackfillSeasons =
            std::collections::HashMap::new();
        let mut cache = super::ShowIdsCache::new();
        let mut history_memo: super::TraktShowHistoryMemo =
            std::collections::HashMap::new();
        let mut out = Vec::new();
        let mut out_meta = Vec::new();
        super::backfill_trakt_episodes(
            &state,
            &api,
            &data,
            &mut seasons,
            &mut cache,
            &mut history_memo,
            &mut out,
            &mut out_meta,
            &mut report,
        )
        .await;
        assert!(out.is_empty());
        assert!(matches!(
            trakt_outcome(report),
            crate::sync_notify::SyncOutcome::Partial { reason, .. }
                if reason == "服务端错误"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn backfill_not_found_resolve_reports_unmatched()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        mount_emby_episodes(&server, &[1, 2, 3], 1).await;
        mount_series_item(&server, serde_json::json!({ "Tmdb": "123" }), 1)
            .await;
        Mock::given(method("GET"))
            .and(path("/search/tmdb/123"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
            .expect(1)
            .mount(&server)
            .await;

        let (state, dir) = test_state();
        let api = backfill_test_api(&server, &dir)?;
        let data = backfill_test_data(&server, 3);
        let mut report = super::SyncBatchReport::default();
        report.group_mut(&data).trakt_mut().current_eps.push(3);
        let mut seasons: super::TraktBackfillSeasons =
            std::collections::HashMap::new();
        let mut cache = super::ShowIdsCache::new();
        let mut history_memo: super::TraktShowHistoryMemo =
            std::collections::HashMap::new();
        let mut out = Vec::new();
        let mut out_meta = Vec::new();
        super::backfill_trakt_episodes(
            &state,
            &api,
            &data,
            &mut seasons,
            &mut cache,
            &mut history_memo,
            &mut out,
            &mut out_meta,
            &mut report,
        )
        .await;
        assert!(out.is_empty());
        assert!(matches!(
            trakt_outcome(report),
            crate::sync_notify::SyncOutcome::Partial { reason, .. }
                if reason == crate::sync_notify::REASON_TRAKT_UNMATCHED
        ));
        Ok(())
    }

    #[tokio::test]
    async fn backfill_same_season_entries_share_one_emby_query_and_stay_correct()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::MockServer;

        let server = MockServer::start().await;
        // E3 played on Emby only. Entry E2 has no earlier played episode
        // (silent, no id lookup); entry E5 then has E3 earlier, which
        // must still be reported despite the shared (series, season)
        // dedupe — with exactly one Emby episodes query for both.
        mount_emby_episodes(&server, &[3], 1).await;
        mount_series_item(&server, serde_json::json!({}), 1).await;

        let (state, dir) = test_state();
        let api = backfill_test_api(&server, &dir)?;
        let data2 = backfill_test_data(&server, 2);
        let data5 = backfill_test_data(&server, 5);
        let mut report = super::SyncBatchReport::default();
        report.group_mut(&data2).trakt_mut().current_eps.push(2);
        report.group_mut(&data5).trakt_mut().current_eps.push(5);
        let mut seasons: super::TraktBackfillSeasons =
            std::collections::HashMap::new();
        let mut cache = super::ShowIdsCache::new();
        let mut history_memo: super::TraktShowHistoryMemo =
            std::collections::HashMap::new();
        let mut out = Vec::new();
        let mut out_meta = Vec::new();
        for data in [&data2, &data5] {
            super::backfill_trakt_episodes(
                &state,
                &api,
                data,
                &mut seasons,
                &mut cache,
                &mut history_memo,
                &mut out,
                &mut out_meta,
                &mut report,
            )
            .await;
        }
        assert!(out.is_empty());
        // One deduped unmatched reason, not one per entry.
        assert!(matches!(
            trakt_outcome(report),
            crate::sync_notify::SyncOutcome::Partial { reason, .. }
                if reason == crate::sync_notify::REASON_TRAKT_UNMATCHED
        ));
        Ok(())
    }

    #[tokio::test]
    async fn backfill_same_season_success_queues_each_episode_once()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        // E1–E3 played on Emby, nothing watched on Trakt yet. Entry E3
        // queues E1/E2; entry E5 must queue only the newly-earlier E3
        // (dropped later by `retain_backfill_not_in_current` when E3
        // synced as a current item), never re-queue E1/E2.
        mount_emby_episodes(&server, &[1, 2, 3], 1).await;
        mount_series_item(&server, serde_json::json!({ "Tmdb": "123" }), 1)
            .await;
        Mock::given(method("GET"))
            .and(path("/search/tmdb/123"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([{
                    "type": "show",
                    "show": { "ids": { "trakt": 999, "slug": "show" } }
                }]),
            ))
            .expect(1)
            .mount(&server)
            .await;
        // Local deviation (P1-5): the whole-show history is fetched
        // once for both entries (memoized per show per settlement),
        // not once per entry.
        Mock::given(method("GET"))
            .and(path("/sync/history/shows/999"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
            .expect(1)
            .mount(&server)
            .await;

        let (state, dir) = test_state();
        let api = backfill_test_api(&server, &dir)?;
        let data3 = backfill_test_data(&server, 3);
        let data5 = backfill_test_data(&server, 5);
        let mut report = super::SyncBatchReport::default();
        report.group_mut(&data3).trakt_mut().current_eps.push(3);
        report.group_mut(&data5).trakt_mut().current_eps.push(5);
        let mut seasons: super::TraktBackfillSeasons =
            std::collections::HashMap::new();
        let mut cache = super::ShowIdsCache::new();
        let mut history_memo: super::TraktShowHistoryMemo =
            std::collections::HashMap::new();
        let mut out = Vec::new();
        let mut out_meta = Vec::new();
        for data in [&data3, &data5] {
            super::backfill_trakt_episodes(
                &state,
                &api,
                data,
                &mut seasons,
                &mut cache,
                &mut history_memo,
                &mut out,
                &mut out_meta,
                &mut report,
            )
            .await;
        }
        let queued: Vec<i64> = out_meta.iter().map(|m| m.1).collect();
        assert_eq!(queued, vec![1, 2, 3]);
        assert_eq!(out.len(), 3);
        assert!(matches!(
            trakt_outcome(report),
            crate::sync_notify::SyncOutcome::Succeeded { .. }
        ));
        Ok(())
    }

    /// Local deviation (P1-5): a failing show-history fetch is
    /// memoized for the settlement pass too — the second entry of
    /// the same show reports the same classified failure without a
    /// second request to the failing endpoint.
    #[tokio::test]
    async fn backfill_show_history_failure_memoized_per_settlement()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        mount_emby_episodes(&server, &[1, 2, 3], 1).await;
        mount_series_item(&server, serde_json::json!({ "Tmdb": "123" }), 1)
            .await;
        Mock::given(method("GET"))
            .and(path("/search/tmdb/123"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([{
                    "type": "show",
                    "show": { "ids": { "trakt": 999, "slug": "show" } }
                }]),
            ))
            .expect(1)
            .mount(&server)
            .await;
        // 500 is not retried, and the memo must keep the second
        // entry from re-fetching: exactly one history request.
        Mock::given(method("GET"))
            .and(path("/sync/history/shows/999"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&server)
            .await;

        let (state, dir) = test_state();
        let api = backfill_test_api(&server, &dir)?;
        let data3 = backfill_test_data(&server, 3);
        let data5 = backfill_test_data(&server, 5);
        let mut report = super::SyncBatchReport::default();
        report.group_mut(&data3).trakt_mut().current_eps.push(3);
        report.group_mut(&data5).trakt_mut().current_eps.push(5);
        let mut seasons: super::TraktBackfillSeasons =
            std::collections::HashMap::new();
        let mut cache = super::ShowIdsCache::new();
        let mut history_memo: super::TraktShowHistoryMemo =
            std::collections::HashMap::new();
        let mut out = Vec::new();
        let mut out_meta = Vec::new();
        for data in [&data3, &data5] {
            super::backfill_trakt_episodes(
                &state,
                &api,
                data,
                &mut seasons,
                &mut cache,
                &mut history_memo,
                &mut out,
                &mut out_meta,
                &mut report,
            )
            .await;
        }
        assert!(out.is_empty());
        assert!(matches!(
            trakt_outcome(report),
            crate::sync_notify::SyncOutcome::Partial { reason, .. }
                if reason == "服务端错误"
        ));
        Ok(())
    }

    #[test]
    fn clean_movie_title_prefers_item_name_and_strips_filename() {
        let with_item = PlaybackData {
            item_name: " 千与千寻 ".into(),
            media_title: "Spirited Away  |  2001.mkv".into(),
            ..PlaybackData::default()
        };
        assert_eq!(super::clean_movie_title(&with_item), "千与千寻");

        let media_only = PlaybackData {
            media_title: "Spirited Away  |  2001.mkv".into(),
            ..PlaybackData::default()
        };
        assert_eq!(super::clean_movie_title(&media_only), "Spirited Away");

        let empty = PlaybackData::default();
        assert_eq!(super::clean_movie_title(&empty), "");
    }

    #[test]
    fn s0_and_e0_episodes_without_ids_are_noop_specials() {
        let season0 = PlaybackData {
            season_number: Some(0),
            index: Some(3),
            ..PlaybackData::default()
        };
        let ep0 = PlaybackData {
            season_number: Some(1),
            index: Some(0),
            ..PlaybackData::default()
        };
        let normal = PlaybackData {
            season_number: Some(1),
            index: Some(1),
            ..PlaybackData::default()
        };
        assert!(super::is_s0_or_e0_episode(
            etlp_sync::TraktItemKind::Episode,
            &season0
        ));
        assert!(super::is_s0_or_e0_episode(
            etlp_sync::TraktItemKind::Episode,
            &ep0
        ));
        assert!(!super::is_s0_or_e0_episode(
            etlp_sync::TraktItemKind::Episode,
            &normal
        ));
        assert!(!super::is_s0_or_e0_episode(
            etlp_sync::TraktItemKind::Movie,
            &season0
        ));
    }

    #[tokio::test]
    async fn resolve_show_target_failure_is_memoized_within_settlement()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search/tmdb/999999"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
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
            scheme: "http".into(),
            netloc: "emby.local:8096".into(),
            series_id: "series-miss".into(),
            ..PlaybackData::default()
        };
        let mut show_ids = etlp_sync::TraktIds {
            tmdb: Some(999999),
            ..Default::default()
        };
        let mut cache = super::ShowIdsCache::new();

        let first = super::resolve_and_cache_show_target(
            &state,
            &api,
            &data,
            &mut show_ids,
            &mut cache,
        )
        .await;
        assert_eq!(first, super::ShowTargetResolution::NotFound);

        // Second lookup in the same settlement hits per-settlement negative
        // cache (`expect(1)` on the mock guarantees zero extra HTTP calls).
        let second = super::resolve_and_cache_show_target(
            &state,
            &api,
            &data,
            &mut show_ids,
            &mut cache,
        )
        .await;
        assert_eq!(second, super::ShowTargetResolution::NotFound);
        Ok(())
    }

    #[tokio::test]
    async fn trakt_item_url_fallback_does_not_pollute_shared_show_cache()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search/tmdb/55555"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([{
                    "type": "show",
                    "show": {
                        "ids": {
                            "trakt": 8888,
                            "slug": "fallback-show",
                            "tmdb": 55555
                        }
                    }
                }]),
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
            server: Server::Plex,
            scheme: "http".into(),
            netloc: "plex.local:32400".into(),
            series_id: "series-plex".into(),
            ..PlaybackData::default()
        };
        let item = etlp_sync::TraktHistoryItem {
            kind: etlp_sync::TraktItemKind::Episode,
            ids: etlp_sync::TraktIds {
                tmdb: Some(55555),
                ..Default::default()
            },
            episode: Some(etlp_sync::TraktEpisode {
                season: 1,
                number: 1,
            }),
            watched_at: None,
        };
        let mut cache = super::ShowIdsCache::new();
        let url = super::trakt_item_url(
            &state, &api, &data, &item, &mut cache, false,
        )
        .await;
        assert_eq!(
            url.as_deref(),
            Some("https://app.trakt.tv/shows/fallback-show")
        );
        // Must NOT write fallback item IDs into the process-wide show cache.
        let shared_key = super::show_ids_cache_key(&data);
        assert!(super::shared_show_ids_get(&state, &shared_key).is_none());
        Ok(())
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

    #[tokio::test]
    async fn fetch_series_trakt_ids_guard_returns_ok_none_without_request() {
        let (state, _dir) = test_state();
        // Empty series_id and non-Emby-like servers must short-circuit
        // before any media-server request (netloc is unroutable here).
        for data in [
            PlaybackData {
                netloc: "emby.invalid:8096".into(),
                series_id: String::new(),
                ..PlaybackData::default()
            },
            PlaybackData {
                server: Server::Plex,
                netloc: "plex.invalid:32400".into(),
                series_id: "series-1".into(),
                ..PlaybackData::default()
            },
        ] {
            let ids = super::fetch_series_trakt_ids(&state, &data).await;
            assert!(matches!(ids, Ok(None)));
        }
    }

    #[test]
    fn show_ids_and_episode_identity_keys_isolate_accounts() {
        // PPlayer 5-tuple / 7-tuple keys: same host + series under a
        // different account (or server kind) must not collide.
        let base = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: "emby.local:8096".into(),
            user_id: "user-a".into(),
            item_id: "item-1".into(),
            series_id: "series-1".into(),
            season_number: Some(1),
            index: Some(5),
            ..PlaybackData::default()
        };
        let mut other_user = base.clone();
        other_user.user_id = "user-b".into();
        assert_ne!(
            super::show_ids_cache_key(&base),
            super::show_ids_cache_key(&other_user)
        );
        assert_ne!(
            super::episode_batch_identity(&base, 5),
            super::episode_batch_identity(&other_user, 5)
        );
        assert_ne!(
            super::movie_show_ids_cache_key(&base),
            super::movie_show_ids_cache_key(&other_user)
        );
        assert_ne!(
            super::sync_group_key(&base),
            super::sync_group_key(&other_user)
        );
        // Guard keys: same host + item under another account, or the same
        // account on Jellyfin instead of Emby, must not share a throttle
        // slot (upstream's netloc:item_id key collided on both).
        assert_ne!(
            super::sync_guard_key("trakt", &base),
            super::sync_guard_key("trakt", &other_user)
        );
        let mut other_server = base.clone();
        other_server.server = Server::Jellyfin;
        assert_ne!(
            super::sync_guard_key("bangumi", &base),
            super::sync_guard_key("bangumi", &other_server)
        );
        assert_ne!(
            super::sync_guard_key("trakt", &base),
            super::sync_guard_key("bangumi", &base)
        );
        // Season grouping: same netloc/series/season under another
        // account, scheme, or server kind must not merge (guards are
        // keyed by episode index inside the group).
        let mut ep = base.clone();
        ep.item_type = "Episode".into();
        assert!(super::same_bangumi_season(&ep, &ep.clone()));
        let mut diff_user = ep.clone();
        diff_user.user_id = "user-b".into();
        assert!(!super::same_bangumi_season(&ep, &diff_user));
        assert_ne!(
            super::bangumi_season_group_key(&ep),
            super::bangumi_season_group_key(&diff_user)
        );
        let mut diff_scheme = ep.clone();
        diff_scheme.scheme = "https".into();
        assert!(!super::same_bangumi_season(&ep, &diff_scheme));
        assert_ne!(
            super::bangumi_season_group_key(&ep),
            super::bangumi_season_group_key(&diff_scheme)
        );
        let mut diff_server = ep.clone();
        diff_server.server = Server::Jellyfin;
        assert!(!super::same_bangumi_season(&ep, &diff_server));
    }

    #[test]
    fn unconsumed_subject_reports_unmatched_once_and_dedupes() {
        let data = PlaybackData {
            item_type: "Episode".into(),
            series_name: "Show".into(),
            season_number: Some(1),
            index: Some(3),
            ..Default::default()
        };
        // Resolved-but-unconsumed: visible Failed with subject URL.
        // The wording must not promise an ID Mapping entry the
        // outcome does not carry (open_mapping stays false).
        let mut r = super::SyncBatchReport::default();
        r.group_mut(&data).push_bangumi_unconsumed(100);
        r.group_mut(&data).push_bangumi_unconsumed(100);
        let summary = r.into_summary();
        let outcomes: Vec<_> = summary
            .items
            .iter()
            .flat_map(|i| i.results.iter().map(|x| &x.outcome))
            .collect();
        assert_eq!(outcomes.len(), 1);
        assert!(matches!(
            outcomes.first(),
            Some(crate::sync_notify::SyncOutcome::Failed {
                reason,
                url,
                open_mapping: false,
                ..
            }) if reason == crate::sync_notify::REASON_EPISODE_UNMATCHED
                    && !reason.contains("ID 映射")
                    && url.as_deref() == Some("https://bgm.tv/subject/100")
        ));
        // Error already recorded for the subject: no second reason.
        let mut r2 = super::SyncBatchReport::default();
        r2.group_mut(&data)
            .bangumi_subject_mut(100)
            .push_error("请求超时");
        r2.group_mut(&data).push_bangumi_unconsumed(100);
        let s2 = r2.into_summary();
        assert!(matches!(
            s2.items.first().and_then(|i| i.results.first()).map(|x| &x.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed { reason, .. })
                if reason == "请求超时"
        ));
        // Normal marked / already-watched: no unmatched anywhere.
        let mut r_marked = super::SyncBatchReport::default();
        r_marked
            .group_mut(&data)
            .bangumi_subject_mut(100)
            .current_eps
            .push(3);
        assert!(matches!(
            r_marked
                .into_summary()
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|x| &x.outcome),
            Some(crate::sync_notify::SyncOutcome::Succeeded { .. })
        ));
        let mut r_already = super::SyncBatchReport::default();
        r_already
            .group_mut(&data)
            .bangumi_subject_mut(100)
            .already_watched_eps
            .push(3);
        assert!(matches!(
            r_already
                .into_summary()
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|x| &x.outcome),
            Some(crate::sync_notify::SyncOutcome::AlreadyWatched { .. })
        ));
        // Marked progress + unconsumed remainder: Partial, not Failed.
        let mut r3 = super::SyncBatchReport::default();
        r3.group_mut(&data)
            .bangumi_subject_mut(100)
            .current_eps
            .push(2);
        r3.group_mut(&data).push_bangumi_unconsumed(100);
        let s3 = r3.into_summary();
        assert!(matches!(
            s3.items.first().and_then(|i| i.results.first()).map(|x| &x.outcome),
            Some(crate::sync_notify::SyncOutcome::Partial { reason, .. })
                if reason == crate::sync_notify::REASON_EPISODE_UNMATCHED
        ));
    }

    #[test]
    fn build_bangumi_mapping_hint_handles_providers_seasons_and_movies() {
        let mut ids = std::collections::BTreeMap::new();
        ids.insert("Imdb".to_owned(), "tt1234567".to_owned());
        ids.insert("Tvdb".to_owned(), "98765".to_owned());
        ids.insert("Tmdb".to_owned(), "12345".to_owned());

        // Prefers Tmdb over Tvdb/Imdb for TV with season >= 1.
        assert_eq!(
            super::build_bangumi_mapping_hint(&ids, Some(1), false).as_deref(),
            Some("tmdb:12345|type:tv|S1 -> bgm:")
        );
        // Movie uses type:movie without season suffix.
        assert_eq!(
            super::build_bangumi_mapping_hint(&ids, Some(1), true).as_deref(),
            Some("tmdb:12345|type:movie -> bgm:")
        );
        // S0 special is rejected by bangumi_map, so no invalid hint is emitted.
        assert_eq!(
            super::build_bangumi_mapping_hint(&ids, Some(0), false),
            None
        );
        // Missing season on TV falls back to default season syntax.
        assert_eq!(
            super::build_bangumi_mapping_hint(&ids, None, false).as_deref(),
            Some("tmdb:12345|type:tv -> bgm:")
        );
        // Falls back to Tvdb then Imdb when Tmdb is absent.
        ids.remove("Tmdb");
        assert_eq!(
            super::build_bangumi_mapping_hint(&ids, Some(2), false).as_deref(),
            Some("tvdb:98765|type:tv|S2 -> bgm:")
        );
        ids.remove("Tvdb");
        assert_eq!(
            super::build_bangumi_mapping_hint(&ids, Some(3), false).as_deref(),
            Some("imdb:tt1234567|type:tv|S3 -> bgm:")
        );
        // Malformed Tmdb (non-numeric) is skipped in favour of valid Tvdb.
        ids.insert("Tmdb".to_owned(), "abc?lang=zh".to_owned());
        ids.insert("Tvdb".to_owned(), "98765".to_owned());
        assert_eq!(
            super::build_bangumi_mapping_hint(&ids, Some(2), false).as_deref(),
            Some("tvdb:98765|type:tv|S2 -> bgm:")
        );
        // Malformed Imdb (missing `tt`) yields None when no other valid ID exists.
        ids.clear();
        ids.insert("Imdb".to_owned(), "1234567".to_owned());
        assert_eq!(
            super::build_bangumi_mapping_hint(&ids, Some(1), false),
            None
        );
        // Empty map yields None.
        ids.clear();
        assert_eq!(
            super::build_bangumi_mapping_hint(&ids, Some(1), false),
            None
        );
    }

    #[test]
    fn sync_batch_report_orders_failures_and_current_ahead_of_backfill() {
        use crate::sync_notify::{SyncOutcome, SyncPlatform};

        let mut report = super::SyncBatchReport::default();

        // Alphabetically earlier group: backfill-only.
        let backfill_only_data = PlaybackData {
            item_type: "Episode".into(),
            series_id: "series-aaa".into(),
            series_name: "AAA 旧剧".into(),
            media_title: "第1集".into(),
            season_number: Some(1),
            ..PlaybackData::default()
        };
        {
            let sr = report
                .group_mut(&backfill_only_data)
                .bangumi_subject_mut(10);
            sr.target_title = "AAA 旧剧".to_owned();
            sr.backfill_eps.extend([1, 2, 3]);
        }

        // Alphabetically later group: has backfill subject (id=100), current
        // subject (id=200), and group-level unmatched error with mapping hint.
        let current_data = PlaybackData {
            item_type: "Episode".into(),
            series_id: "series-zzz".into(),
            series_name: "ZZZ 凡人修仙传".into(),
            media_title: "第204集".into(),
            season_number: Some(1),
            ..PlaybackData::default()
        };
        {
            let g = report.group_mut(&current_data);
            let sr_old = g.bangumi_subject_mut(100);
            sr_old.target_title = "凡人修仙传 第一部".to_owned();
            sr_old.backfill_eps.extend([1, 2]);

            let sr_cur = g.bangumi_subject_mut(200);
            sr_cur.target_title = "凡人修仙传 第五季".to_owned();
            sr_cur.current_eps.push(204);

            let mut provider_ids = std::collections::BTreeMap::new();
            provider_ids.insert("Tmdb".to_owned(), "4242".to_owned());
            g.push_bangumi_unmatched(&provider_ids, Some(1));
        }

        let summary = report.into_summary();
        assert_eq!(summary.items.len(), 2);

        // Current/error record is promoted ahead of backfill-only record.
        let first = summary.items.first();
        assert_eq!(
            first.map(|r| r.series_title.as_str()),
            Some("ZZZ 凡人修仙传")
        );
        let results = first.map(|r| r.results.as_slice()).unwrap_or(&[]);
        assert_eq!(results.len(), 3);

        // Within the record: group-level Failed (priority 0) -> current subject (priority 1) -> backfill subject (priority 2).
        assert!(matches!(
            results.first(),
            Some(r) if r.platform == SyncPlatform::Bangumi
                && matches!(
                    &r.outcome,
                    SyncOutcome::Failed {
                        open_mapping: true,
                        mapping_hint: Some(hint),
                        url: None,
                        ..
                    } if hint == "tmdb:4242|type:tv|S1 -> bgm:"
                )
        ));
        assert!(matches!(
            results.get(1),
            Some(r) if matches!(
                &r.outcome,
                SyncOutcome::Succeeded { target_title, .. } if target_title == "凡人修仙传 第五季"
            )
        ));
        assert!(matches!(
            results.get(2),
            Some(r) if matches!(
                &r.outcome,
                SyncOutcome::Succeeded { target_title, .. } if target_title == "凡人修仙传 第一部"
            )
        ));
    }

    #[tokio::test]
    async fn history_dedup_counts_duplicate_entries_once_when_added_once()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sync/history"))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                serde_json::json!({
                    "added": { "movies": 0, "episodes": 1 },
                    "not_found": { "movies": [], "shows": [], "episodes": [] }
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
        let ep_data = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: "emby.test".into(),
            series_id: "77".into(),
            season_number: Some(1),
            index: Some(2),
            item_type: "Episode".into(),
            media_title: "Show S1E2".into(),
            ..PlaybackData::default()
        };
        let item = etlp_sync::TraktHistoryItem {
            kind: etlp_sync::TraktItemKind::Episode,
            ids: etlp_sync::TraktIds {
                tvdb: Some(5555),
                ..Default::default()
            },
            episode: None,
            watched_at: None,
        };
        let queued = vec![(&ep_data, item.clone()), (&ep_data, item)];
        let mut cache = super::ShowIdsCache::new();

        let outcome = super::add_history_with_fallback_tracked(
            &state, &api, &queued, &mut cache,
        )
        .await;
        assert!(outcome.primary_err.is_none());
        assert!(!outcome.had_global_unmatched);
        assert!(outcome.succeeded_indices.contains(&0));
        assert!(outcome.succeeded_indices.contains(&1));
        assert!(outcome.unmatched_indices.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn resolve_show_target_cached_short_circuits_without_slug()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search/tmdb/123456"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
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
            scheme: "http".into(),
            netloc: "emby.local:8096".into(),
            series_id: "series-no-slug".into(),
            ..PlaybackData::default()
        };
        let mut show_ids = etlp_sync::TraktIds {
            trakt: Some(77777),
            tmdb: Some(123456),
            ..Default::default()
        };
        let mut cache = super::ShowIdsCache::new();

        let resolved = super::resolve_and_cache_show_target(
            &state,
            &api,
            &data,
            &mut show_ids,
            &mut cache,
        )
        .await;
        assert_eq!(
            resolved,
            super::ShowTargetResolution::Resolved(
                etlp_sync::TraktResolvedIds {
                    trakt: 77777,
                    slug: None,
                }
            )
        );
        Ok(())
    }

    #[test]
    fn reload_config_from_disk_clears_bangumi_unmatched_only_when_bangumi_or_tmdb_changes()
    -> Result<(), Box<dyn std::error::Error>> {
        let (state, dir) = test_state();
        let config_path = dir.path().join("config.toml");
        let original = std::fs::read_to_string(&config_path)?;
        let key = "bangumi:series:h:1";

        state.mark_bangumi_unmatched(key);
        let _ = state.reload_config_from_disk();
        assert!(
            state.is_bangumi_unmatched(key),
            "unchanged reload must preserve negative cache"
        );

        let updated = format!(
            "{original}\n[bangumi]\nsubject_map = [\"tmdb:1|type:tv -> bgm:2\"]\n"
        );
        std::fs::write(&config_path, &updated)?;
        let _ = state.reload_config_from_disk();
        assert!(
            !state.is_bangumi_unmatched(key),
            "changing [bangumi] must clear negative cache"
        );

        state.mark_bangumi_unmatched(key);
        let tmdb_updated =
            format!("{updated}\n[tmdb]\napi_key = \"test-key\"\n");
        std::fs::write(&config_path, &tmdb_updated)?;
        let _ = state.reload_config_from_disk();
        assert!(
            !state.is_bangumi_unmatched(key),
            "changing [tmdb] must clear negative cache"
        );
        Ok(())
    }

    #[tokio::test]
    async fn record_bangumi_resolve_error_preserves_richer_title_and_url()
    -> Result<(), Box<dyn std::error::Error>> {
        let proxy = etlp_sync::SyncProxy::new(None, None, false);
        let api = etlp_sync::BangumiApi::new(
            "u",
            "t",
            false,
            "http://127.0.0.1:9",
            etlp_sync::new_bgm_read_cache(),
            proxy,
        )?;
        let data = PlaybackData {
            item_type: "Episode".into(),
            series_name: "铁旅！邂逅铁道少女".into(),
            season_number: Some(1),
            index: Some(9),
            ..Default::default()
        };
        let empty_ids = std::collections::BTreeMap::new();

        // New subject inherits locked hint title and direct subject URL.
        let mut r1 = super::SyncBatchReport::default();
        let err1 = etlp_sync::BangumiResolveError {
            error: etlp_sync::SyncError::Api {
                status: 408,
                body: String::new(),
            },
            locked_subject: Some(etlp_sync::LockedSubjectHint {
                subject_id: 590553,
                title: "铁旅！meet with 铁道少女".to_owned(),
            }),
        };
        r1.group_mut(&data)
            .record_bangumi_resolve_error(&api, &err1, &empty_ids, Some(1))
            .await;
        let s1 = r1.into_summary();
        assert!(matches!(
            s1.items.first().and_then(|i| i.results.first()).map(|r| &r.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed { target_title, reason, url, .. })
                if target_title == "铁旅！meet with 铁道少女"
                    && reason == "请求超时"
                    && url.as_deref() == Some("https://bgm.tv/subject/590553")
        ));

        // Already-populated richer title for the same subject_id is NOT overwritten.
        let mut r2 = super::SyncBatchReport::default();
        {
            let sr = r2.group_mut(&data).bangumi_subject_mut(590553);
            sr.target_title = "已有中文标题".to_owned();
            sr.current_eps.push(8);
        }
        r2.group_mut(&data)
            .record_bangumi_resolve_error(&api, &err1, &empty_ids, Some(1))
            .await;
        let s2 = r2.into_summary();
        assert!(matches!(
            s2.items.first().and_then(|i| i.results.first()).map(|r| &r.outcome),
            Some(crate::sync_notify::SyncOutcome::Partial { target_title, reason, url, .. })
                if target_title == "已有中文标题"
                    && reason == "请求超时"
                    && url.as_deref() == Some("https://bgm.tv/subject/590553")
        ));

        // Blank hint title falls back to memory-only cache lookup (zero network I/O)
        // and ultimately keeps series_title alongside the direct subject URL.
        let mut r3 = super::SyncBatchReport::default();
        let err3 = etlp_sync::BangumiResolveError {
            error: etlp_sync::SyncError::Api {
                status: 408,
                body: String::new(),
            },
            locked_subject: Some(etlp_sync::LockedSubjectHint {
                subject_id: 590553,
                title: "   ".to_owned(),
            }),
        };
        r3.group_mut(&data)
            .record_bangumi_resolve_error(&api, &err3, &empty_ids, Some(1))
            .await;
        let s3 = r3.into_summary();
        assert!(matches!(
            s3.items.first().and_then(|i| i.results.first()).map(|r| &r.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed { target_title, reason, url, open_mapping, .. })
                if target_title == "铁旅！邂逅铁道少女"
                    && reason == "请求超时"
                    && !open_mapping
                    && url.as_deref() == Some("https://bgm.tv/subject/590553")
        ));

        // HTTP 404 after locking a subject routes to open_mapping (url=None)
        // instead of emitting a "可加 ID 映射" label pointing at a dead subject link.
        let mut provider_ids = std::collections::BTreeMap::new();
        provider_ids.insert("Tmdb".to_owned(), "12345".to_owned());
        let mut r4 = super::SyncBatchReport::default();
        let err4 = etlp_sync::BangumiResolveError {
            error: etlp_sync::SyncError::Api {
                status: 404,
                body: String::new(),
            },
            locked_subject: Some(etlp_sync::LockedSubjectHint {
                subject_id: 590553,
                title: "铁旅！meet with 铁道少女".to_owned(),
            }),
        };
        r4.group_mut(&data)
            .record_bangumi_resolve_error(&api, &err4, &provider_ids, Some(1))
            .await;
        let s4 = r4.into_summary();
        assert!(matches!(
            s4.items.first().and_then(|i| i.results.first()).map(|r| &r.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed {
                target_title,
                reason,
                url: None,
                open_mapping: true,
                ..
            }) if target_title == "铁旅！邂逅铁道少女"
                && reason == crate::sync_notify::REASON_UNMATCHED
        ));
        Ok(())
    }

    async fn spawn_sync_bangumi_mock(
        phase2_mode: bool,
        unconsumed_mode: bool,
    ) -> Result<
        (
            String,
            std::sync::Arc<std::sync::atomic::AtomicUsize>,
            std::sync::Arc<std::sync::atomic::AtomicUsize>,
        ),
        std::io::Error,
    > {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let search_calls = Arc::new(AtomicUsize::new(0));
        let related_calls = Arc::new(AtomicUsize::new(0));
        let search_bg = Arc::clone(&search_calls);
        let related_bg = Arc::clone(&related_calls);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let search_c = Arc::clone(&search_bg);
                let related_c = Arc::clone(&related_bg);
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
                    let (status, body) = if first_line.starts_with("GET /me") {
                        (200, r#"{"username":"u"}"#.to_owned())
                    } else if first_line.contains("/search/subjects") {
                        search_c.fetch_add(1, Ordering::SeqCst);
                        if phase2_mode {
                            (
                                200,
                                r#"{"total":1,"data":[{"id":100,"name":"Show","name_cn":"Show","date":"2024-05-01","rank":10}]}"#.to_owned(),
                            )
                        } else {
                            (400, r#"{"title":"Bad Request"}"#.to_owned())
                        }
                    } else if first_line.contains("/subjects/100/subjects") {
                        related_c.fetch_add(1, Ordering::SeqCst);
                        if unconsumed_mode {
                            (200, r#"[]"#.to_owned())
                        } else {
                            (400, r#"{"title":"Bad Request"}"#.to_owned())
                        }
                    } else if first_line.contains("/subjects/100") {
                        (
                            200,
                            r#"{"id":100,"name":"Show","name_cn":"Show","date":"2024-05-01"}"#.to_owned(),
                        )
                    } else if first_line.contains("/collections/100/episodes") {
                        if unconsumed_mode {
                            (200, r#"{"total":0,"data":[]}"#.to_owned())
                        } else {
                            (
                                200,
                                r#"{"total":1,"data":[{"episode":{"id":3003,"sort":3.0,"ep":3.0,"type":0},"type":2}]}"#.to_owned(),
                            )
                        }
                    } else if first_line.contains("/collections/100") {
                        (200, r#"{"type":3}"#.to_owned())
                    } else if first_line.contains("/episodes") {
                        if unconsumed_mode {
                            // Only episode is sort 99 on a different date:
                            // pending E3 matches nothing in the subject.
                            (
                                200,
                                r#"{"total":1,"data":[{"id":3099,"sort":99.0,"ep":99.0,"name":"E99","name_cn":"","airdate":"2020-01-01"}]}"#.to_owned(),
                            )
                        } else {
                            (
                                200,
                                r#"{"total":1,"data":[{"id":3003,"sort":3.0,"ep":3.0,"name":"E3","name_cn":"","airdate":"2024-05-15"}]}"#.to_owned(),
                            )
                        }
                    } else {
                        (200, r#"{}"#.to_owned())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        Ok((format!("http://{addr}"), search_calls, related_calls))
    }

    #[tokio::test]
    async fn sync_bangumi_phase1_and_phase2_abort_on_resolve_error()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::Ordering;

        let make_ep = |idx: i64, date: &str| {
            let mut d = PlaybackData {
                server: etlp_core::Server::Plex,
                netloc: "plex.local:32400".into(),
                item_type: "Episode".into(),
                item_id: format!("ep-{idx}"),
                series_id: "series-1".into(),
                series_name: "AbortShow".into(),
                media_title: format!("AbortShow E{idx}"),
                season_number: Some(1),
                index: Some(idx),
                premiere_date: Some(date.to_owned()),
                ..Default::default()
            };
            d.genres.push("Animation".into());
            d
        };

        let configure = |state: &crate::state::SharedState| {
            if let Ok(mut cfg) = state.config.write() {
                cfg.bangumi.enabled = true;
                cfg.bangumi.username = "u".into();
                cfg.bangumi.access_token = "t".into();
                cfg.bangumi.enable_host = "plex.local:32400".into();
                cfg.bangumi.title_search_fallback = true;
                cfg.bangumi.history_follow_media_server = true;
                cfg.bangumi.mark_watching = false;
                cfg.bangumi.auto_mark_subject_watched = false;
                cfg.bangumi.genres = String::new();
            }
        };

        // Phase 1: anchor episode 3 fails on search -> `continue` skips Phase 2
        // so episodes 1 and 2 never re-hit `/search/subjects`.
        let (url1, search1, related1) =
            spawn_sync_bangumi_mock(false, false).await?;
        let (state1, _dir1) = crate::state::test_helpers::test_state();
        configure(&state1);
        let d1 = make_ep(1, "2024-05-01");
        let d2 = make_ep(2, "2024-05-08");
        let d3 = make_ep(3, "2024-05-15");
        let entries1 = [
            super::SyncEntry {
                stop_sec: 1200,
                progress: 100.0,
                completed: true,
                // Local field absent upstream.
                played_marked: true,
                data: &d1,
            },
            super::SyncEntry {
                stop_sec: 1200,
                progress: 100.0,
                completed: true,
                // Local field absent upstream.
                played_marked: true,
                data: &d2,
            },
            super::SyncEntry {
                stop_sec: 1200,
                progress: 100.0,
                completed: true,
                // Local field absent upstream.
                played_marked: true,
                data: &d3,
            },
        ];
        let mut r1 = super::SyncBatchReport::default();
        super::sync_bangumi_with_base_urls(
            &state1,
            &entries1,
            &mut r1,
            &super::capture_settlement_snapshot(&state1),
            &url1,
            &url1,
            false,
        )
        .await;
        assert_eq!(search1.load(Ordering::SeqCst), 1);
        assert_eq!(related1.load(Ordering::SeqCst), 0);
        let s1 = r1.into_summary();
        assert_eq!(
            s1.items.first().map(|i| i.results.len()),
            Some(1),
            "phase 1 abort should record one failed Bangumi result"
        );

        // Phase 2: anchor episode 3 matches subject 100; remaining episodes 1
        // and 2 miss subject 100's episode dates, episode 1 fails on related
        // probe -> `break` stops Phase 2 so episode 2 is never probed.
        let (url2, search2, related2) =
            spawn_sync_bangumi_mock(true, false).await?;
        let (state2, _dir2) = crate::state::test_helpers::test_state();
        configure(&state2);
        let mut r2 = super::SyncBatchReport::default();
        super::sync_bangumi_with_base_urls(
            &state2,
            &entries1,
            &mut r2,
            &super::capture_settlement_snapshot(&state2),
            &url2,
            &url2,
            false,
        )
        .await;
        // Plex has no series-level premiere floor, so Phase 1 searches ep 3's
        // window and Phase 2 searches ep 1's window (2 total); ep 2 is skipped.
        assert_eq!(search2.load(Ordering::SeqCst), 2);
        assert_eq!(related2.load(Ordering::SeqCst), 1);
        let s2 = r2.into_summary();
        // Ep 3 was already watched on subject 100 and the Phase 2
        // resolve failed: Partial (watched side visible), subject URL.
        assert!(matches!(
            s2.items.first().and_then(|i| i.results.first()).map(|r| &r.outcome),
            Some(crate::sync_notify::SyncOutcome::Partial { url, .. })
                if url.as_deref() == Some("https://bgm.tv/subject/100")
        ));
        Ok(())
    }

    #[tokio::test]
    async fn sync_bangumi_phase2_skips_failed_subject_but_processes_others()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Split arcs: E1-E2 -> subject 100 (PATCH always 500),
        // E3-E4 -> subject 200, anchor E5 -> subject 300. Phase 2
        // hits subject 100 at E1 and its write fails; E2 must not
        // repeat the failing PATCH (failed-subject skip), while
        // subject 200 (E3-E4) still processes afterwards.
        let patch100 = Arc::new(AtomicUsize::new(0));
        let patch200 = Arc::new(AtomicUsize::new(0));
        let patch300 = Arc::new(AtomicUsize::new(0));
        let search_count = Arc::new(AtomicUsize::new(0));
        let (p100, p200, p300, p_search) = (
            Arc::clone(&patch100),
            Arc::clone(&patch200),
            Arc::clone(&patch300),
            Arc::clone(&search_count),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        tokio::spawn(async move {
            // (subject_id, subject date, [(sort, airdate)])
            type SubjectFixture =
                (u64, &'static str, &'static [(i64, &'static str)]);
            let subjects: [SubjectFixture; 3] = [
                (100, "2024-01-01", &[(1, "2024-01-01"), (2, "2024-01-08")]),
                (200, "2024-02-01", &[(3, "2024-02-01"), (4, "2024-02-08")]),
                (300, "2024-03-01", &[(5, "2024-03-01")]),
            ];
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let (c100, c200, c300, c_search) = (
                    Arc::clone(&p100),
                    Arc::clone(&p200),
                    Arc::clone(&p300),
                    Arc::clone(&p_search),
                );
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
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
                    let subject_of = |text: &str| -> u64 {
                        subjects
                            .iter()
                            .find(|(id, _, _)| {
                                text.contains(&format!("/{id}"))
                                    || text
                                        .contains(&format!("subject_id={id}"))
                            })
                            .map(|(id, _, _)| *id)
                            .unwrap_or(0)
                    };
                    let (status, body) = if first_line.starts_with("GET /me") {
                        (200, r#"{"username":"u"}"#.to_owned())
                    } else if first_line.contains("/search/subjects") {
                        c_search.fetch_add(1, Ordering::SeqCst);
                        // Pick the arc by the search window's lower
                        // air_date bound.
                        let lower = req
                            .split(">=")
                            .nth(1)
                            .map(|v| v.chars().take(10).collect::<String>())
                            .unwrap_or_default();
                        let (id, date, _) = if lower.as_str() < "2024-01-20" {
                            subjects[0]
                        } else if lower.as_str() < "2024-02-20" {
                            subjects[1]
                        } else {
                            subjects[2]
                        };
                        (
                            200,
                            format!(
                                r#"{{"total":1,"data":[{{"id":{id},"name":"SplitShow","name_cn":"SplitShow","date":"{date}","rank":10}}]}}"#
                            ),
                        )
                    } else if first_line.starts_with("PATCH") {
                        match subject_of(first_line) {
                            100 => {
                                c100.fetch_add(1, Ordering::SeqCst);
                                (500, r#"{"title":"boom"}"#.to_owned())
                            }
                            200 => {
                                c200.fetch_add(1, Ordering::SeqCst);
                                (204, String::new())
                            }
                            _ => {
                                c300.fetch_add(1, Ordering::SeqCst);
                                (204, String::new())
                            }
                        }
                    } else if first_line.matches("/subjects/").count() >= 2 {
                        // Related subjects: /subjects/{id}/subjects
                        (200, "[]".to_owned())
                    } else if first_line.contains("/collections/")
                        && first_line.contains("/episodes")
                    {
                        (200, r#"{"total":0,"data":[]}"#.to_owned())
                    } else if first_line.contains("/collections/") {
                        (200, r#"{"type":3}"#.to_owned())
                    } else if first_line.contains("/episodes") {
                        let id = subject_of(first_line);
                        let (_, _, eps) = subjects
                            .iter()
                            .find(|(sid, _, _)| *sid == id)
                            .copied()
                            .unwrap_or(subjects[0]);
                        let data: Vec<String> = eps
                            .iter()
                            .map(|(sort, airdate)| {
                                format!(
                                    r#"{{"id":{},"sort":{sort}.0,"ep":{sort}.0,"name":"E{sort}","name_cn":"","airdate":"{airdate}"}}"#,
                                    id * 10 + *sort as u64
                                )
                            })
                            .collect();
                        (
                            200,
                            format!(
                                r#"{{"total":{},"data":[{}]}}"#,
                                data.len(),
                                data.join(",")
                            ),
                        )
                    } else if first_line.contains("/subjects/") {
                        let id = subject_of(first_line);
                        let (_, date, _) = subjects
                            .iter()
                            .find(|(sid, _, _)| *sid == id)
                            .copied()
                            .unwrap_or(subjects[0]);
                        (
                            200,
                            format!(
                                r#"{{"id":{id},"name":"SplitShow","name_cn":"SplitShow","date":"{date}"}}"#
                            ),
                        )
                    } else {
                        (200, "{}".to_owned())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        let url = format!("http://{addr}");
        let (state, _dir) = crate::state::test_helpers::test_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.bangumi.enabled = true;
            cfg.bangumi.username = "u".into();
            cfg.bangumi.access_token = "t".into();
            cfg.bangumi.enable_host = "plex.local:32400".into();
            cfg.bangumi.title_search_fallback = true;
            cfg.bangumi.history_follow_media_server = true;
            cfg.bangumi.mark_watching = false;
            cfg.bangumi.auto_mark_subject_watched = false;
            cfg.bangumi.genres = String::new();
        }
        let dates = [
            (1, "2024-01-01"),
            (2, "2024-01-08"),
            (3, "2024-02-01"),
            (4, "2024-02-08"),
            (5, "2024-03-01"),
        ];
        let eps: Vec<PlaybackData> = dates
            .iter()
            .map(|(idx, date)| {
                let mut d = PlaybackData {
                    server: etlp_core::Server::Plex,
                    netloc: "plex.local:32400".into(),
                    item_type: "Episode".into(),
                    item_id: format!("ep-{idx}"),
                    series_id: "series-1".into(),
                    series_name: "SplitShow".into(),
                    media_title: format!("SplitShow E{idx}"),
                    season_number: Some(1),
                    index: Some(*idx),
                    premiere_date: Some((*date).to_owned()),
                    ..Default::default()
                };
                d.genres.push("Animation".into());
                d
            })
            .collect();
        let entries: Vec<super::SyncEntry<'_>> = eps
            .iter()
            .map(|d| super::SyncEntry {
                stop_sec: 1200,
                progress: 100.0,
                completed: true,
                played_marked: true,
                data: d,
            })
            .collect();
        let mut r = super::SyncBatchReport::default();
        super::sync_bangumi_with_base_urls(
            &state,
            &entries,
            &mut r,
            &super::capture_settlement_snapshot(&state),
            &url,
            &url,
            false,
        )
        .await;
        let summary = r.into_summary();
        assert_eq!(
            patch100.load(Ordering::SeqCst),
            1,
            "failed subject must not repeat the PATCH for E2: {summary:?}"
        );
        assert_eq!(
            patch200.load(Ordering::SeqCst),
            1,
            "other subject must still process after the failure"
        );
        assert_eq!(patch300.load(Ordering::SeqCst), 1);
        // Search count pinned: Phase 1 anchor E5 (subject 300),
        // Phase 2 E1 (subject 100), E3 (subject 200). E2 belongs
        // to the failed subject's matched candidate set, so it is
        // skipped before resolve and repeats no search.
        assert_eq!(
            search_count.load(Ordering::SeqCst),
            3,
            "failed-subject anchor must skip before resolve"
        );
        Ok(())
    }

    #[tokio::test]
    async fn sync_bangumi_phase2_failed_subject_over_64_no_starvation()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // E1-E70 -> subject 100 (PATCH always 500), E71-E72 ->
        // subject 200, anchor E73 -> subject 300. The failed
        // subject leaves 69 matched anchors in pending: they must
        // skip before resolve (no per-episode search repeat, no
        // MAX_COLLECTIONS budget consumption), and subject 200
        // must still process in this settlement.
        fn date_of(idx: i64) -> String {
            // Weekly from 2024-01-01.
            let mut days = (idx - 1) * 7;
            let mut year = 2024i64;
            loop {
                let leap =
                    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
                let year_days = if leap { 366 } else { 365 };
                if days < year_days {
                    break;
                }
                days -= year_days;
                year += 1;
            }
            let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
            let months = [
                31,
                if leap { 29 } else { 28 },
                31,
                30,
                31,
                30,
                31,
                31,
                30,
                31,
                30,
                31,
            ];
            let mut month = 1usize;
            for &md in &months {
                if days < md {
                    break;
                }
                days -= md;
                month += 1;
            }
            format!("{year}-{month:02}-{:02}", days + 1)
        }

        let patch100 = Arc::new(AtomicUsize::new(0));
        let patch200 = Arc::new(AtomicUsize::new(0));
        let patch300 = Arc::new(AtomicUsize::new(0));
        let search_count = Arc::new(AtomicUsize::new(0));
        let (p100, p200, p300, p_search) = (
            Arc::clone(&patch100),
            Arc::clone(&patch200),
            Arc::clone(&patch300),
            Arc::clone(&search_count),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        tokio::spawn(async move {
            // (subject_id, first sort, last sort)
            let subjects: [(u64, i64, i64); 3] =
                [(100, 1, 70), (200, 71, 72), (300, 73, 73)];
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let (c100, c200, c300, c_search) = (
                    Arc::clone(&p100),
                    Arc::clone(&p200),
                    Arc::clone(&p300),
                    Arc::clone(&p_search),
                );
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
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
                    let subject_of = |text: &str| -> u64 {
                        subjects
                            .iter()
                            .find(|(id, _, _)| {
                                text.contains(&format!("/{id}"))
                                    || text
                                        .contains(&format!("subject_id={id}"))
                            })
                            .map(|(id, _, _)| *id)
                            .unwrap_or(0)
                    };
                    let (status, body) = if first_line.starts_with("GET /me") {
                        (200, r#"{"username":"u"}"#.to_owned())
                    } else if first_line.contains("/search/subjects") {
                        c_search.fetch_add(1, Ordering::SeqCst);
                        let lower = req
                            .split(">=")
                            .nth(1)
                            .map(|v| v.chars().take(10).collect::<String>())
                            .unwrap_or_default();
                        // E71 = 2025-05-05, E73 = 2025-05-19 weekly
                        // from 2024-01-01; windows sit a few days
                        // around the episode date.
                        let (id, first, _) = if lower.as_str() < "2025-04-20" {
                            subjects[0]
                        } else if lower.as_str() < "2025-05-12" {
                            subjects[1]
                        } else {
                            subjects[2]
                        };
                        (
                            200,
                            format!(
                                r#"{{"total":1,"data":[{{"id":{id},"name":"LongShow","name_cn":"LongShow","date":"{}","rank":10}}]}}"#,
                                date_of(first)
                            ),
                        )
                    } else if first_line.starts_with("PATCH") {
                        match subject_of(first_line) {
                            100 => {
                                c100.fetch_add(1, Ordering::SeqCst);
                                (500, r#"{"title":"boom"}"#.to_owned())
                            }
                            200 => {
                                c200.fetch_add(1, Ordering::SeqCst);
                                (204, String::new())
                            }
                            _ => {
                                c300.fetch_add(1, Ordering::SeqCst);
                                (204, String::new())
                            }
                        }
                    } else if first_line.matches("/subjects/").count() >= 2 {
                        (200, "[]".to_owned())
                    } else if first_line.contains("/collections/")
                        && first_line.contains("/episodes")
                    {
                        (200, r#"{"total":0,"data":[]}"#.to_owned())
                    } else if first_line.contains("/collections/") {
                        (200, r#"{"type":3}"#.to_owned())
                    } else if first_line.contains("/episodes") {
                        let id = subject_of(first_line);
                        let (_, first, last) = subjects
                            .iter()
                            .find(|(sid, _, _)| *sid == id)
                            .copied()
                            .unwrap_or(subjects[0]);
                        // Honor limit/offset pagination.
                        let param = |name: &str| -> usize {
                            first_line
                                .split(&format!("{name}="))
                                .nth(1)
                                .and_then(|v| {
                                    v.chars()
                                        .take_while(|c| c.is_ascii_digit())
                                        .collect::<String>()
                                        .parse()
                                        .ok()
                                })
                                .unwrap_or(0)
                        };
                        let limit = param("limit").max(1);
                        let offset = param("offset");
                        let all: Vec<String> = (first..=last)
                            .map(|sort| {
                                format!(
                                    r#"{{"id":{},"sort":{sort}.0,"ep":{sort}.0,"name":"E{sort}","name_cn":"","airdate":"{}"}}"#,
                                    id * 1000 + sort as u64,
                                    date_of(sort)
                                )
                            })
                            .collect();
                        let page: Vec<&String> =
                            all.iter().skip(offset).take(limit).collect();
                        (
                            200,
                            format!(
                                r#"{{"total":{},"data":[{}]}}"#,
                                all.len(),
                                page.iter()
                                    .map(|s| s.as_str())
                                    .collect::<Vec<_>>()
                                    .join(",")
                            ),
                        )
                    } else if first_line.contains("/subjects/") {
                        let id = subject_of(first_line);
                        let (_, first, _) = subjects
                            .iter()
                            .find(|(sid, _, _)| *sid == id)
                            .copied()
                            .unwrap_or(subjects[0]);
                        (
                            200,
                            format!(
                                r#"{{"id":{id},"name":"LongShow","name_cn":"LongShow","date":"{}"}}"#,
                                date_of(first)
                            ),
                        )
                    } else {
                        (200, "{}".to_owned())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        let url = format!("http://{addr}");
        let (state, _dir) = crate::state::test_helpers::test_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.bangumi.enabled = true;
            cfg.bangumi.username = "u".into();
            cfg.bangumi.access_token = "t".into();
            cfg.bangumi.enable_host = "plex.local:32400".into();
            cfg.bangumi.title_search_fallback = true;
            cfg.bangumi.history_follow_media_server = true;
            cfg.bangumi.mark_watching = false;
            cfg.bangumi.auto_mark_subject_watched = false;
            cfg.bangumi.genres = String::new();
        }
        let eps: Vec<PlaybackData> = (1..=73)
            .map(|idx| {
                let mut d = PlaybackData {
                    server: etlp_core::Server::Plex,
                    netloc: "plex.local:32400".into(),
                    item_type: "Episode".into(),
                    item_id: format!("ep-{idx}"),
                    series_id: "series-1".into(),
                    series_name: "LongShow".into(),
                    media_title: format!("LongShow E{idx}"),
                    season_number: Some(1),
                    index: Some(idx),
                    premiere_date: Some(date_of(idx)),
                    ..Default::default()
                };
                d.genres.push("Animation".into());
                d
            })
            .collect();
        let entries: Vec<super::SyncEntry<'_>> = eps
            .iter()
            .map(|d| super::SyncEntry {
                stop_sec: 1200,
                progress: 100.0,
                completed: true,
                played_marked: true,
                data: d,
            })
            .collect();
        let mut r = super::SyncBatchReport::default();
        super::sync_bangumi_with_base_urls(
            &state,
            &entries,
            &mut r,
            &super::capture_settlement_snapshot(&state),
            &url,
            &url,
            false,
        )
        .await;
        let summary = r.into_summary();
        assert_eq!(
            patch100.load(Ordering::SeqCst),
            1,
            "failed subject PATCH must not repeat: {summary:?}"
        );
        assert_eq!(
            patch200.load(Ordering::SeqCst),
            1,
            "subject after >64 failed pending must not starve"
        );
        assert_eq!(patch300.load(Ordering::SeqCst), 1);
        // Phase 1 anchor E73, Phase 2 E1 (subject 100), E71
        // (subject 200). E2-E70 skip before resolve: zero repeat
        // searches for the 69 remaining failed anchors.
        assert_eq!(
            search_count.load(Ordering::SeqCst),
            3,
            "failed anchors must skip before resolve"
        );
        Ok(())
    }

    #[tokio::test]
    async fn sync_bangumi_phase2_unmatched_resolve_skips_capped()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Whole-season unmatched first settlement: every anchor
        // resolves unmatched (search returns nothing). Resolve-type
        // skips are capped at MAX_COLLECTIONS anchors, so Phase 2
        // stops after 64 unmatched anchors instead of resolving
        // once per episode for all 200; the rest retry next
        // settlement behind the negative cache / probe cursor.
        // The 131 search count below is this fixture's value
        // (single keyword, distinct date windows, empty results),
        // not a general search-request bound: the cap bounds
        // anchors (65 incl. Phase 1), and searches per resolve
        // vary with keywords and stages.
        let search_count = Arc::new(AtomicUsize::new(0));
        let p_search = Arc::clone(&search_count);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let c_search = Arc::clone(&p_search);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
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
                    let (status, body) = if first_line.starts_with("GET /me") {
                        (200, r#"{"username":"u"}"#.to_owned())
                    } else if first_line.contains("/search/subjects") {
                        c_search.fetch_add(1, Ordering::SeqCst);
                        (200, r#"{"total":0,"data":[]}"#.to_owned())
                    } else {
                        (200, "{}".to_owned())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        let url = format!("http://{addr}");
        let (state, _dir) = crate::state::test_helpers::test_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.bangumi.enabled = true;
            cfg.bangumi.username = "u".into();
            cfg.bangumi.access_token = "t".into();
            cfg.bangumi.enable_host = "plex.local:32400".into();
            cfg.bangumi.title_search_fallback = true;
            cfg.bangumi.history_follow_media_server = true;
            cfg.bangumi.mark_watching = false;
            cfg.bangumi.auto_mark_subject_watched = false;
            cfg.bangumi.genres = String::new();
        }
        // Weekly dates from 2024-01-01 via a fixed day count; only
        // distinctness matters (search cache keys carry the window).
        let date_of = |idx: i64| -> String {
            let mut days = (idx - 1) * 7;
            let mut year = 2024i64;
            loop {
                let leap =
                    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
                let year_days = if leap { 366 } else { 365 };
                if days < year_days {
                    break;
                }
                days -= year_days;
                year += 1;
            }
            let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
            let months = [
                31,
                if leap { 29 } else { 28 },
                31,
                30,
                31,
                30,
                31,
                31,
                30,
                31,
                30,
                31,
            ];
            let mut month = 1usize;
            for &md in &months {
                if days < md {
                    break;
                }
                days -= md;
                month += 1;
            }
            format!("{year}-{month:02}-{:02}", days + 1)
        };
        let eps: Vec<PlaybackData> = (1..=200)
            .map(|idx| {
                let mut d = PlaybackData {
                    server: etlp_core::Server::Plex,
                    netloc: "plex.local:32400".into(),
                    item_type: "Episode".into(),
                    item_id: format!("ep-{idx}"),
                    series_id: "series-1".into(),
                    series_name: "NoMatchShow".into(),
                    media_title: format!("NoMatchShow E{idx}"),
                    season_number: Some(1),
                    index: Some(idx),
                    premiere_date: Some(date_of(idx)),
                    ..Default::default()
                };
                d.genres.push("Animation".into());
                d
            })
            .collect();
        let entries: Vec<super::SyncEntry<'_>> = eps
            .iter()
            .map(|d| super::SyncEntry {
                stop_sec: 1200,
                progress: 100.0,
                completed: true,
                played_marked: true,
                data: d,
            })
            .collect();
        let mut r = super::SyncBatchReport::default();
        super::sync_bangumi_with_base_urls(
            &state,
            &entries,
            &mut r,
            &super::capture_settlement_snapshot(&state),
            &url,
            &url,
            false,
        )
        .await;
        // Each resolve issues two windowed searches (normal +
        // fuzzy; the unbounded stage is cache-shared after the
        // first). Phase 1 anchor + 64 capped Phase 2 anchors:
        // 65 * 2 + 1 = 131, vs 401 uncapped for all 200 episodes.
        assert_eq!(
            search_count.load(Ordering::SeqCst),
            131,
            "unmatched resolve skips must cap search amplification"
        );
        // Pin the Phase 2 Unmatched cursor mark: 64 Phase 2
        // anchors (E1-E64) advance the cursor to 64. The Phase 1
        // anchor (E200, also unmatched) must not persist it.
        assert_eq!(
            state.bangumi_probe_cursor(&super::bangumi_tv_probe_cursor_key(
                eps.first().expect("fixture episode")
            )),
            Some(64),
            "Phase 2 unmatched anchors must rotate the probe cursor"
        );
        Ok(())
    }

    /// Weekly episode date from 2024-01-01 for Phase 2 fixtures.
    fn phase2_date_of(idx: i64) -> String {
        let mut days = (idx - 1) * 7;
        let mut year = 2024i64;
        loop {
            let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
            let year_days = if leap { 366 } else { 365 };
            if days < year_days {
                break;
            }
            days -= year_days;
            year += 1;
        }
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let months = [
            31,
            if leap { 29 } else { 28 },
            31,
            30,
            31,
            30,
            31,
            31,
            30,
            31,
            30,
            31,
        ];
        let mut month = 1usize;
        for &md in &months {
            if days < md {
                break;
            }
            days -= md;
            month += 1;
        }
        format!("{year}-{month:02}-{:02}", days + 1)
    }

    /// Mock Bangumi for Phase 2 subject fixtures. Each subject:
    /// (id, sorts, patch_status, episodes_status); episode dates
    /// are `phase2_date_of(sort)`. Search routing: first
    /// `(lower_bound_exclusive, subject_id)` whose bound exceeds
    /// the search window's `>=` date wins; last entry is fallback.
    /// Returns (url, search_count, patch_bodies by subject).
    async fn spawn_phase2_subjects_mock(
        subjects: Vec<(u64, Vec<i64>, u16, u16)>,
        routes: Vec<(String, u64)>,
    ) -> Result<
        (
            String,
            std::sync::Arc<std::sync::atomic::AtomicUsize>,
            std::sync::Arc<std::sync::Mutex<Vec<(u64, String)>>>,
        ),
        std::io::Error,
    > {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let search_count = Arc::new(AtomicUsize::new(0));
        let patch_bodies: Arc<std::sync::Mutex<Vec<(u64, String)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let (p_search, p_patch) =
            (Arc::clone(&search_count), Arc::clone(&patch_bodies));
        let subjects = Arc::new(subjects);
        let routes = Arc::new(routes);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let (c_search, c_patch, subjects, routes) = (
                    Arc::clone(&p_search),
                    Arc::clone(&p_patch),
                    Arc::clone(&subjects),
                    Arc::clone(&routes),
                );
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(
                        buf.get(..n).unwrap_or_default(),
                    )
                    .into_owned();
                    let first_line =
                        req.lines().next().unwrap_or("").to_owned();
                    let subject_of = |text: &str| -> u64 {
                        subjects
                            .iter()
                            .find(|(id, _, _, _)| {
                                text.contains(&format!("/{id}"))
                                    || text
                                        .contains(&format!("subject_id={id}"))
                            })
                            .map(|(id, _, _, _)| *id)
                            .unwrap_or(0)
                    };
                    let find_subject = |id: u64| {
                        subjects
                            .iter()
                            .find(|(sid, _, _, _)| *sid == id)
                            .cloned()
                            .unwrap_or_else(|| {
                                subjects
                                    .first()
                                    .expect("fixture subject")
                                    .clone()
                            })
                    };
                    let (status, body) = if first_line.starts_with("GET /me") {
                        (200, r#"{"username":"u"}"#.to_owned())
                    } else if first_line.contains("/search/subjects") {
                        c_search.fetch_add(1, Ordering::SeqCst);
                        let lower = req
                            .split(">=")
                            .nth(1)
                            .map(|v| v.chars().take(10).collect::<String>())
                            .unwrap_or_default();
                        let id = routes
                            .iter()
                            .find(|(bound, _)| lower.as_str() < bound.as_str())
                            .map(|(_, id)| *id)
                            .unwrap_or_else(|| {
                                routes.last().expect("fixture route").1
                            });
                        let (_, sorts, _, _) = find_subject(id);
                        (
                            200,
                            format!(
                                r#"{{"total":1,"data":[{{"id":{id},"name":"Show","name_cn":"Show","date":"{}","rank":10}}]}}"#,
                                phase2_date_of(
                                    *sorts.first().expect("fixture sort")
                                )
                            ),
                        )
                    } else if first_line.starts_with("PATCH") {
                        let id = subject_of(&first_line);
                        let (_, _, patch_status, _) = find_subject(id);
                        if let Ok(mut bodies) = c_patch.lock() {
                            bodies.push((id, req.clone()));
                        }
                        (patch_status, String::new())
                    } else if first_line.matches("/subjects/").count() >= 2 {
                        (200, "[]".to_owned())
                    } else if first_line.contains("/collections/")
                        && first_line.contains("/episodes")
                    {
                        (200, r#"{"total":0,"data":[]}"#.to_owned())
                    } else if first_line.contains("/collections/") {
                        (200, r#"{"type":3}"#.to_owned())
                    } else if first_line.contains("/episodes")
                        || first_line.contains("/subject/")
                    {
                        // v0 episodes list, or legacy subject-large
                        // fallback for the same subject.
                        let id = subject_of(&first_line);
                        let (_, sorts, _, episodes_status) = find_subject(id);
                        if episodes_status != 200 {
                            (episodes_status, r#"{"title":"boom"}"#.to_owned())
                        } else {
                            let param = |name: &str| -> usize {
                                first_line
                                    .split(&format!("{name}="))
                                    .nth(1)
                                    .and_then(|v| {
                                        v.chars()
                                            .take_while(|c| c.is_ascii_digit())
                                            .collect::<String>()
                                            .parse()
                                            .ok()
                                    })
                                    .unwrap_or(0)
                            };
                            let limit = param("limit").max(1);
                            let offset = param("offset");
                            let all: Vec<String> = sorts
                                .iter()
                                .map(|sort| {
                                    format!(
                                        r#"{{"id":{},"sort":{sort}.0,"ep":{sort}.0,"name":"E{sort}","name_cn":"","airdate":"{}"}}"#,
                                        id * 1000 + *sort as u64,
                                        phase2_date_of(*sort)
                                    )
                                })
                                .collect();
                            let page: Vec<&String> =
                                all.iter().skip(offset).take(limit).collect();
                            (
                                200,
                                format!(
                                    r#"{{"total":{},"data":[{}]}}"#,
                                    all.len(),
                                    page.iter()
                                        .map(|s| s.as_str())
                                        .collect::<Vec<_>>()
                                        .join(",")
                                ),
                            )
                        }
                    } else if first_line.contains("/subjects/") {
                        let id = subject_of(&first_line);
                        let (_, sorts, _, _) = find_subject(id);
                        (
                            200,
                            format!(
                                r#"{{"id":{id},"name":"Show","name_cn":"Show","date":"{}"}}"#,
                                phase2_date_of(
                                    *sorts.first().expect("fixture sort")
                                )
                            ),
                        )
                    } else {
                        (200, "{}".to_owned())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        Ok((format!("http://{addr}"), search_count, patch_bodies))
    }

    fn phase2_entries(eps: &[PlaybackData]) -> Vec<super::SyncEntry<'_>> {
        eps.iter()
            .map(|d| super::SyncEntry {
                stop_sec: 1200,
                progress: 100.0,
                completed: true,
                played_marked: true,
                data: d,
            })
            .collect()
    }

    fn phase2_eps(range: std::ops::RangeInclusive<i64>) -> Vec<PlaybackData> {
        range
            .map(|idx| {
                let mut d = PlaybackData {
                    server: etlp_core::Server::Plex,
                    netloc: "plex.local:32400".into(),
                    item_type: "Episode".into(),
                    item_id: format!("ep-{idx}"),
                    series_id: "series-1".into(),
                    series_name: "Show".into(),
                    media_title: format!("Show E{idx}"),
                    season_number: Some(1),
                    index: Some(idx),
                    premiere_date: Some(phase2_date_of(idx)),
                    ..Default::default()
                };
                d.genres.push("Animation".into());
                d
            })
            .collect()
    }

    fn phase2_state() -> (crate::state::SharedState, tempfile::TempDir) {
        let (state, dir) = crate::state::test_helpers::test_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.bangumi.enabled = true;
            cfg.bangumi.username = "u".into();
            cfg.bangumi.access_token = "t".into();
            cfg.bangumi.enable_host = "plex.local:32400".into();
            cfg.bangumi.title_search_fallback = true;
            cfg.bangumi.history_follow_media_server = true;
            cfg.bangumi.mark_watching = false;
            cfg.bangumi.auto_mark_subject_watched = false;
            cfg.bangumi.genres = String::new();
        }
        (state, dir)
    }

    #[tokio::test]
    async fn sync_bangumi_phase2_failed_anchor_claimable_by_split_cour()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::Ordering;
        // Split-cour false positive: E13 heuristically matches
        // subject 100's episode list (sort 13, same date) but
        // belongs to subject 200 (sorts 13-14). Subject 100's
        // PATCH fails; E13 must stay in pending (excluded as an
        // anchor, not deleted) so subject 200, opened by E14, can
        // still claim it in the same settlement. Anchor E15 ->
        // subject 300.
        let (url, search_count, patch_bodies) = spawn_phase2_subjects_mock(
            vec![
                (100, (1..=13).collect(), 500, 200),
                (200, vec![13, 14], 204, 200),
                (300, vec![15], 204, 200),
            ],
            vec![
                ("2024-03-25".to_owned(), 100),
                ("2024-04-05".to_owned(), 200),
                ("9999-01-01".to_owned(), 300),
            ],
        )
        .await?;
        let (state, _dir) = phase2_state();
        let eps = phase2_eps(1..=15);
        let entries = phase2_entries(&eps);
        let mut r = super::SyncBatchReport::default();
        super::sync_bangumi_with_base_urls(
            &state,
            &entries,
            &mut r,
            &super::capture_settlement_snapshot(&state),
            &url,
            &url,
            false,
        )
        .await;
        let bodies = patch_bodies.lock().unwrap().clone();
        let patch_for = |id: u64| {
            bodies
                .iter()
                .filter(|(sid, _)| *sid == id)
                .map(|(_, b)| b.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(patch_for(100).len(), 1, "failed PATCH must not repeat");
        let b_patches = patch_for(200);
        assert_eq!(b_patches.len(), 1, "split-cour subject must process");
        assert!(
            b_patches
                .first()
                .expect("subject 200 patch")
                .contains("200013"),
            "E13 must remain claimable by subject 200: {}",
            b_patches.first().expect("subject 200 patch")
        );
        assert!(
            b_patches
                .first()
                .expect("subject 200 patch")
                .contains("200014"),
            "E14 must be marked by subject 200: {}",
            b_patches.first().expect("subject 200 patch")
        );
        assert_eq!(patch_for(300).len(), 1);
        // Phase 1 E15, Phase 2 E1 (100), E14 (200): excluded
        // E2-E13 anchors repeat no search.
        assert_eq!(search_count.load(Ordering::SeqCst), 3);
        Ok(())
    }

    #[tokio::test]
    async fn sync_bangumi_phase2_probe_cursor_progresses_past_skip_head()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::Ordering;
        // Non-negative-cache skip head: title fallback off, so
        // E1-E140 resolve Skipped every settlement (no negative
        // cache written). Only E141-E142 (subject 200) and the
        // anchors E143-E145 (subject 300) have user mappings.
        // Without rotation every settlement re-probes E1-E64 and
        // subject 200 starves behind the resolve-skip cap; with
        // the probe cursor the tail is reached within
        // ceil(140/64) settlements. Degraded-unmatched and
        // unknown-matched-set failed subjects take the same
        // resolve-skip + cursor path.
        let (url, search_count, patch_bodies) = spawn_phase2_subjects_mock(
            vec![
                (200, vec![141, 142], 204, 200),
                (300, vec![143, 144, 145], 204, 200),
            ],
            vec![("9999-01-01".to_owned(), 300)],
        )
        .await?;
        let (state, _dir) = phase2_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.bangumi.title_search_fallback = false;
            cfg.bangumi.subject_map = vec![
                "tmdb:12345|type:tv|S1E141~S1E142 -> bgm:200".into(),
                "tmdb:12345|type:tv|S1E143~S1E145 -> bgm:300".into(),
            ];
        }
        let patch_count = |id: u64| {
            patch_bodies
                .lock()
                .unwrap()
                .iter()
                .filter(|(sid, _)| *sid == id)
                .count()
        };
        for round in 1..=3 {
            // Each settlement anchors on a newly watched episode
            // (E143, E144, E145 -> subject 300); the played head
            // stays pending behind the skip cap.
            let mut eps = phase2_eps(1..=(142 + round));
            for d in &mut eps {
                d.provider_ids.insert("Tmdb".into(), "12345".into());
            }
            let entries = phase2_entries(&eps);
            let mut r = super::SyncBatchReport::default();
            super::sync_bangumi_with_base_urls(
                &state,
                &entries,
                &mut r,
                &super::capture_settlement_snapshot(&state),
                &url,
                &url,
                false,
            )
            .await;
            if round < 3 {
                assert_eq!(
                    patch_count(200),
                    0,
                    "round {round}: cap stops before the tail"
                );
            }
            if round == 1 {
                // Pin the Phase 2 Skipped cursor mark.
                assert_eq!(
                    state.bangumi_probe_cursor(
                        &super::bangumi_tv_probe_cursor_key(
                            eps.first().expect("fixture episode")
                        )
                    ),
                    Some(64),
                    "Phase 2 Skipped anchors must rotate the cursor"
                );
            }
        }
        assert_eq!(
            patch_count(200),
            1,
            "probe cursor must reach the tail by round 3"
        );
        assert_eq!(
            search_count.load(Ordering::SeqCst),
            0,
            "Skipped/mapped resolves issue no search"
        );
        Ok(())
    }

    #[tokio::test]
    async fn sync_bangumi_phase1_skip_does_not_reset_probe_cursor()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::Ordering;
        // High-anchor shape: E1-E140 resolve Skipped, E141-E142
        // map to subject 200, and the Phase 1 anchor E143 (the
        // highest completed episode) also resolves Skipped every
        // settlement. If Phase 1 persisted the probe cursor it
        // would reset rotation to E143 each settlement, Phase 2
        // would wrap and re-probe E1-E64 forever, and subject
        // 200 would starve. The local Phase 1 skip set must also
        // stop Phase 2 re-resolving E143 (which would mark the
        // cursor 143 in Phase 2).
        let (url, search_count, patch_bodies) = spawn_phase2_subjects_mock(
            vec![(200, vec![141, 142], 204, 200)],
            vec![("9999-01-01".to_owned(), 200)],
        )
        .await?;
        let (state, _dir) = phase2_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.bangumi.title_search_fallback = false;
            cfg.bangumi.subject_map =
                vec!["tmdb:12345|type:tv|S1E141~S1E142 -> bgm:200".into()];
        }
        let patch200 = || {
            patch_bodies
                .lock()
                .unwrap()
                .iter()
                .filter(|(sid, _)| *sid == 200)
                .count()
        };
        let mut eps = phase2_eps(1..=143);
        for d in &mut eps {
            d.provider_ids.insert("Tmdb".into(), "12345".into());
        }
        let cursor_key = super::bangumi_tv_probe_cursor_key(
            eps.first().expect("fixture episode"),
        );
        for round in 1..=3 {
            let entries = phase2_entries(&eps);
            let mut r = super::SyncBatchReport::default();
            super::sync_bangumi_with_base_urls(
                &state,
                &entries,
                &mut r,
                &super::capture_settlement_snapshot(&state),
                &url,
                &url,
                false,
            )
            .await;
            if round < 3 {
                assert_eq!(
                    patch200(),
                    0,
                    "round {round}: cap stops before the tail"
                );
            }
        }
        assert_eq!(
            patch200(),
            1,
            "rotation must reach the tail despite the Phase 1 skip"
        );
        // Round 3 wraps after the tail: E129-E140 skip, E141
        // processes, E143 is excluded by the local Phase 1
        // skip set, then selection wraps to E1 and re-probes until
        // the 64 resolve-skip cap (12 + 52). Cursor 52 pins the
        // local skip: re-resolving E143 in Phase 2 would mark
        // 143 and end at 51.
        assert_eq!(
            state.bangumi_probe_cursor(&cursor_key),
            Some(52),
            "Phase 1 anchor must not be re-probed in Phase 2"
        );
        assert_eq!(search_count.load(Ordering::SeqCst), 0);

        // Low-episode replay shape: cursor already ahead at 128,
        // the settlement anchor is a replayed E1 resolving
        // Skipped. Phase 1 must not write the cursor back to 1.
        state.mark_bangumi_probed(&cursor_key, 128);
        let entries = phase2_entries(eps.get(..1).expect("fixture episode"));
        let mut r = super::SyncBatchReport::default();
        super::sync_bangumi_with_base_urls(
            &state,
            &entries,
            &mut r,
            &super::capture_settlement_snapshot(&state),
            &url,
            &url,
            false,
        )
        .await;
        assert_eq!(
            state.bangumi_probe_cursor(&cursor_key),
            Some(128),
            "Phase 1 skip must not persist the probe cursor"
        );
        Ok(())
    }

    #[tokio::test]
    async fn sync_bangumi_phase2_failed_subject_skip_rotates_cursor()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::Ordering;
        // Unknown matched set: E1-E72 map to subject 100, whose
        // episode list only covers sorts 1-70 and whose PATCH
        // always 500s. E1 processes and fails; E2-E70 are known
        // matched anchors and skip before resolve, but E71-E72
        // did not match the episode list, so they resolve to the
        // failed subject and skip after resolve. Pin that skip's
        // cursor mark: deleting it leaves the cursor unset.
        let (url, search_count, patch_bodies) = spawn_phase2_subjects_mock(
            vec![
                (100, (1..=70).collect(), 500, 200),
                (300, vec![73], 204, 200),
            ],
            vec![("9999-01-01".to_owned(), 300)],
        )
        .await?;
        let (state, _dir) = phase2_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.bangumi.title_search_fallback = false;
            cfg.bangumi.subject_map = vec![
                "tmdb:12345|type:tv|S1E1~S1E72 -> bgm:100".into(),
                "tmdb:12345|type:tv|S1E73~S1E73 -> bgm:300".into(),
            ];
        }
        let mut eps = phase2_eps(1..=73);
        for d in &mut eps {
            d.provider_ids.insert("Tmdb".into(), "12345".into());
        }
        let entries = phase2_entries(&eps);
        let mut r = super::SyncBatchReport::default();
        super::sync_bangumi_with_base_urls(
            &state,
            &entries,
            &mut r,
            &super::capture_settlement_snapshot(&state),
            &url,
            &url,
            false,
        )
        .await;
        assert_eq!(
            state.bangumi_probe_cursor(&super::bangumi_tv_probe_cursor_key(
                eps.first().expect("fixture episode")
            )),
            Some(72),
            "failed-subject resolve-skips must rotate the cursor"
        );
        assert_eq!(search_count.load(Ordering::SeqCst), 0);
        let bodies = patch_bodies.lock().unwrap();
        assert_eq!(
            bodies.iter().filter(|(sid, _)| *sid == 100).count(),
            1,
            "failed PATCH must not repeat"
        );
        assert_eq!(bodies.iter().filter(|(sid, _)| *sid == 300).count(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn sync_bangumi_phase2_unconsumed_head_rotates_cursor()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::Ordering;
        // Matched-but-unconsumed head: E1-E140 each map to a
        // distinct subject whose only episode (sort 999) matches
        // no pending index, so every anchor resolves, consumes
        // nothing, and writes no negative cache. Without cursor
        // rotation each settlement re-probes E1-E64 behind the
        // processed cap and subject 200 (E141-E142) starves.
        let mut subjects: Vec<(u64, Vec<i64>, u16, u16)> = (1..=140)
            .map(|idx| (1000 + idx as u64, vec![999], 204, 200))
            .collect();
        subjects.push((200, vec![141, 142], 204, 200));
        subjects.push((300, vec![143, 144, 145], 204, 200));
        let (url, search_count, patch_bodies) = spawn_phase2_subjects_mock(
            subjects,
            vec![("9999-01-01".to_owned(), 300)],
        )
        .await?;
        let (state, _dir) = phase2_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.bangumi.title_search_fallback = false;
            let mut map: Vec<String> = (1..=140)
                .map(|idx| {
                    format!(
                        "tmdb:12345|type:tv|S1E{idx}~S1E{idx} -> bgm:{}",
                        1000 + idx
                    )
                })
                .collect();
            map.push("tmdb:12345|type:tv|S1E141~S1E142 -> bgm:200".into());
            map.push("tmdb:12345|type:tv|S1E143~S1E145 -> bgm:300".into());
            cfg.bangumi.subject_map = map;
        }
        let patch200 = || {
            patch_bodies
                .lock()
                .unwrap()
                .iter()
                .filter(|(sid, _)| *sid == 200)
                .count()
        };
        for round in 1..=3 {
            let mut eps = phase2_eps(1..=(142 + round));
            for d in &mut eps {
                d.provider_ids.insert("Tmdb".into(), "12345".into());
            }
            let entries = phase2_entries(&eps);
            let mut r = super::SyncBatchReport::default();
            super::sync_bangumi_with_base_urls(
                &state,
                &entries,
                &mut r,
                &super::capture_settlement_snapshot(&state),
                &url,
                &url,
                false,
            )
            .await;
            if round < 3 {
                assert_eq!(
                    patch200(),
                    0,
                    "round {round}: processed cap stops before the tail"
                );
                // Exact rotation boundary: 64 unconsumed anchors
                // processed per round, cursor at the last one.
                assert_eq!(
                    state.bangumi_probe_cursor(
                        &super::bangumi_tv_probe_cursor_key(
                            eps.first().expect("fixture episode")
                        )
                    ),
                    Some(64 * round),
                    "round {round}: unconsumed rotation boundary"
                );
            }
        }
        assert_eq!(
            patch200(),
            1,
            "unconsumed anchors must rotate the cursor to the tail"
        );
        assert_eq!(search_count.load(Ordering::SeqCst), 0);
        Ok(())
    }

    #[tokio::test]
    async fn sync_bangumi_phase1_excluded_anchor_claimable_after_open()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::Ordering;
        // Claim-after-open: pending {E1, E142, E143}, cursor at
        // 142, Phase 1 anchor E143 resolves Skipped. Phase 2
        // selection first reaches E143 (after the cursor); it
        // must be excluded from selection, not deleted from
        // pending, so when selection wraps and E142 opens
        // subject 200 (episode list covers sorts 142-143), E143
        // is still claimable in the same settlement.
        let (url, search_count, patch_bodies) = spawn_phase2_subjects_mock(
            vec![(300, vec![1], 204, 200), (200, vec![142, 143], 204, 200)],
            vec![("9999-01-01".to_owned(), 200)],
        )
        .await?;
        let (state, _dir) = phase2_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.bangumi.title_search_fallback = false;
            cfg.bangumi.subject_map = vec![
                "tmdb:12345|type:tv|S1E1~S1E1 -> bgm:300".into(),
                "tmdb:12345|type:tv|S1E142~S1E142 -> bgm:200".into(),
            ];
        }
        let mut eps: Vec<PlaybackData> = [1, 142, 143]
            .into_iter()
            .flat_map(|idx| phase2_eps(idx..=idx))
            .collect();
        for d in &mut eps {
            d.provider_ids.insert("Tmdb".into(), "12345".into());
        }
        state.mark_bangumi_probed(
            &super::bangumi_tv_probe_cursor_key(
                eps.first().expect("fixture episode"),
            ),
            142,
        );
        let entries = phase2_entries(&eps);
        let mut r = super::SyncBatchReport::default();
        super::sync_bangumi_with_base_urls(
            &state,
            &entries,
            &mut r,
            &super::capture_settlement_snapshot(&state),
            &url,
            &url,
            false,
        )
        .await;
        let bodies = patch_bodies.lock().unwrap().clone();
        let patch_for = |id: u64| {
            bodies
                .iter()
                .filter(|(sid, _)| *sid == id)
                .map(|(_, b)| b.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(patch_for(300).len(), 1);
        let b_patches = patch_for(200);
        assert_eq!(b_patches.len(), 1, "subject 200 must process");
        assert!(
            b_patches
                .first()
                .expect("subject 200 patch")
                .contains("200143"),
            "Phase 1 excluded E143 must remain claimable: {}",
            b_patches.first().expect("subject 200 patch")
        );
        assert_eq!(search_count.load(Ordering::SeqCst), 0);
        Ok(())
    }

    #[tokio::test]
    async fn sync_bangumi_phase1_degraded_unmatched_keeps_cursor()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::Ordering;
        // Low-episode replay, Unmatched arm: cursor already
        // ahead at 128, the settlement anchor is a replayed E1
        // resolving degraded-unmatched (legacy fallback, no
        // negative cache). Phase 1 must not persist the cursor
        // (writing 1 would reset rotation), and the local
        // exclusion must stop Phase 2 re-resolving E1 (a second
        // legacy search, cursor marked 1 in Phase 2).
        let (url, legacy_hits, _related) =
            spawn_bangumi_degraded_mock("legacy_unmatched").await?;
        let (state, _dir) = phase2_state();
        let mut eps = phase2_eps(1..=1);
        for d in &mut eps {
            d.series_name = "RootShow".into();
            d.premiere_date = Some("2024-05-15".into());
        }
        let cursor_key = super::bangumi_tv_probe_cursor_key(
            eps.first().expect("fixture episode"),
        );
        state.mark_bangumi_probed(&cursor_key, 128);
        let entries = phase2_entries(&eps);
        let mut r = super::SyncBatchReport::default();
        super::sync_bangumi_with_base_urls(
            &state,
            &entries,
            &mut r,
            &super::capture_settlement_snapshot(&state),
            &url,
            &url,
            false,
        )
        .await;
        assert_eq!(
            legacy_hits.load(Ordering::SeqCst),
            1,
            "Phase 2 must not re-probe the Phase 1 unmatched anchor"
        );
        assert_eq!(
            state.bangumi_probe_cursor(&cursor_key),
            Some(128),
            "Phase 1 unmatched must not persist the probe cursor"
        );
        assert!(
            !state.is_bangumi_unmatched(&super::bangumi_tv_unmatched_key(
                eps.first().expect("fixture episode"),
                1,
                false
            )),
            "degraded unmatched must not be negative-cached"
        );
        Ok(())
    }

    #[tokio::test]
    async fn sync_bangumi_phase2_consumed_error_heads_rotate_under_cap()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::Ordering;
        // Consumed and error families: E1-E140 each map to a
        // distinct subject consuming (204) or failing (500) its
        // single episode. Neither outcome rotates the cursor
        // per anchor, so without cap-pressure marking each
        // settlement re-processes E1-E64 behind the processed
        // cap and subject 200 (E141-E142) starves. Marking the
        // last processed anchor only when the cap truncates
        // Phase 2 with eligible pending remaining reaches the
        // tail within ceil(140/64) settlements.
        for (patch_status, label) in [(204u16, "consumed"), (500, "error")] {
            let mut subjects: Vec<(u64, Vec<i64>, u16, u16)> = (1..=140)
                .map(|idx| (1000 + idx as u64, vec![idx], patch_status, 200))
                .collect();
            subjects.push((200, vec![141, 142], 204, 200));
            subjects.push((300, vec![143, 144, 145], 204, 200));
            let (url, search_count, patch_bodies) = spawn_phase2_subjects_mock(
                subjects,
                vec![("9999-01-01".to_owned(), 300)],
            )
            .await?;
            let (state, _dir) = phase2_state();
            if let Ok(mut cfg) = state.config.write() {
                cfg.bangumi.title_search_fallback = false;
                let mut map: Vec<String> = (1..=140)
                    .map(|idx| {
                        format!(
                            "tmdb:12345|type:tv|S1E{idx}~S1E{idx} -> bgm:{}",
                            1000 + idx
                        )
                    })
                    .collect();
                map.push("tmdb:12345|type:tv|S1E141~S1E142 -> bgm:200".into());
                map.push("tmdb:12345|type:tv|S1E143~S1E145 -> bgm:300".into());
                cfg.bangumi.subject_map = map;
            }
            let patch200 = || {
                patch_bodies
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(sid, _)| *sid == 200)
                    .count()
            };
            for round in 1..=3 {
                let mut eps = phase2_eps(1..=(142 + round));
                for d in &mut eps {
                    d.provider_ids.insert("Tmdb".into(), "12345".into());
                }
                let entries = phase2_entries(&eps);
                let mut r = super::SyncBatchReport::default();
                super::sync_bangumi_with_base_urls(
                    &state,
                    &entries,
                    &mut r,
                    &super::capture_settlement_snapshot(&state),
                    &url,
                    &url,
                    false,
                )
                .await;
                if round < 3 {
                    assert_eq!(
                        patch200(),
                        0,
                        "{label} round {round}: cap stops before the tail"
                    );
                    assert_eq!(
                        state.bangumi_probe_cursor(
                            &super::bangumi_tv_probe_cursor_key(
                                eps.first().expect("fixture episode")
                            )
                        ),
                        Some(64 * round),
                        "{label} round {round}: cap-pressure mark must \
                         record the last processed anchor"
                    );
                }
            }
            assert_eq!(
                patch200(),
                1,
                "{label} head must rotate to the tail by round 3"
            );
            assert_eq!(search_count.load(Ordering::SeqCst), 0, "{label}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn sync_bangumi_phase2_unconsumed_same_subject_rotates()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::Ordering;
        // Same-subject unconsumed head: E1-E140 all map to one
        // subject whose only episode (sort 999) matches no
        // pending index. Every anchor must advance rotation
        // (per-anchor unconsumed mark and/or the cap-pressure
        // mark), not just the first anchor that registers the
        // subject as unconsumed; otherwise each settlement
        // re-probes from near the head and subject 200 starves.
        let (url, search_count, patch_bodies) = spawn_phase2_subjects_mock(
            vec![
                (1000, vec![999], 204, 200),
                (200, vec![141, 142], 204, 200),
                (300, vec![143, 144, 145], 204, 200),
            ],
            vec![("9999-01-01".to_owned(), 300)],
        )
        .await?;
        let (state, _dir) = phase2_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.bangumi.title_search_fallback = false;
            cfg.bangumi.subject_map = vec![
                "tmdb:12345|type:tv|S1E1~S1E140 -> bgm:1000".into(),
                "tmdb:12345|type:tv|S1E141~S1E142 -> bgm:200".into(),
                "tmdb:12345|type:tv|S1E143~S1E145 -> bgm:300".into(),
            ];
        }
        let patch200 = || {
            patch_bodies
                .lock()
                .unwrap()
                .iter()
                .filter(|(sid, _)| *sid == 200)
                .count()
        };
        for round in 1..=3 {
            let mut eps = phase2_eps(1..=(142 + round));
            for d in &mut eps {
                d.provider_ids.insert("Tmdb".into(), "12345".into());
            }
            let entries = phase2_entries(&eps);
            let mut r = super::SyncBatchReport::default();
            super::sync_bangumi_with_base_urls(
                &state,
                &entries,
                &mut r,
                &super::capture_settlement_snapshot(&state),
                &url,
                &url,
                false,
            )
            .await;
            if round < 3 {
                assert_eq!(
                    patch200(),
                    0,
                    "round {round}: processed cap stops before the tail"
                );
                assert_eq!(
                    state.bangumi_probe_cursor(
                        &super::bangumi_tv_probe_cursor_key(
                            eps.first().expect("fixture episode")
                        )
                    ),
                    Some(64 * round),
                    "round {round}: unconsumed anchors must rotate \
                     the cursor to the cap boundary"
                );
            }
        }
        assert_eq!(
            patch200(),
            1,
            "same-subject unconsumed head must reach the tail"
        );
        assert_eq!(search_count.load(Ordering::SeqCst), 0);
        Ok(())
    }

    #[tokio::test]
    async fn sync_bangumi_unconsumed_completed_episode_reports_unmatched()
    -> Result<(), Box<dyn std::error::Error>> {
        // Subject resolves but its episode list matches no pending
        // index: the completed episode must surface as unmatched
        // (not silently drop), and the guard must roll back so a
        // second settlement retries instead of throttling.
        let (url, _search, _related) =
            spawn_sync_bangumi_mock(true, true).await?;
        let (state, _dir) = crate::state::test_helpers::test_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.bangumi.enabled = true;
            cfg.bangumi.username = "u".into();
            cfg.bangumi.access_token = "t".into();
            cfg.bangumi.enable_host = "plex.local:32400".into();
            cfg.bangumi.title_search_fallback = true;
            cfg.bangumi.history_follow_media_server = true;
            cfg.bangumi.mark_watching = false;
            cfg.bangumi.auto_mark_subject_watched = false;
            cfg.bangumi.genres = String::new();
            // User-pinned mapping resolves the subject without episode
            // validation, so process_backfill_collection can still
            // consume none of the pending indices.
            cfg.bangumi.subject_map =
                vec!["tmdb:12345|type:tv|S1 -> bgm:100".into()];
        }
        let mut d = PlaybackData {
            server: etlp_core::Server::Plex,
            netloc: "plex.local:32400".into(),
            item_type: "Episode".into(),
            item_id: "ep-1".into(),
            series_id: "series-1".into(),
            series_name: "AbortShow".into(),
            media_title: "AbortShow E1".into(),
            season_number: Some(1),
            index: Some(1),
            premiere_date: Some("2024-05-01".into()),
            ..Default::default()
        };
        d.genres.push("Animation".into());
        d.provider_ids.insert("Tmdb".into(), "12345".into());
        let entries = [super::SyncEntry {
            stop_sec: 1200,
            progress: 100.0,
            completed: true,
            played_marked: true,
            data: &d,
        }];
        for round in 0..2 {
            let mut r = super::SyncBatchReport::default();
            super::sync_bangumi_with_base_urls(
                &state,
                &entries,
                &mut r,
                &super::capture_settlement_snapshot(&state),
                &url,
                &url,
                false,
            )
            .await;
            let summary = r.into_summary();
            assert!(
                matches!(
                    summary.items.first().and_then(|i| i.results.first()).map(|x| &x.outcome),
                    Some(crate::sync_notify::SyncOutcome::Failed { reason, url, open_mapping: false, .. })
                        if reason == crate::sync_notify::REASON_EPISODE_UNMATCHED
                            && url.as_deref() == Some("https://bgm.tv/subject/100")
                ),
                "round {round}: unconsumed completed episode must report unmatched: {summary:?}"
            );
        }
        // Both rounds reporting proves guard rollback + no negative
        // cache: a committed MAX-window guard (or a negative-cache
        // hit) would make the second settlement skip silently.
        Ok(())
    }

    /// Local deviation (v13): a legacy settlement whose token now
    /// belongs to another Bangumi account (`/me` username differs
    /// from the configured name the legacy fingerprint bound) is
    /// skipped before any search/mark request, with a visible
    /// failure instead of marking the wrong account.
    #[tokio::test]
    async fn sync_bangumi_legacy_identity_mismatch_skips()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::Ordering;
        // Mock /me answers {"username":"u"}.
        let (url, search, _related) =
            spawn_sync_bangumi_mock(false, false).await?;
        let (state, _dir) = crate::state::test_helpers::test_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.bangumi.enabled = true;
            cfg.bangumi.username = "mallory".into();
            cfg.bangumi.access_token = "tok".into();
            cfg.bangumi.enable_host = "plex.local:32400".into();
            cfg.bangumi.title_search_fallback = true;
            cfg.bangumi.genres = String::new();
        }
        let mut d = PlaybackData {
            server: etlp_core::Server::Plex,
            netloc: "plex.local:32400".into(),
            item_type: "Episode".into(),
            item_id: "ep-1".into(),
            series_id: "series-1".into(),
            series_name: "AbortShow".into(),
            media_title: "AbortShow E1".into(),
            season_number: Some(1),
            index: Some(1),
            premiere_date: Some("2024-05-01".into()),
            ..Default::default()
        };
        d.genres.push("Animation".into());
        let entries = [super::SyncEntry {
            stop_sec: 1200,
            progress: 100.0,
            completed: true,
            played_marked: true,
            data: &d,
        }];
        let mut r = super::SyncBatchReport::default();
        super::sync_bangumi_with_base_urls(
            &state,
            &entries,
            &mut r,
            &super::capture_settlement_snapshot(&state),
            &url,
            &url,
            true,
        )
        .await;
        assert_eq!(
            search.load(Ordering::SeqCst),
            0,
            "identity mismatch must skip before any search"
        );
        let summary = r.into_summary();
        assert!(
            matches!(
                summary.items.first().and_then(|i| i.results.first()).map(|x| &x.outcome),
                Some(crate::sync_notify::SyncOutcome::Failed { reason, .. })
                    if reason == "账号已变更，已跳过同步"
            ),
            "mismatch must surface as a visible failure: {summary:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn sync_bangumi_legacy_identity_trims_configured_username()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::Ordering;
        // Mock /me answers {"username":"u"}; configured name has
        // stray whitespace and must not fail closed (v14).
        let (url, search, _related) =
            spawn_sync_bangumi_mock(false, false).await?;
        let (state, _dir) = crate::state::test_helpers::test_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.bangumi.enabled = true;
            cfg.bangumi.username = " u ".into();
            cfg.bangumi.access_token = "tok".into();
            cfg.bangumi.enable_host = "plex.local:32400".into();
            cfg.bangumi.title_search_fallback = true;
            cfg.bangumi.genres = String::new();
        }
        let mut d = PlaybackData {
            server: etlp_core::Server::Plex,
            netloc: "plex.local:32400".into(),
            item_type: "Episode".into(),
            item_id: "ep-1".into(),
            series_id: "series-1".into(),
            series_name: "AbortShow".into(),
            media_title: "AbortShow E1".into(),
            season_number: Some(1),
            index: Some(1),
            premiere_date: Some("2024-05-01".into()),
            ..Default::default()
        };
        d.genres.push("Animation".into());
        let entries = [super::SyncEntry {
            stop_sec: 1200,
            progress: 100.0,
            completed: true,
            played_marked: true,
            data: &d,
        }];
        let mut r = super::SyncBatchReport::default();
        super::sync_bangumi_with_base_urls(
            &state,
            &entries,
            &mut r,
            &super::capture_settlement_snapshot(&state),
            &url,
            &url,
            true,
        )
        .await;
        assert!(
            search.load(Ordering::SeqCst) > 0,
            "trimmed username match must proceed to search"
        );
        Ok(())
    }

    #[test]
    fn group_bangumi_error_url_boundaries_are_honest() {
        let mut provider_ids = std::collections::BTreeMap::new();
        provider_ids.insert("Tmdb".to_owned(), "12345".to_owned());
        let data = PlaybackData {
            item_type: "Episode".into(),
            series_name: "铁旅！邂逅铁道少女".into(),
            season_number: Some(1),
            index: Some(9),
            ..Default::default()
        };

        // 1. Plain search timeout gets clean series_title (no S1) + search URL (no split search_url).
        let mut r_search = super::SyncBatchReport::default();
        r_search.group_mut(&data).push_bangumi_search_error(
            "请求超时",
            &provider_ids,
            Some(1),
        );
        let s_search = r_search.into_summary();
        assert!(matches!(
            s_search.items.first().and_then(|i| i.results.first()).map(|r| &r.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed { target_title, url, open_mapping, search_url, .. })
                if target_title == "铁旅！邂逅铁道少女"
                    && !open_mapping
                    && search_url.is_none()
                    && url.as_deref().is_some_and(|u| u.starts_with("https://bgm.tv/subject_search/") && u.ends_with("?cat=2"))
        ));

        // 2. Real HTTP 404 (REASON_UNMATCHED) routes to open_mapping with url=None and search_url populated.
        let mut r_404 = super::SyncBatchReport::default();
        r_404.group_mut(&data).push_bangumi_search_error(
            crate::sync_notify::REASON_UNMATCHED,
            &provider_ids,
            Some(1),
        );
        let s_404 = r_404.into_summary();
        assert!(matches!(
            s_404
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|r| &r.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed {
                url: None,
                open_mapping: true,
                search_url: Some(su),
                ..
            }) if su == "https://bgm.tv/subject_search/%E9%93%81%E6%97%85%EF%BC%81%E9%82%82%E9%80%85%E9%93%81%E9%81%93%E5%B0%91%E5%A5%B3?cat=2"
        ));

        // 3. open_mapping + search timeout keeps url=None so mapping jump wins, while exposing search_url.
        let mut r_mixed = super::SyncBatchReport::default();
        let g = r_mixed.group_mut(&data);
        g.push_bangumi_unmatched(&provider_ids, Some(1));
        g.push_bangumi_search_error("请求超时", &provider_ids, Some(1));
        let s_mixed = r_mixed.into_summary();
        assert!(matches!(
            s_mixed.items.first().and_then(|i| i.results.first()).map(|r| &r.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed { url: None, open_mapping: true, reason, search_url: Some(su), .. })
                if reason.contains("未匹配到条目")
                    && reason.contains("请求超时")
                    && su == "https://bgm.tv/subject_search/%E9%93%81%E6%97%85%EF%BC%81%E9%82%82%E9%80%85%E9%93%81%E9%81%93%E5%B0%91%E5%A5%B3?cat=2"
        ));

        // 4. verify_token / series_lookup_err via push_bangumi_error stay non-clickable.
        let mut r_plain = super::SyncBatchReport::default();
        r_plain.group_mut(&data).push_bangumi_error("认证已过期");
        let s_plain = r_plain.into_summary();
        assert!(matches!(
            s_plain
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|r| &r.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed {
                url: None,
                open_mapping: false,
                search_url: None,
                ..
            })
        ));

        // 5. open_mapping with empty or path-traversal series titles omits search_url.
        for bad_title in ["", "   ", ".", ".."] {
            let bad_data = PlaybackData {
                item_type: "Episode".into(),
                series_name: bad_title.into(),
                media_title: bad_title.into(),
                season_number: Some(1),
                index: Some(1),
                ..Default::default()
            };
            let mut r_bad = super::SyncBatchReport::default();
            r_bad
                .group_mut(&bad_data)
                .push_bangumi_unmatched(&provider_ids, Some(1));
            let s_bad = r_bad.into_summary();
            assert!(
                matches!(
                    s_bad
                        .items
                        .first()
                        .and_then(|i| i.results.first())
                        .map(|r| &r.outcome),
                    Some(crate::sync_notify::SyncOutcome::Failed {
                        url: None,
                        open_mapping: true,
                        search_url: None,
                        ..
                    })
                ),
                "expected search_url=None for bad title {bad_title:?}"
            );
        }
    }

    #[test]
    fn trakt_outcome_title_is_clean_series_title_without_season_suffix() {
        use crate::sync_notify::{SyncOutcome, SyncPlatform};

        let data = PlaybackData {
            item_type: "Episode".into(),
            series_name: "Demo Show".into(),
            season_number: Some(1),
            index: Some(1),
            ..Default::default()
        };
        let mut report = super::SyncBatchReport::default();
        {
            let tg = report.group_mut(&data).trakt_mut();
            tg.current_eps.push(1);
        }
        let summary = report.into_summary();
        let record = summary.items.first().expect("record");
        assert_eq!(record.series_title, "Demo Show");
        assert_eq!(record.title, "Demo Show S1");
        assert_eq!(record.season_label.as_deref(), Some("S1"));
        let trakt = record
            .results
            .iter()
            .find(|r| r.platform == SyncPlatform::Trakt)
            .expect("trakt result");
        assert!(matches!(
            &trakt.outcome,
            SyncOutcome::Succeeded {
                target_title,
                current_summary,
                ..
            } if target_title == "Demo Show" && current_summary == "E1"
        ));
    }

    #[test]
    fn trakt_unmatched_omits_bangumi_mapping_hint() {
        let data = PlaybackData {
            item_type: "Episode".into(),
            series_name: "Demo Show".into(),
            season_number: Some(1),
            index: Some(1),
            ..Default::default()
        };

        // 1. Trakt not_found (`unmatched = true`) uses clean Trakt reason.
        let mut r_unmatched = super::SyncBatchReport::default();
        r_unmatched.group_mut(&data).trakt_mut().unmatched = true;
        let s_unmatched = r_unmatched.into_summary();
        assert!(matches!(
            s_unmatched
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|r| &r.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed {
                reason,
                open_mapping: false,
                search_url: None,
                ..
            }) if reason == crate::sync_notify::REASON_TRAKT_UNMATCHED
                && !reason.contains("ID 映射")
        ));

        // 2. A stray classified 404 (auth/history endpoint) reaching the
        // Trakt report demotes to a plain request failure; only
        // resolve-not-found may claim unmatched.
        let mut r_404 = super::SyncBatchReport::default();
        r_404
            .group_mut(&data)
            .trakt_mut()
            .push_error(crate::sync_notify::REASON_UNMATCHED);
        let s_404 = r_404.into_summary();
        assert!(matches!(
            s_404
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|r| &r.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed {
                reason,
                open_mapping: false,
                ..
            }) if reason == crate::sync_notify::REASON_REQUEST_FAILED
                && !reason.contains("ID 映射")
        ));

        // 2b. Resolve-not-found is the unmatched source: both the
        // three-state NotFound and a resolve-site 404 classification.
        assert_eq!(
            super::ShowTargetResolution::NotFound.failure_reason(),
            Some(crate::sync_notify::REASON_TRAKT_UNMATCHED)
        );
        assert_eq!(
            super::trakt_resolve_failure_reason(
                crate::sync_notify::REASON_UNMATCHED
            ),
            crate::sync_notify::REASON_TRAKT_UNMATCHED
        );
        assert_eq!(super::trakt_resolve_failure_reason("请求超时"), "请求超时");

        // 3. Account-mismatch reason is not rewritten to unmatched.
        let mut r_acct = super::SyncBatchReport::default();
        r_acct
            .group_mut(&data)
            .trakt_mut()
            .push_error("账号已变更，已跳过同步");
        let s_acct = r_acct.into_summary();
        assert!(matches!(
            s_acct
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|r| &r.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed { reason, .. })
                if reason == "账号已变更，已跳过同步"
        ));
    }

    #[tokio::test]
    async fn bangumi_write_phase_404_routes_to_mapping_split_pill()
    -> Result<(), Box<dyn std::error::Error>> {
        let proxy = etlp_sync::SyncProxy::new(None, None, false);
        let api = etlp_sync::BangumiApi::new(
            "u",
            "t",
            false,
            "http://127.0.0.1:9",
            etlp_sync::new_bgm_read_cache(),
            proxy,
        )?;
        let data = PlaybackData {
            item_type: "Episode".into(),
            series_name: "铁旅！邂逅铁道少女".into(),
            season_number: Some(1),
            index: Some(1),
            ..Default::default()
        };
        let mut provider_ids = std::collections::BTreeMap::new();
        provider_ids.insert("Tmdb".to_owned(), "12345".to_owned());

        // 1. Pure write-phase 404 routes to open_mapping + search_url (no dead subject link).
        let mut r_404 = super::SyncBatchReport::default();
        r_404
            .group_mut(&data)
            .record_bangumi_subject_error(
                &api,
                999999,
                "铁旅！邂逅铁道少女",
                crate::sync_notify::REASON_UNMATCHED,
                &provider_ids,
                Some(1),
            )
            .await;
        let s_404 = r_404.into_summary();
        assert_eq!(s_404.items.first().map(|i| i.results.len()), Some(1));
        assert!(matches!(
            s_404
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|r| &r.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed {
                target_title,
                reason,
                url: None,
                open_mapping: true,
                mapping_hint: Some(hint),
                search_url: Some(su),
            }) if target_title == "铁旅！邂逅铁道少女"
                && reason == crate::sync_notify::REASON_UNMATCHED
                && hint == "tmdb:12345|type:tv|S1 -> bgm:"
                && su.starts_with("https://bgm.tv/subject_search/")
                && su.ends_with("?cat=2")
        ));

        // 2. Write-phase 404 after prior progress stays Partial with working subject URL.
        let mut r_partial = super::SyncBatchReport::default();
        {
            let sr = r_partial.group_mut(&data).bangumi_subject_mut(590553);
            sr.target_title = "已有中文标题".to_owned();
            sr.current_eps.push(1);
        }
        r_partial
            .group_mut(&data)
            .record_bangumi_subject_error(
                &api,
                590553,
                "铁旅！邂逅铁道少女",
                crate::sync_notify::REASON_UNMATCHED,
                &provider_ids,
                Some(1),
            )
            .await;
        let s_partial = r_partial.into_summary();
        assert!(matches!(
            s_partial
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|r| &r.outcome),
            Some(crate::sync_notify::SyncOutcome::Partial {
                target_title,
                url: Some(url),
                reason,
                ..
            }) if target_title == "已有中文标题"
                && url == "https://bgm.tv/subject/590553"
                // Confirmed subject: the 404 demotes, no mapping promise.
                && reason == crate::sync_notify::REASON_REQUEST_FAILED
        ));
        assert_eq!(s_partial.items.first().map(|i| i.results.len()), Some(1));

        // 3. Non-404 write-phase error keeps direct subject URL (open_mapping=false).
        let mut r_timeout = super::SyncBatchReport::default();
        r_timeout
            .group_mut(&data)
            .record_bangumi_subject_error(
                &api,
                590553,
                "铁旅！邂逅铁道少女",
                "请求超时",
                &provider_ids,
                Some(1),
            )
            .await;
        let s_timeout = r_timeout.into_summary();
        assert!(matches!(
            s_timeout
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|r| &r.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed {
                reason,
                url: Some(url),
                open_mapping: false,
                search_url: None,
                ..
            }) if reason == "请求超时" && url == "https://bgm.tv/subject/590553"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn bangumi_404_then_success_revokes_stale_group_unmatched()
    -> Result<(), Box<dyn std::error::Error>> {
        let proxy = etlp_sync::SyncProxy::new(None, None, false);
        let api = etlp_sync::BangumiApi::new(
            "u",
            "t",
            false,
            "http://127.0.0.1:9",
            etlp_sync::new_bgm_read_cache(),
            proxy,
        )?;
        let data = PlaybackData {
            item_type: "Episode".into(),
            series_name: "Demo Show".into(),
            season_number: Some(1),
            index: Some(1),
            ..Default::default()
        };
        let mut provider_ids = std::collections::BTreeMap::new();
        provider_ids.insert("Tmdb".to_owned(), "12345".to_owned());

        // 404 first, then the same subject succeeds: only Succeeded.
        // Without aggregation revocation a stale Failed(open_mapping)
        // would sit beside it (2 results).
        let mut r = super::SyncBatchReport::default();
        r.group_mut(&data)
            .record_bangumi_subject_error(
                &api,
                100,
                "Demo Show",
                crate::sync_notify::REASON_UNMATCHED,
                &provider_ids,
                Some(1),
            )
            .await;
        r.group_mut(&data)
            .bangumi_subject_mut(100)
            .current_eps
            .push(1);
        let summary = r.into_summary();
        assert_eq!(summary.items.first().map(|i| i.results.len()), Some(1));
        assert!(matches!(
            summary
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|x| &x.outcome),
            Some(crate::sync_notify::SyncOutcome::Succeeded { url, .. })
                if url.as_deref() == Some("https://bgm.tv/subject/100")
        ));

        // Reverse order (success, then 404): one Partial, demoted
        // reason, no group Failed.
        let mut r_rev = super::SyncBatchReport::default();
        r_rev
            .group_mut(&data)
            .bangumi_subject_mut(100)
            .current_eps
            .push(1);
        r_rev
            .group_mut(&data)
            .record_bangumi_subject_error(
                &api,
                100,
                "Demo Show",
                crate::sync_notify::REASON_UNMATCHED,
                &provider_ids,
                Some(1),
            )
            .await;
        let s_rev = r_rev.into_summary();
        assert_eq!(s_rev.items.first().map(|i| i.results.len()), Some(1));
        assert!(matches!(
            s_rev
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|x| &x.outcome),
            Some(crate::sync_notify::SyncOutcome::Partial { reason, .. })
                if reason == crate::sync_notify::REASON_REQUEST_FAILED
        ));

        // 404 for subject 100, success of a *different* subject: the
        // group Failed(open_mapping) stays.
        let mut r_diff = super::SyncBatchReport::default();
        r_diff
            .group_mut(&data)
            .record_bangumi_subject_error(
                &api,
                100,
                "Demo Show",
                crate::sync_notify::REASON_UNMATCHED,
                &provider_ids,
                Some(1),
            )
            .await;
        r_diff
            .group_mut(&data)
            .bangumi_subject_mut(200)
            .current_eps
            .push(1);
        let s_diff = r_diff.into_summary();
        assert_eq!(s_diff.items.first().map(|i| i.results.len()), Some(2));
        assert!(s_diff.items.first().is_some_and(|i| {
            i.results.iter().any(|x| {
                matches!(
                    &x.outcome,
                    crate::sync_notify::SyncOutcome::Failed {
                        open_mapping: true,
                        ..
                    }
                )
            })
        }));

        // Unattributed unmatched (search/movie) is never revoked by
        // a subject success.
        let mut r_unattr = super::SyncBatchReport::default();
        r_unattr
            .group_mut(&data)
            .push_bangumi_unmatched(&provider_ids, Some(1));
        r_unattr
            .group_mut(&data)
            .bangumi_subject_mut(100)
            .current_eps
            .push(1);
        let s_unattr = r_unattr.into_summary();
        assert_eq!(s_unattr.items.first().map(|i| i.results.len()), Some(2));

        // Two attributed 404s, only one later succeeds: Failed stays.
        let mut r_two = super::SyncBatchReport::default();
        for subject_id in [100_u64, 200] {
            r_two
                .group_mut(&data)
                .record_bangumi_subject_error(
                    &api,
                    subject_id,
                    "Demo Show",
                    crate::sync_notify::REASON_UNMATCHED,
                    &provider_ids,
                    Some(1),
                )
                .await;
        }
        r_two
            .group_mut(&data)
            .bangumi_subject_mut(100)
            .current_eps
            .push(1);
        let s_two = r_two.into_summary();
        assert_eq!(s_two.items.first().map(|i| i.results.len()), Some(2));
        assert!(s_two.items.first().is_some_and(|i| {
            i.results.iter().any(|x| {
                matches!(
                    &x.outcome,
                    crate::sync_notify::SyncOutcome::Failed {
                        open_mapping: true,
                        reason,
                        ..
                    } if reason == crate::sync_notify::REASON_UNMATCHED
                )
            })
        }));

        // Prior subject errors migrate to the group on 404 (one
        // entry, both reasons, mapping entry present). Removing the
        // migration would drop the timeout from the reason.
        let mut r_mig = super::SyncBatchReport::default();
        r_mig
            .group_mut(&data)
            .bangumi_subject_mut(100)
            .push_error("请求超时");
        r_mig
            .group_mut(&data)
            .record_bangumi_subject_error(
                &api,
                100,
                "Demo Show",
                crate::sync_notify::REASON_UNMATCHED,
                &provider_ids,
                Some(1),
            )
            .await;
        let s_mig = r_mig.into_summary();
        assert_eq!(s_mig.items.first().map(|i| i.results.len()), Some(1));
        assert!(matches!(
            s_mig
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|x| &x.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed {
                reason,
                open_mapping: true,
                search_url: Some(_),
                ..
            }) if *reason
                == format!(
                    "请求超时 / {}",
                    crate::sync_notify::REASON_UNMATCHED
                )
        ));

        // Migration + later success: unmatched and its mapping entry
        // are revoked, the migrated timeout remains as its own
        // Failed beside the Succeeded.
        let mut r_mig_ok = super::SyncBatchReport::default();
        r_mig_ok
            .group_mut(&data)
            .bangumi_subject_mut(100)
            .push_error("请求超时");
        r_mig_ok
            .group_mut(&data)
            .record_bangumi_subject_error(
                &api,
                100,
                "Demo Show",
                crate::sync_notify::REASON_UNMATCHED,
                &provider_ids,
                Some(1),
            )
            .await;
        r_mig_ok
            .group_mut(&data)
            .bangumi_subject_mut(100)
            .current_eps
            .push(1);
        let s_mig_ok = r_mig_ok.into_summary();
        assert_eq!(s_mig_ok.items.first().map(|i| i.results.len()), Some(2));
        assert!(s_mig_ok.items.first().is_some_and(|i| {
            i.results.iter().any(|x| {
                matches!(
                    &x.outcome,
                    crate::sync_notify::SyncOutcome::Failed {
                        reason,
                        open_mapping: false,
                        search_url: None,
                        ..
                    } if reason == "请求超时"
                )
            })
        }));

        // Two attributed 404s, both later succeed: fully revoked,
        // only the two Succeeded entries remain.
        let mut r_both = super::SyncBatchReport::default();
        for subject_id in [100_u64, 200] {
            r_both
                .group_mut(&data)
                .record_bangumi_subject_error(
                    &api,
                    subject_id,
                    "Demo Show",
                    crate::sync_notify::REASON_UNMATCHED,
                    &provider_ids,
                    Some(1),
                )
                .await;
            r_both
                .group_mut(&data)
                .bangumi_subject_mut(subject_id)
                .current_eps
                .push(1);
        }
        let s_both = r_both.into_summary();
        assert_eq!(s_both.items.first().map(|i| i.results.len()), Some(2));
        assert!(s_both.items.first().is_some_and(|i| {
            i.results.iter().all(|x| {
                matches!(
                    x.outcome,
                    crate::sync_notify::SyncOutcome::Succeeded { .. }
                )
            })
        }));

        // Attributed + unattributed unmatched coexist: the subject
        // success must not revoke the unattributed half, and the
        // surviving Failed carries the mapping hint.
        let mut r_mix = super::SyncBatchReport::default();
        r_mix
            .group_mut(&data)
            .push_bangumi_unmatched(&provider_ids, Some(1));
        r_mix
            .group_mut(&data)
            .record_bangumi_subject_error(
                &api,
                100,
                "Demo Show",
                crate::sync_notify::REASON_UNMATCHED,
                &provider_ids,
                Some(1),
            )
            .await;
        r_mix
            .group_mut(&data)
            .bangumi_subject_mut(100)
            .current_eps
            .push(1);
        let s_mix = r_mix.into_summary();
        assert_eq!(s_mix.items.first().map(|i| i.results.len()), Some(2));
        assert!(s_mix.items.first().is_some_and(|i| {
            i.results.iter().any(|x| {
                matches!(
                    &x.outcome,
                    crate::sync_notify::SyncOutcome::Failed {
                        open_mapping: true,
                        mapping_hint: Some(hint),
                        ..
                    } if hint == "tmdb:12345|type:tv|S1 -> bgm:"
                )
            })
        }));

        // Revocation + unconsumed: the group unmatched is revoked
        // by the subject's backfill-only already-watched evidence,
        // and the unconsumed completed episode stays visible as
        // its own Failed instead of being deduped into silence.
        let mut r_unc = super::SyncBatchReport::default();
        r_unc
            .group_mut(&data)
            .record_bangumi_subject_error(
                &api,
                100,
                "Demo Show",
                crate::sync_notify::REASON_UNMATCHED,
                &provider_ids,
                Some(1),
            )
            .await;
        r_unc
            .group_mut(&data)
            .bangumi_subject_mut(100)
            .backfill_already_watched_eps
            .push(1);
        r_unc.group_mut(&data).push_bangumi_unconsumed(100);
        let s_unc = r_unc.into_summary();
        assert_eq!(s_unc.items.first().map(|i| i.results.len()), Some(1));
        assert!(matches!(
            s_unc
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|x| &x.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed {
                reason,
                open_mapping: false,
                ..
            }) if reason == crate::sync_notify::REASON_EPISODE_UNMATCHED
        ));

        // Surviving group unmatched dedupes the subject unconsumed
        // error at aggregation: one Failed total.
        let mut r_dedup = super::SyncBatchReport::default();
        r_dedup
            .group_mut(&data)
            .push_bangumi_unmatched(&provider_ids, Some(1));
        r_dedup.group_mut(&data).push_bangumi_unconsumed(100);
        let s_dedup = r_dedup.into_summary();
        assert_eq!(s_dedup.items.first().map(|i| i.results.len()), Some(1));
        Ok(())
    }

    #[tokio::test]
    async fn bangumi_resolve_404_migrates_prior_subject_errors()
    -> Result<(), Box<dyn std::error::Error>> {
        let proxy = etlp_sync::SyncProxy::new(None, None, false);
        let api = etlp_sync::BangumiApi::new(
            "u",
            "t",
            false,
            "http://127.0.0.1:9",
            etlp_sync::new_bgm_read_cache(),
            proxy,
        )?;
        let data = PlaybackData {
            item_type: "Episode".into(),
            series_name: "Demo Show".into(),
            season_number: Some(1),
            index: Some(1),
            ..Default::default()
        };
        let provider_ids = std::collections::BTreeMap::new();
        let resolve_404 = || etlp_sync::BangumiResolveError {
            error: etlp_sync::SyncError::Api {
                status: 404,
                body: String::new(),
            },
            locked_subject: Some(etlp_sync::LockedSubjectHint {
                subject_id: 100,
                title: "Demo Show".into(),
            }),
        };

        // Prior subject error + resolve 404: one group Failed with
        // both reasons, not a subject Failed beside a group Failed.
        let mut r = super::SyncBatchReport::default();
        r.group_mut(&data)
            .bangumi_subject_mut(100)
            .push_error("请求超时");
        r.group_mut(&data)
            .record_bangumi_resolve_error(
                &api,
                &resolve_404(),
                &provider_ids,
                Some(1),
            )
            .await;
        let summary = r.into_summary();
        assert_eq!(summary.items.first().map(|i| i.results.len()), Some(1));
        assert!(matches!(
            summary
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|x| &x.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed {
                reason,
                open_mapping: true,
                ..
            }) if *reason
                == format!(
                    "请求超时 / {}",
                    crate::sync_notify::REASON_UNMATCHED
                )
        ));

        // Confirmed subject + resolve 404: subject entry kept,
        // reason demoted, no mapping route.
        let mut r_ok = super::SyncBatchReport::default();
        r_ok.group_mut(&data)
            .bangumi_subject_mut(100)
            .current_eps
            .push(1);
        r_ok.group_mut(&data)
            .record_bangumi_resolve_error(
                &api,
                &resolve_404(),
                &provider_ids,
                Some(1),
            )
            .await;
        let s_ok = r_ok.into_summary();
        assert_eq!(s_ok.items.first().map(|i| i.results.len()), Some(1));
        assert!(matches!(
            s_ok.items
                .first()
                .and_then(|i| i.results.first())
                .map(|x| &x.outcome),
            Some(crate::sync_notify::SyncOutcome::Partial { reason, .. })
                if reason == crate::sync_notify::REASON_REQUEST_FAILED
        ));
        Ok(())
    }

    #[tokio::test]
    async fn bangumi_confirmed_subject_404_not_misrouted_to_mapping()
    -> Result<(), Box<dyn std::error::Error>> {
        let proxy = etlp_sync::SyncProxy::new(None, None, false);
        let api = etlp_sync::BangumiApi::new(
            "u",
            "t",
            false,
            "http://127.0.0.1:9",
            etlp_sync::new_bgm_read_cache(),
            proxy,
        )?;
        let data = PlaybackData {
            item_type: "Episode".into(),
            series_name: "Demo Show".into(),
            season_number: Some(1),
            index: Some(3),
            ..Default::default()
        };
        let mut provider_ids = std::collections::BTreeMap::new();
        provider_ids.insert("Tmdb".to_owned(), "12345".to_owned());
        let season_completed: std::collections::HashSet<i64> =
            [3].into_iter().collect();

        // Backfill-only already-watched: consumed history episodes,
        // nothing marked, current episode not among them. Silent
        // without an error (no outcome at all)...
        let bf_already = super::BackfillCollectionResult {
            consumed_indices: vec![1, 2],
            marked_indices: Vec::new(),
            failed_indices: Vec::new(),
            already_watched_indices: Vec::new(),
            collection_confirmed: false,
            error: None,
        };
        let mut r_silent = super::SyncBatchReport::default();
        r_silent
            .group_mut(&data)
            .record_bangumi_backfill(
                &api,
                100,
                "Demo Show",
                &bf_already,
                &season_completed,
            )
            .await;
        assert!(r_silent.into_summary().items.is_empty());

        // ...but a following 404 keeps the subject entry (Failed
        // with subject URL, demoted reason) instead of routing to
        // mapping. Dropping backfill_already_watched_eps from the
        // guard would flip this to open_mapping.
        let mut r_bf = super::SyncBatchReport::default();
        r_bf.group_mut(&data)
            .record_bangumi_backfill(
                &api,
                100,
                "Demo Show",
                &bf_already,
                &season_completed,
            )
            .await;
        r_bf.group_mut(&data)
            .record_bangumi_subject_error(
                &api,
                100,
                "Demo Show",
                crate::sync_notify::REASON_UNMATCHED,
                &provider_ids,
                Some(1),
            )
            .await;
        let s_bf = r_bf.into_summary();
        assert_eq!(s_bf.items.first().map(|i| i.results.len()), Some(1));
        assert!(matches!(
            s_bf.items
                .first()
                .and_then(|i| i.results.first())
                .map(|x| &x.outcome),
            Some(crate::sync_notify::SyncOutcome::Failed {
                reason,
                url: Some(url),
                open_mapping: false,
                ..
            }) if reason == crate::sync_notify::REASON_REQUEST_FAILED
                && url == "https://bgm.tv/subject/100"
        ));

        // Current-session already-watched + 404: Partial showing the
        // watched side, demoted reason.
        let mut r_cur = super::SyncBatchReport::default();
        r_cur
            .group_mut(&data)
            .bangumi_subject_mut(100)
            .already_watched_eps
            .push(3);
        r_cur
            .group_mut(&data)
            .record_bangumi_subject_error(
                &api,
                100,
                "Demo Show",
                crate::sync_notify::REASON_UNMATCHED,
                &provider_ids,
                Some(1),
            )
            .await;
        let s_cur = r_cur.into_summary();
        assert_eq!(s_cur.items.first().map(|i| i.results.len()), Some(1));
        assert!(matches!(
            s_cur
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|x| &x.outcome),
            Some(crate::sync_notify::SyncOutcome::Partial {
                reason,
                episodes_summary,
                ..
            }) if reason == crate::sync_notify::REASON_REQUEST_FAILED
                && episodes_summary == "E3"
        ));

        // Movie already-watched + Stage-7 404: Partial, demoted.
        let movie = PlaybackData {
            item_type: "Movie".into(),
            media_title: "Demo Movie".into(),
            ..Default::default()
        };
        let mut r_movie = super::SyncBatchReport::default();
        r_movie
            .group_mut(&movie)
            .bangumi_subject_mut(100)
            .movie_already_watched = true;
        r_movie
            .group_mut(&movie)
            .record_bangumi_subject_error(
                &api,
                100,
                "Demo Movie",
                crate::sync_notify::REASON_UNMATCHED,
                &provider_ids,
                None,
            )
            .await;
        let s_movie = r_movie.into_summary();
        assert_eq!(s_movie.items.first().map(|i| i.results.len()), Some(1));
        assert!(matches!(
            s_movie
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|x| &x.outcome),
            Some(crate::sync_notify::SyncOutcome::Partial {
                reason,
                episodes_summary,
                ..
            }) if reason == crate::sync_notify::REASON_REQUEST_FAILED
                && episodes_summary == "电影"
        ));

        // Chunked partial success at report level: 100 backfill
        // episodes marked, then the next chunk's 404. Partial with
        // demoted reason; the guard sees the marked progress.
        let bf_chunked = super::BackfillCollectionResult {
            consumed_indices: (1..=100).collect(),
            marked_indices: (1..=100).collect(),
            failed_indices: Vec::new(),
            already_watched_indices: Vec::new(),
            collection_confirmed: false,
            error: Some(crate::sync_notify::REASON_UNMATCHED),
        };
        let completed_101: std::collections::HashSet<i64> =
            [101].into_iter().collect();
        let mut r_chunk = super::SyncBatchReport::default();
        r_chunk
            .group_mut(&data)
            .record_bangumi_backfill(
                &api,
                100,
                "Demo Show",
                &bf_chunked,
                &completed_101,
            )
            .await;
        r_chunk
            .group_mut(&data)
            .record_bangumi_subject_error(
                &api,
                100,
                "Demo Show",
                crate::sync_notify::REASON_UNMATCHED,
                &provider_ids,
                Some(1),
            )
            .await;
        let s_chunk = r_chunk.into_summary();
        assert_eq!(s_chunk.items.first().map(|i| i.results.len()), Some(1));
        assert!(matches!(
            s_chunk
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|x| &x.outcome),
            Some(crate::sync_notify::SyncOutcome::Partial {
                reason,
                backfill_count: 100,
                ..
            }) if reason == crate::sync_notify::REASON_REQUEST_FAILED
        ));

        // Prior error + confirmed progress + 404: errors stay on the
        // subject (no migration to a group entry).
        let mut r_prev = super::SyncBatchReport::default();
        {
            let sr = r_prev.group_mut(&data).bangumi_subject_mut(100);
            sr.current_eps.push(3);
            sr.push_error("请求超时");
        }
        r_prev
            .group_mut(&data)
            .record_bangumi_subject_error(
                &api,
                100,
                "Demo Show",
                crate::sync_notify::REASON_UNMATCHED,
                &provider_ids,
                Some(1),
            )
            .await;
        let s_prev = r_prev.into_summary();
        assert_eq!(s_prev.items.first().map(|i| i.results.len()), Some(1));
        assert!(matches!(
            s_prev
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|x| &x.outcome),
            Some(crate::sync_notify::SyncOutcome::Partial { reason, .. })
                if *reason
                    == format!(
                        "请求超时 / {}",
                        crate::sync_notify::REASON_REQUEST_FAILED
                    )
        ));
        Ok(())
    }

    #[tokio::test]
    async fn bangumi_backfill_over_100_partial_success_reaches_guard()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Subject 100 with 201 episodes (three candidate chunks);
        // the first PATCH succeeds, the second 404s, the third
        // chunk must never be attempted. Candidate chunking must
        // surface the first chunk's marked indices alongside the
        // error; a single all-candidates call would discard them
        // inside the sync layer's internal PATCH chunking. The
        // user-collection GET is memoized per settlement, so two
        // chunks cost one pagination pass, not two.
        let patch_calls = Arc::new(AtomicUsize::new(0));
        let patch_bg = Arc::clone(&patch_calls);
        let collection_gets = Arc::new(AtomicUsize::new(0));
        let collection_bg = Arc::clone(&collection_gets);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let patch_c = Arc::clone(&patch_bg);
                let collection_c = Arc::clone(&collection_bg);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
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
                        .starts_with("PATCH /users/-/collections/100/episodes")
                    {
                        if patch_c.fetch_add(1, Ordering::SeqCst) == 0 {
                            (204, String::new())
                        } else {
                            (404, r#"{"title":"Not Found"}"#.to_owned())
                        }
                    } else if first_line.starts_with("GET /episodes") {
                        let offset: usize = first_line
                            .split("offset=")
                            .nth(1)
                            .and_then(|v| {
                                v.split(|c: char| !c.is_ascii_digit())
                                    .next()
                                    .and_then(|d| d.parse().ok())
                            })
                            .unwrap_or(0);
                        let end = (offset + 100).min(201);
                        let eps: Vec<String> = (offset + 1..=end)
                            .map(|i| {
                                format!(
                                    r#"{{"id":{},"sort":{i}.0,"ep":{i}.0,"name":"E{i}","name_cn":"","airdate":"2024-01-01"}}"#,
                                    1000 + i
                                )
                            })
                            .collect();
                        (
                            200,
                            format!(
                                r#"{{"total":201,"data":[{}]}}"#,
                                eps.join(",")
                            ),
                        )
                    } else if first_line.contains("/collections/100/episodes") {
                        collection_c.fetch_add(1, Ordering::SeqCst);
                        (200, r#"{"total":0,"data":[]}"#.to_owned())
                    } else if first_line.contains("/collections/100") {
                        (200, r#"{"type":3}"#.to_owned())
                    } else {
                        (200, r#"{}"#.to_owned())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        let base_url = format!("http://{addr}");
        let proxy = etlp_sync::SyncProxy::new(None, None, false);
        let api = etlp_sync::BangumiApi::new(
            "u",
            "t",
            false,
            &base_url,
            etlp_sync::new_bgm_read_cache(),
            proxy.clone(),
        )?;
        let tmdb = etlp_sync::TmdbClient::new("k", &base_url, proxy)?;
        let mut pending: std::collections::BTreeMap<i64, Option<String>> =
            (1..=201).map(|i| (i, None)).collect();
        let mut touched = std::collections::HashSet::new();
        let bf_res = super::process_backfill_collection(
            &api,
            &tmdb,
            None,
            1,
            100,
            0,
            etlp_config::DatePreference::Emby,
            &std::collections::HashMap::new(),
            &mut pending,
            &mut touched,
        )
        .await;
        assert_eq!(patch_calls.load(Ordering::SeqCst), 2);
        assert_eq!(collection_gets.load(Ordering::SeqCst), 1);
        assert_eq!(bf_res.marked_indices.len(), 100);
        assert_eq!(bf_res.consumed_indices.len(), 100);
        assert_eq!(bf_res.error, Some(crate::sync_notify::REASON_UNMATCHED));
        assert_eq!(pending.len(), 101);
        assert_eq!(pending.keys().next(), Some(&101));
        assert!(touched.contains(&100));

        // The partial success reaches the report guard: Partial,
        // not a mapping-routed group Failed.
        let data = PlaybackData {
            item_type: "Episode".into(),
            series_name: "Demo Show".into(),
            season_number: Some(1),
            index: Some(201),
            ..Default::default()
        };
        let provider_ids = std::collections::BTreeMap::new();
        let completed: std::collections::HashSet<i64> =
            [201].into_iter().collect();
        let mut report = super::SyncBatchReport::default();
        report
            .group_mut(&data)
            .record_bangumi_backfill(
                &api,
                100,
                "Demo Show",
                &bf_res,
                &completed,
            )
            .await;
        report
            .group_mut(&data)
            .record_bangumi_subject_error(
                &api,
                100,
                "Demo Show",
                crate::sync_notify::REASON_UNMATCHED,
                &provider_ids,
                Some(1),
            )
            .await;
        let summary = report.into_summary();
        assert_eq!(summary.items.first().map(|i| i.results.len()), Some(1));
        assert!(matches!(
            summary
                .items
                .first()
                .and_then(|i| i.results.first())
                .map(|x| &x.outcome),
            Some(crate::sync_notify::SyncOutcome::Partial {
                reason,
                backfill_count: 100,
                ..
            }) if reason == crate::sync_notify::REASON_REQUEST_FAILED
        ));
        Ok(())
    }

    /// Minimal Bangumi mock: `handler` maps the request line to
    /// (status, JSON body). Returns the base URL.
    async fn spawn_bangumi_mock<F>(handler: F) -> String
    where
        F: Fn(&str) -> (u16, String) + Send + Sync + 'static,
    {
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let handler = Arc::new(handler);
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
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
                    let (status, body) = handler(first_line);
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: \
                         application/json\r\nContent-Length: {}\r\n\
                         Connection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn bangumi_legacy_backfill_tries_v0_episodes_once_per_pass()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // v0 episodes blackholes (504) and the legacy list serves
        // 201 episodes across three candidate chunks. The
        // precompute snapshot must make the v0 endpoint attempted
        // exactly once for the whole pass; re-fetching per chunk
        // would attempt it once per chunk (plus precompute)
        // before each cached legacy fallback.
        let v0_calls = Arc::new(AtomicUsize::new(0));
        let legacy_calls = Arc::new(AtomicUsize::new(0));
        let patch_calls = Arc::new(AtomicUsize::new(0));
        let (v0_bg, legacy_bg, patch_bg) = (
            Arc::clone(&v0_calls),
            Arc::clone(&legacy_calls),
            Arc::clone(&patch_calls),
        );
        let base_url = spawn_bangumi_mock(move |first_line| {
            if first_line.starts_with("PATCH /users/-/collections/100/episodes")
            {
                patch_bg.fetch_add(1, Ordering::SeqCst);
                (204, String::new())
            } else if first_line.starts_with("GET /episodes") {
                v0_bg.fetch_add(1, Ordering::SeqCst);
                (504, r#"{"title":"Gateway Timeout"}"#.to_owned())
            } else if first_line.starts_with("GET /subject/100") {
                legacy_bg.fetch_add(1, Ordering::SeqCst);
                let eps: Vec<String> = (1..=201)
                    .map(|i| {
                        format!(
                            r#"{{"id":{},"type":0,"sort":{i}.0,"name":"E{i}","name_cn":"","airdate":"2024-01-01"}}"#,
                            1000 + i
                        )
                    })
                    .collect();
                (
                    200,
                    format!(
                        r#"{{"id":100,"name":"Demo","name_cn":"","air_date":"2024-01-01","eps":[{}]}}"#,
                        eps.join(",")
                    ),
                )
            } else if first_line.contains("/collections/100/episodes") {
                (200, r#"{"total":0,"data":[]}"#.to_owned())
            } else if first_line.contains("/collections/100") {
                (200, r#"{"type":3}"#.to_owned())
            } else {
                (200, r#"{}"#.to_owned())
            }
        })
        .await;
        let proxy = etlp_sync::SyncProxy::new(None, None, false);
        let api = etlp_sync::BangumiApi::new(
            "u",
            "t",
            false,
            &base_url,
            etlp_sync::new_bgm_read_cache(),
            proxy.clone(),
        )?;
        let tmdb = etlp_sync::TmdbClient::new("k", &base_url, proxy)?;
        let mut pending: std::collections::BTreeMap<i64, Option<String>> =
            (1..=201).map(|i| (i, None)).collect();
        let mut touched = std::collections::HashSet::new();
        let bf_res = super::process_backfill_collection(
            &api,
            &tmdb,
            None,
            1,
            100,
            0,
            etlp_config::DatePreference::Emby,
            &std::collections::HashMap::new(),
            &mut pending,
            &mut touched,
        )
        .await;
        assert_eq!(v0_calls.load(Ordering::SeqCst), 1);
        assert_eq!(legacy_calls.load(Ordering::SeqCst), 1);
        assert_eq!(patch_calls.load(Ordering::SeqCst), 3);
        assert_eq!(bf_res.marked_indices.len(), 201);
        assert_eq!(bf_res.error, None);
        assert!(pending.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn bangumi_failed_chunk_evidence_blocks_mapping_route()
    -> Result<(), Box<dyn std::error::Error>> {
        // Subject 100: E1 already watched, E2 to mark, collection
        // exists, PATCH 404s. Subject 101: no already-watched,
        // collection exists, PATCH 404s. Both chunks proved the
        // subject exists before failing, so neither 404 may route
        // to ID Mapping; dropping the failed-chunk evidence flips
        // both to a group Failed with open_mapping.
        let base_url = spawn_bangumi_mock(move |first_line| {
            if first_line.starts_with("PATCH /users/-/collections/") {
                (404, r#"{"title":"Not Found"}"#.to_owned())
            } else if first_line.starts_with("GET /episodes")
                && first_line.contains("subject_id=101")
            {
                (
                    200,
                    r#"{"total":1,"data":[{"id":2001,"sort":1.0,"ep":1.0,"name":"E1","name_cn":"","airdate":"2024-01-01"}]}"#
                        .to_owned(),
                )
            } else if first_line.starts_with("GET /episodes") {
                (
                    200,
                    r#"{"total":2,"data":[{"id":1001,"sort":1.0,"ep":1.0,"name":"E1","name_cn":"","airdate":"2024-01-01"},{"id":1002,"sort":2.0,"ep":2.0,"name":"E2","name_cn":"","airdate":"2024-01-08"}]}"#
                        .to_owned(),
                )
            } else if first_line.contains("/collections/100/episodes") {
                (
                    200,
                    r#"{"total":2,"data":[{"type":2,"episode":{"id":1001,"sort":1.0,"ep":1.0,"date":"2024-01-01"}},{"type":0,"episode":{"id":1002,"sort":2.0,"ep":2.0,"date":"2024-01-08"}}]}"#
                        .to_owned(),
                )
            } else if first_line.contains("/collections/101/episodes") {
                (200, r#"{"total":0,"data":[]}"#.to_owned())
            } else if first_line.contains("/collections/") {
                (200, r#"{"type":3}"#.to_owned())
            } else {
                (200, r#"{}"#.to_owned())
            }
        })
        .await;
        let proxy = etlp_sync::SyncProxy::new(None, None, false);
        let api = etlp_sync::BangumiApi::new(
            "u",
            "t",
            false,
            &base_url,
            etlp_sync::new_bgm_read_cache(),
            proxy.clone(),
        )?;
        let tmdb = etlp_sync::TmdbClient::new("k", &base_url, proxy)?;
        let data = PlaybackData {
            item_type: "Episode".into(),
            series_name: "Demo Show".into(),
            season_number: Some(1),
            index: Some(2),
            ..Default::default()
        };
        let provider_ids = std::collections::BTreeMap::new();
        let completed: std::collections::HashSet<i64> =
            [2].into_iter().collect();

        for (subject_id, last_ep) in [(100_u64, 2_i64), (101, 1)] {
            let mut pending: std::collections::BTreeMap<i64, Option<String>> =
                (1..=last_ep).map(|i| (i, None)).collect();
            let mut touched = std::collections::HashSet::new();
            let bf_res = super::process_backfill_collection(
                &api,
                &tmdb,
                None,
                1,
                subject_id,
                0,
                etlp_config::DatePreference::Emby,
                &std::collections::HashMap::new(),
                &mut pending,
                &mut touched,
            )
            .await;
            assert_eq!(
                bf_res.error,
                Some(crate::sync_notify::REASON_UNMATCHED)
            );
            assert!(bf_res.consumed_indices.is_empty());
            assert!(bf_res.collection_confirmed);
            if subject_id == 100 {
                assert_eq!(bf_res.already_watched_indices, vec![1]);
            } else {
                assert!(bf_res.already_watched_indices.is_empty());
            }

            let mut report = super::SyncBatchReport::default();
            report
                .group_mut(&data)
                .record_bangumi_backfill(
                    &api,
                    subject_id,
                    "Demo Show",
                    &bf_res,
                    &completed,
                )
                .await;
            report
                .group_mut(&data)
                .record_bangumi_subject_error(
                    &api,
                    subject_id,
                    "Demo Show",
                    crate::sync_notify::REASON_UNMATCHED,
                    &provider_ids,
                    Some(1),
                )
                .await;
            let summary = report.into_summary();
            assert_eq!(summary.items.first().map(|i| i.results.len()), Some(1));
            assert!(matches!(
                summary
                    .items
                    .first()
                    .and_then(|i| i.results.first())
                    .map(|x| &x.outcome),
                Some(crate::sync_notify::SyncOutcome::Failed {
                    reason,
                    url: Some(url),
                    open_mapping: false,
                    ..
                }) if reason == crate::sync_notify::REASON_REQUEST_FAILED
                    && *url
                        == format!("https://bgm.tv/subject/{subject_id}")
            ));
        }
        Ok(())
    }

    // ── Local deviation P1-4 regression tests ──────────────────────────────

    #[test]
    fn bangumi_unmatched_keys_carry_user_dimension() {
        let base = PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: "emby.local:8096".into(),
            user_id: "user-a".into(),
            item_id: "movie-1".into(),
            series_id: "series-1".into(),
            season_number: Some(1),
            ..Default::default()
        };
        let other_user = PlaybackData {
            user_id: "user-b".into(),
            ..base.clone()
        };
        // Same item/series/episode, different account: keys must differ in
        // every key space so one account's unmatched cannot suppress
        // another's.
        assert_ne!(
            super::bangumi_movie_unmatched_key(&base),
            super::bangumi_movie_unmatched_key(&other_user)
        );
        assert_ne!(
            super::bangumi_tv_unmatched_key(&base, 3, false),
            super::bangumi_tv_unmatched_key(&other_user, 3, false)
        );
        assert_ne!(
            super::bangumi_tv_unmatched_key(&base, 3, true),
            super::bangumi_tv_unmatched_key(&other_user, 3, true)
        );
        // Server/scheme/netloc dimensions likewise.
        let other_host = PlaybackData {
            netloc: "other.local:8096".into(),
            ..base.clone()
        };
        assert_ne!(
            super::bangumi_tv_unmatched_key(&base, 3, false),
            super::bangumi_tv_unmatched_key(&other_host, 3, false)
        );
        let other_server = PlaybackData {
            server: Server::Jellyfin,
            ..base.clone()
        };
        assert_ne!(
            super::bangumi_tv_unmatched_key(&base, 3, false),
            super::bangumi_tv_unmatched_key(&other_server, 3, false)
        );
        // Watching and completed key spaces stay isolated.
        assert_ne!(
            super::bangumi_tv_unmatched_key(&base, 3, false),
            super::bangumi_tv_unmatched_key(&base, 3, true)
        );
    }

    /// Mock Bangumi for degraded-outcome tests. Modes:
    /// `legacy_unmatched` (v0 search 503, legacy root misses the episode,
    /// relation fetch 503), `legacy_matched`, `v0_matched`, `v0_unmatched`,
    /// `v0_matched_tmdb_500` / `v0_matched_tmdb_401` (Bangumi v0 matches,
    /// TMDB `/tv/*` enrichment fails transiently / on auth).
    /// Returns (base_url, legacy_search_hits, related_hits).
    async fn spawn_bangumi_degraded_mock(
        mode: &'static str,
    ) -> Result<
        (
            String,
            std::sync::Arc<std::sync::atomic::AtomicUsize>,
            std::sync::Arc<std::sync::atomic::AtomicUsize>,
        ),
        std::io::Error,
    > {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let legacy_hits = Arc::new(AtomicUsize::new(0));
        let related_hits = Arc::new(AtomicUsize::new(0));
        let legacy_bg = Arc::clone(&legacy_hits);
        let related_bg = Arc::clone(&related_hits);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let legacy_c = Arc::clone(&legacy_bg);
                let related_c = Arc::clone(&related_bg);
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
                    let legacy = mode.starts_with("legacy");
                    // Settlement window is anchored on 2024-05-15, direct
                    // resolve on 2024-05-01; legacy windowed search filters
                    // by air_date, so each mode carries its anchor date.
                    let anchor = if mode == "legacy_unmatched" {
                        "2024-05-15"
                    } else {
                        "2024-05-01"
                    };
                    let (status, body) = if mode.starts_with("v0_matched_tmdb_")
                        && first_line.contains("/tv/")
                    {
                        // TMDB enrichment down (500 transient / 401
                        // auth) while Bangumi v0 still matches.
                        let status =
                            if mode.ends_with("_401") { 401 } else { 500 };
                        (status, r#"{"status_message":"down"}"#.to_owned())
                    } else if first_line.starts_with("GET /me") {
                        (200, r#"{"username":"u"}"#.to_owned())
                    } else if first_line.contains("/search/subjects") {
                        if legacy {
                            (503, r#"{"title":"Unavailable"}"#.to_owned())
                        } else if mode == "v0_unmatched" {
                            (200, r#"{"total":0,"data":[]}"#.to_owned())
                        } else {
                            (
                                200,
                                format!(
                                    r#"{{"total":1,"data":[{{"id":100,"name":"RootShow","name_cn":"RootShow","date":"{anchor}","rank":10,"rating":{{"score":7.0}}}}]}}"#
                                ),
                            )
                        }
                    } else if first_line.contains("/search/subject/") {
                        legacy_c.fetch_add(1, Ordering::SeqCst);
                        (
                            200,
                            format!(
                                r#"{{"results":1,"list":[{{"id":100,"type":2,"name":"RootShow","name_cn":"RootShow","air_date":"{anchor}","rank":10,"rating":{{"score":7.0}}}}]}}"#
                            ),
                        )
                    } else if first_line.contains("/subjects/100/subjects") {
                        related_c.fetch_add(1, Ordering::SeqCst);
                        (503, r#"{"title":"Unavailable"}"#.to_owned())
                    } else if first_line.contains("/subjects/100") {
                        (
                            200,
                            format!(
                                r#"{{"id":100,"name":"RootShow","name_cn":"RootShow","date":"{anchor}"}}"#
                            ),
                        )
                    } else if first_line.contains("/episodes") {
                        (
                            200,
                            r#"{"total":1,"data":[{"id":1001,"sort":1.0,"ep":1.0,"name":"E1","name_cn":"","airdate":"2024-05-01"}]}"#
                                .to_owned(),
                        )
                    } else {
                        (200, r#"{}"#.to_owned())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        Ok((format!("http://{addr}"), legacy_hits, related_hits))
    }

    #[tokio::test]
    async fn degraded_unmatched_not_negative_cached_v0_unmatched_is()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::Ordering;

        let make_data = || {
            let mut d = PlaybackData {
                server: Server::Plex,
                scheme: "http".into(),
                netloc: "plex.local:32400".into(),
                user_id: "user-a".into(),
                item_type: "Episode".into(),
                item_id: "ep-1".into(),
                series_id: "series-1".into(),
                series_name: "RootShow".into(),
                media_title: "RootShow E1".into(),
                season_number: Some(1),
                index: Some(1),
                premiere_date: Some("2024-05-15".into()),
                ..Default::default()
            };
            d.genres.push("Animation".into());
            d
        };
        let configure = |state: &crate::state::SharedState| {
            if let Ok(mut cfg) = state.config.write() {
                cfg.bangumi.enabled = true;
                cfg.bangumi.username = "u".into();
                cfg.bangumi.access_token = "tok".into();
                cfg.bangumi.enable_host = "plex.local:32400".into();
                cfg.bangumi.title_search_fallback = true;
                cfg.bangumi.mark_watching = false;
                cfg.bangumi.auto_mark_subject_watched = false;
                cfg.bangumi.genres = String::new();
            }
        };
        let run = |state: crate::state::SharedState,
                   data: PlaybackData,
                   url: String| async move {
            let entries = [super::SyncEntry {
                stop_sec: 1200,
                progress: 100.0,
                completed: true,
                played_marked: true,
                data: &data,
            }];
            let mut report = super::SyncBatchReport::default();
            super::sync_bangumi_with_base_urls(
                &state,
                &entries,
                &mut report,
                &super::capture_settlement_snapshot(&state),
                &url,
                &url,
                false,
            )
            .await;
            data
        };

        // Degraded unmatched (legacy root + relation 503 root-only):
        // no negative-cache entry, single legacy search + relation request.
        let (url, legacy_hits, related_hits) =
            spawn_bangumi_degraded_mock("legacy_unmatched").await?;
        let (state, _dir) = crate::state::test_helpers::test_state();
        configure(&state);
        let data = run(state.clone(), make_data(), url).await;
        assert_eq!(legacy_hits.load(Ordering::SeqCst), 1);
        assert_eq!(related_hits.load(Ordering::SeqCst), 1);
        assert!(
            !state.is_bangumi_unmatched(&super::bangumi_tv_unmatched_key(
                &data, 1, false
            )),
            "degraded unmatched must not be negative-cached"
        );

        // Pure-v0 unmatched (empty search): negative cache still written.
        let (url, _legacy, _related) =
            spawn_bangumi_degraded_mock("v0_unmatched").await?;
        let (state, _dir) = crate::state::test_helpers::test_state();
        configure(&state);
        let data = run(state.clone(), make_data(), url).await;
        assert!(
            state.is_bangumi_unmatched(&super::bangumi_tv_unmatched_key(
                &data, 1, false
            )),
            "v0 unmatched must still be negative-cached"
        );
        Ok(())
    }

    #[tokio::test]
    async fn degraded_matched_not_persisted_v0_matched_is()
    -> Result<(), Box<dyn std::error::Error>> {
        for (mode, expect_persisted) in
            [("legacy_matched", false), ("v0_matched", true)]
        {
            let (url, _legacy, _related) =
                spawn_bangumi_degraded_mock(mode).await?;
            let proxy = etlp_sync::SyncProxy::new(None, None, false);
            let api = etlp_sync::BangumiApi::new(
                "u",
                "tok",
                false,
                &url,
                etlp_sync::new_bgm_read_cache(),
                proxy.clone(),
            )?;
            let tmdb = etlp_sync::TmdbClient::new("k", &url, proxy)?;
            let mut data = PlaybackData {
                item_type: "Episode".into(),
                item_id: "ep-1".into(),
                series_id: "series-1".into(),
                series_name: "RootShow".into(),
                season_number: Some(1),
                index: Some(1),
                ..Default::default()
            };
            data.genres.push("Animation".into());
            let dir = std::env::temp_dir().join(format!(
                "etlp-degraded-persist-{}-{mode}",
                std::process::id()
            ));
            let _ = std::fs::create_dir_all(&dir);
            let cache_path = dir.join("bangumi_subjects.json");
            let _ = std::fs::remove_file(&cache_path);
            let mut cache = etlp_sync::SubjectCache::default();
            let mut scrape_cache =
                etlp_sync::bangumi_web::ScrapeCache::default();
            let mut diag = crate::sync_notify::BangumiSyncDiagnostic::default();
            let res = super::resolve_bangumi_subject(
                &api,
                &tmdb,
                &data,
                1,
                Some("2024-05-01".into()),
                Some("2024-05-01".into()),
                true,
                etlp_config::DatePreference::Tmdb,
                "",
                &[],
                &std::collections::BTreeMap::new(),
                &mut cache,
                &cache_path,
                &mut scrape_cache,
                &mut diag,
            )
            .await;
            let Ok(super::ResolveBangumiOutcome::Matched(target)) = res else {
                return Err(format!("{mode}: expected matched").into());
            };
            assert_eq!(target.subject_id, 100, "{mode}");
            assert_eq!(target.degraded, !expect_persisted, "{mode}");
            assert_eq!(
                cache.get_scoped("emby", "", "", "", "series-1", 1, 1),
                expect_persisted.then_some(100),
                "{mode}: in-memory subject cache"
            );
            assert_eq!(
                cache_path.exists(),
                expect_persisted,
                "{mode}: bangumi_subjects.json persist"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
        Ok(())
    }

    /// Local deviation (P1-3): a v0 match judged while TMDB
    /// enrichment fails (500 transient, or 401 auth) is degraded
    /// exactly like a legacy-judged match — marked this settlement
    /// but not persisted to the subject cache, so the next
    /// settlement re-resolves instead of solidifying a match made
    /// without TMDB air dates / alt titles. The clean v0 control is
    /// `degraded_matched_not_persisted_v0_matched_is` above.
    #[tokio::test]
    async fn tmdb_degraded_matched_not_persisted()
    -> Result<(), Box<dyn std::error::Error>> {
        for mode in ["v0_matched_tmdb_500", "v0_matched_tmdb_401"] {
            let (url, _legacy, _related) =
                spawn_bangumi_degraded_mock(mode).await?;
            let proxy = etlp_sync::SyncProxy::new(None, None, false);
            let api = etlp_sync::BangumiApi::new(
                "u",
                "tok",
                false,
                &url,
                etlp_sync::new_bgm_read_cache(),
                proxy.clone(),
            )?;
            let tmdb = etlp_sync::TmdbClient::new("k", &url, proxy)?;
            let mut data = PlaybackData {
                item_type: "Episode".into(),
                item_id: "ep-1".into(),
                series_id: "series-1".into(),
                series_name: "RootShow".into(),
                season_number: Some(1),
                index: Some(1),
                ..Default::default()
            };
            data.genres.push("Animation".into());
            // Series TMDB id present, so resolve consults TMDB
            // (original name / episode air date / alt titles) and
            // every lookup hits the failing mock.
            let series_provider_ids = std::collections::BTreeMap::from([(
                "Tmdb".to_owned(),
                "123".to_owned(),
            )]);
            let dir = std::env::temp_dir().join(format!(
                "etlp-tmdb-degraded-{}-{mode}",
                std::process::id()
            ));
            let _ = std::fs::create_dir_all(&dir);
            let cache_path = dir.join("bangumi_subjects.json");
            let _ = std::fs::remove_file(&cache_path);
            let mut cache = etlp_sync::SubjectCache::default();
            let mut scrape_cache =
                etlp_sync::bangumi_web::ScrapeCache::default();
            let mut diag = crate::sync_notify::BangumiSyncDiagnostic::default();
            let res = super::resolve_bangumi_subject(
                &api,
                &tmdb,
                &data,
                1,
                Some("2024-05-01".into()),
                Some("2024-05-01".into()),
                true,
                etlp_config::DatePreference::Tmdb,
                "",
                &[],
                &series_provider_ids,
                &mut cache,
                &cache_path,
                &mut scrape_cache,
                &mut diag,
            )
            .await;
            let Ok(super::ResolveBangumiOutcome::Matched(target)) = res else {
                return Err(format!("{mode}: expected matched").into());
            };
            assert_eq!(target.subject_id, 100, "{mode}");
            assert!(
                target.degraded,
                "{mode}: TMDB-degraded match must be degraded"
            );
            assert_eq!(
                cache.get_scoped("emby", "", "", "", "series-1", 1, 1),
                None,
                "{mode}: degraded match must not enter subject cache"
            );
            assert!(
                !cache_path.exists(),
                "{mode}: degraded match must not persist subject cache"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
        Ok(())
    }

    /// Local deviation (P2-2): a persisted subject mapping is
    /// consulted before the genres gate — empty genres with no TMDB
    /// id must not silently Skip an already-mapped series (and no
    /// network is touched on the cache hit).
    #[tokio::test]
    async fn subject_cache_hit_bypasses_genres_gate()
    -> Result<(), Box<dyn std::error::Error>> {
        let proxy = etlp_sync::SyncProxy::new(None, None, false);
        let api = etlp_sync::BangumiApi::new(
            "u",
            "tok",
            false,
            "http://127.0.0.1:9",
            etlp_sync::new_bgm_read_cache(),
            proxy.clone(),
        )?;
        let tmdb =
            etlp_sync::TmdbClient::new("k", "http://127.0.0.1:9", proxy)?;
        let data = PlaybackData {
            item_type: "Episode".into(),
            item_id: "ep-1".into(),
            series_id: "series-1".into(),
            series_name: "RootShow".into(),
            season_number: Some(1),
            index: Some(1),
            ..Default::default()
        };
        assert!(data.genres.is_empty());
        let dir = std::env::temp_dir()
            .join(format!("etlp-cache-gate-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let cache_path = dir.join("bangumi_subjects.json");
        let mut cache = etlp_sync::SubjectCache::default();
        cache.insert_scoped(
            "emby",
            "",
            "",
            "",
            "series-1",
            1,
            1,
            100,
            &cache_path,
        )?;
        let mut scrape_cache = etlp_sync::bangumi_web::ScrapeCache::default();
        let mut diag = crate::sync_notify::BangumiSyncDiagnostic::default();
        let res = super::resolve_bangumi_subject(
            &api,
            &tmdb,
            &data,
            1,
            Some("2024-05-01".into()),
            Some("2024-05-01".into()),
            true,
            etlp_config::DatePreference::Tmdb,
            "动画|anime",
            &[],
            &std::collections::BTreeMap::new(),
            &mut cache,
            &cache_path,
            &mut scrape_cache,
            &mut diag,
        )
        .await;
        let Ok(super::ResolveBangumiOutcome::Matched(target)) = res else {
            return Err("cache hit must match despite genres gate".into());
        };
        assert_eq!(target.subject_id, 100);
        assert!(!target.degraded);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    /// P2-2 precision: explicit non-empty genres mismatch is strong
    /// counter-evidence — persisted mapping must not solidify; and
    /// movies never consult the TV subject cache.
    #[tokio::test]
    async fn subject_cache_explicit_genres_mismatch_falls_to_gate()
    -> Result<(), Box<dyn std::error::Error>> {
        let proxy = etlp_sync::SyncProxy::new(None, None, false);
        let api = etlp_sync::BangumiApi::new(
            "u",
            "tok",
            false,
            "http://127.0.0.1:9",
            etlp_sync::new_bgm_read_cache(),
            proxy.clone(),
        )?;
        let tmdb =
            etlp_sync::TmdbClient::new("k", "http://127.0.0.1:9", proxy)?;
        let dir = std::env::temp_dir()
            .join(format!("etlp-cache-mismatch-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let cache_path = dir.join("bangumi_subjects.json");
        for (item_type, genres) in
            [("Episode", vec!["Drama".to_owned()]), ("Movie", Vec::new())]
        {
            let data = PlaybackData {
                item_type: item_type.into(),
                item_id: "ep-1".into(),
                series_id: "series-1".into(),
                series_name: "RootShow".into(),
                season_number: Some(1),
                index: Some(1),
                genres,
                ..Default::default()
            };
            let mut cache = etlp_sync::SubjectCache::default();
            cache.insert_scoped(
                "emby",
                "",
                "",
                "",
                "series-1",
                1,
                1,
                100,
                &cache_path,
            )?;
            let mut scrape_cache =
                etlp_sync::bangumi_web::ScrapeCache::default();
            let mut diag = crate::sync_notify::BangumiSyncDiagnostic::default();
            let res = super::resolve_bangumi_subject(
                &api,
                &tmdb,
                &data,
                1,
                Some("2024-05-01".into()),
                Some("2024-05-01".into()),
                true,
                etlp_config::DatePreference::Tmdb,
                "动画|anime",
                &[],
                &std::collections::BTreeMap::new(),
                &mut cache,
                &cache_path,
                &mut scrape_cache,
                &mut diag,
            )
            .await;
            assert!(
                matches!(res, Ok(super::ResolveBangumiOutcome::Skipped)),
                "{item_type}: cache must not bypass explicit mismatch/movie, got non-Skipped"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
    // ── BangumiSyncDiagnostic population ─────────────────────────────────────

    #[test]
    fn bangumi_diagnostic_attached_to_unmatched_and_failed_records() {
        let mut provider_ids = std::collections::BTreeMap::new();
        provider_ids.insert("Tmdb".to_owned(), "211089".to_owned());
        let data = PlaybackData {
            item_type: "Episode".into(),
            series_name: "药屋少女的呢喃".into(),
            original_title: "薬屋のひとりごと".into(),
            season_number: Some(1),
            index: Some(5),
            premiere_date: Some("2023-11-19".into()),
            provider_ids: provider_ids.clone(),
            ..Default::default()
        };
        let diag_cfg = super::BangumiDiagConfig {
            date_preference: "emby",
            genres: "动画|anime".into(),
            title_search_fallback: true,
            history_follow_media_server: true,
        };

        // 1. Unmatched → diagnostic carrying metadata, config, and the reason.
        let mut report = super::SyncBatchReport::default();
        let mut diag = super::build_bangumi_diagnostic(&data, &diag_cfg);
        super::push_diag_episode(&mut diag, 6);
        diag.emby_series_premiere = Some("2023-10-22".into());
        diag.tmdb_series_premiere = Some("2023-10-21".into());
        diag.tmdb_episode_air_date = Some("2023-11-18".into());
        {
            let group = report.group_mut(&data);
            group.store_bangumi_diagnostic(&diag);
            group.push_bangumi_unmatched(&provider_ids, Some(1));
        }
        let summary = report.into_summary();
        let stored = summary
            .items
            .first()
            .and_then(|i| i.bangumi_diagnostic.as_ref());
        assert!(stored.is_some(), "unmatched record must carry a diagnostic");
        if let Some(d) = stored {
            assert_eq!(d.series_name, "药屋少女的呢喃");
            assert_eq!(d.original_title.as_deref(), Some("薬屋のひとりごと"));
            assert_eq!(d.media_type, "episode");
            assert_eq!(d.season_number, Some(1));
            assert_eq!(d.episodes, vec![5, 6]);
            assert_eq!(d.tmdb_id.as_deref(), Some("211089"));
            assert_eq!(d.emby_series_premiere.as_deref(), Some("2023-10-22"));
            assert_eq!(d.emby_episode_air_date.as_deref(), Some("2023-11-19"));
            assert_eq!(d.tmdb_series_premiere.as_deref(), Some("2023-10-21"));
            assert_eq!(d.tmdb_episode_air_date.as_deref(), Some("2023-11-18"));
            assert_eq!(d.date_preference, "emby");
            assert_eq!(d.genres, "动画|anime");
            assert!(d.title_search_fallback);
            assert!(d.history_follow_media_server);
            assert!(!d.subject_map_hit);
            assert_eq!(d.reason, crate::sync_notify::REASON_UNMATCHED);
            assert!(d.timestamp_ms > 0);
            // Never any secret/host material.
            let json = serde_json::to_string(d).unwrap_or_default();
            assert!(!json.contains("http://"));
            assert!(!json.contains("https://"));
            assert!(!json.contains("token"));
            assert!(!json.contains("api_key"));
        }

        // 2. Group-level plain error (e.g. verify_token) also carries the reason.
        let mut report_err = super::SyncBatchReport::default();
        {
            let group = report_err.group_mut(&data);
            group.store_bangumi_diagnostic(&diag);
            group.push_bangumi_error("认证已过期");
        }
        let summary_err = report_err.into_summary();
        assert_eq!(
            summary_err
                .items
                .first()
                .and_then(|i| i.bangumi_diagnostic.as_ref())
                .map(|d| d.reason.as_str()),
            Some("认证已过期")
        );
    }

    #[test]
    fn bangumi_diagnostic_absent_for_success_and_already_watched_records() {
        let data = PlaybackData {
            item_type: "Episode".into(),
            series_name: "药屋少女的呢喃".into(),
            season_number: Some(1),
            index: Some(5),
            ..Default::default()
        };
        let diag_cfg = super::BangumiDiagConfig {
            date_preference: "tmdb",
            genres: "动画|anime".into(),
            title_search_fallback: false,
            history_follow_media_server: false,
        };
        let diag = super::build_bangumi_diagnostic(&data, &diag_cfg);

        // Succeeded
        let mut report = super::SyncBatchReport::default();
        {
            let group = report.group_mut(&data);
            group.store_bangumi_diagnostic(&diag);
            let sr = group.bangumi_subject_mut(100);
            sr.target_title = "药屋少女的呢喃".into();
            sr.current_eps.push(5);
        }
        let summary = report.into_summary();
        assert_eq!(summary.items.len(), 1);
        assert!(
            summary
                .items
                .first()
                .is_some_and(|i| i.bangumi_diagnostic.is_none()),
            "successful record must not carry a diagnostic"
        );

        // AlreadyWatched
        let mut report_aw = super::SyncBatchReport::default();
        {
            let group = report_aw.group_mut(&data);
            group.store_bangumi_diagnostic(&diag);
            let sr = group.bangumi_subject_mut(100);
            sr.target_title = "药屋少女的呢喃".into();
            sr.already_watched_eps.push(5);
        }
        let summary_aw = report_aw.into_summary();
        assert!(
            summary_aw
                .items
                .first()
                .is_some_and(|i| i.bangumi_diagnostic.is_none()),
            "already-watched record must not carry a diagnostic"
        );
    }

    #[test]
    fn bangumi_diagnostic_builder_skips_blank_metadata() {
        let data = PlaybackData {
            item_type: "Movie".into(),
            item_name: "  疯狂动物城2  ".into(),
            media_title: "Zootopia 2 | 1080p".into(),
            original_title: "   ".into(),
            premiere_date: Some("  ".into()),
            ..Default::default()
        };
        let diag_cfg = super::BangumiDiagConfig {
            date_preference: "emby",
            genres: String::new(),
            title_search_fallback: true,
            history_follow_media_server: false,
        };
        let diag = super::build_bangumi_diagnostic(&data, &diag_cfg);
        assert_eq!(diag.series_name, "疯狂动物城2");
        assert_eq!(diag.original_title, None);
        assert_eq!(diag.media_type, "movie");
        assert_eq!(diag.season_number, None);
        assert!(diag.episodes.is_empty());
        assert_eq!(diag.emby_episode_air_date, None);
        assert_eq!(diag.tmdb_id, None);
        assert_eq!(diag.reason, "");
        assert_eq!(diag.timestamp_ms, 0);
    }

    #[tokio::test]
    async fn sync_bangumi_unmatched_records_full_diagnostic()
    -> Result<(), Box<dyn std::error::Error>> {
        // Batch mock: every bgm search returns an empty result set, so the
        // entry ends up unmatched and must carry a full diagnostic snapshot.
        let (url, _search, _related) =
            spawn_sync_bangumi_mock(false, false).await?;
        let (state, _dir) = crate::state::test_helpers::test_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.bangumi.enabled = true;
            cfg.bangumi.username = "u".into();
            cfg.bangumi.access_token = "t".into();
            cfg.bangumi.enable_host = "plex.local:32400".into();
            cfg.bangumi.title_search_fallback = true;
            cfg.bangumi.history_follow_media_server = true;
            cfg.bangumi.mark_watching = false;
            cfg.bangumi.auto_mark_subject_watched = false;
            cfg.bangumi.genres = "动画|anime".into();
            cfg.bangumi.date_preference = etlp_config::DatePreference::Emby;
        }
        let mut data = PlaybackData {
            server: etlp_core::Server::Plex,
            scheme: "http".into(),
            netloc: "plex.local:32400".into(),
            user_id: "user-a".into(),
            item_type: "Episode".into(),
            item_id: "ep-9".into(),
            series_id: "series-diag".into(),
            series_name: "DiagShow".into(),
            original_title: "DiagShow JP".into(),
            media_title: "DiagShow E9".into(),
            season_number: Some(2),
            index: Some(9),
            premiere_date: Some("2024-06-01".into()),
            ..Default::default()
        };
        data.provider_ids.insert("Tmdb".into(), "998877".into());
        // Local genres gate is substring-on-genre: "Animation"
        // does not contain the "anime" alternative.
        data.genres.push("Anime".into());

        let entries = [super::SyncEntry {
            stop_sec: 1200,
            progress: 100.0,
            completed: true,
            played_marked: true,
            data: &data,
        }];
        let mut report = super::SyncBatchReport::default();
        super::sync_bangumi_with_base_urls(
            &state,
            &entries,
            &mut report,
            &super::capture_settlement_snapshot(&state),
            &url,
            &url,
            false,
        )
        .await;
        let summary = report.into_summary();
        let diag = summary
            .items
            .first()
            .and_then(|i| i.bangumi_diagnostic.as_ref());
        assert!(
            diag.is_some(),
            "unmatched sync must carry a diagnostic: {summary:?}"
        );
        if let Some(d) = diag {
            assert_eq!(d.series_name, "DiagShow");
            assert_eq!(d.original_title.as_deref(), Some("DiagShow JP"));
            assert_eq!(d.media_type, "episode");
            assert_eq!(d.season_number, Some(2));
            assert_eq!(d.episodes, vec![9]);
            assert_eq!(d.tmdb_id.as_deref(), Some("998877"));
            assert_eq!(d.emby_episode_air_date.as_deref(), Some("2024-06-01"));
            assert_eq!(d.date_preference, "emby");
            assert_eq!(d.genres, "动画|anime");
            assert!(d.title_search_fallback);
            assert!(d.history_follow_media_server);
            assert!(!d.subject_map_hit);
            assert!(d.timestamp_ms > 0);
            // The diagnostic reason mirrors the Failed outcome recorded on the
            // same record, so a copied report always explains what went wrong.
            let outcome_reason = summary
                .items
                .first()
                .and_then(|i| i.results.first())
                .and_then(|r| match &r.outcome {
                    crate::sync_notify::SyncOutcome::Failed {
                        reason, ..
                    } => Some(reason.clone()),
                    _ => None,
                });
            assert!(!d.reason.is_empty());
            assert_eq!(Some(d.reason.clone()), outcome_reason);
        }
        Ok(())
    }

    /// Mock serving both the Emby endpoints (`Users/{id}/Items/{series}` and
    /// `Shows/{id}/Episodes`) and a failing Bangumi search, so a TV season
    /// resolves its series metadata and then fails to match a subject.
    async fn spawn_emby_and_bangumi_mock() -> Result<String, std::io::Error> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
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
                    let (status, body) = if first_line.starts_with("GET /me") {
                        (200, r#"{"username":"u"}"#.to_owned())
                    } else if first_line.contains("/emby/Shows/")
                        && first_line.contains("/Episodes")
                    {
                        (200, r#"{"Items":[]}"#.to_owned())
                    } else if first_line.contains("/emby/Users/")
                        && first_line.contains("/Items/")
                    {
                        (
                            200,
                            r#"{"ProviderIds":{"Tmdb":"555111"},"PremiereDate":"2023-10-22T00:00:00.0000000Z"}"#
                                .to_owned(),
                        )
                    } else if first_line.contains("/search") {
                        (400, r#"{"title":"Bad Request"}"#.to_owned())
                    } else {
                        (200, r#"{}"#.to_owned())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        Ok(format!("http://{addr}"))
    }

    /// Two completed episodes of the same season must not let the second
    /// episode's bare diagnostic seed overwrite the enriched snapshot
    /// (multi-episode list, series TMDB id, series premiere) written when the
    /// season was processed.
    #[tokio::test]
    async fn sync_bangumi_multi_episode_season_keeps_enriched_diagnostic()
    -> Result<(), Box<dyn std::error::Error>> {
        let url = spawn_emby_and_bangumi_mock().await?;
        let netloc = url.strip_prefix("http://").unwrap_or(&url).to_owned();
        let (state, _dir) = crate::state::test_helpers::test_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.bangumi.enabled = true;
            cfg.bangumi.username = "u".into();
            cfg.bangumi.access_token = "t".into();
            cfg.bangumi.enable_host = "127.0.0.1".into();
            cfg.bangumi.title_search_fallback = true;
            cfg.bangumi.history_follow_media_server = true;
            cfg.bangumi.mark_watching = false;
            cfg.bangumi.auto_mark_subject_watched = false;
            cfg.bangumi.genres = "动画|anime".into();
            cfg.bangumi.date_preference = etlp_config::DatePreference::Emby;
        }

        let make_ep = |idx: i64, date: &str| PlaybackData {
            server: etlp_core::Server::Emby,
            scheme: "http".into(),
            netloc: netloc.clone(),
            api_key: "k".into(),
            user_id: "u1".into(),
            item_type: "Episode".into(),
            item_id: format!("ep-{idx}"),
            series_id: "series-multi".into(),
            series_name: "MultiShow".into(),
            media_title: format!("MultiShow E{idx}"),
            season_number: Some(1),
            index: Some(idx),
            premiere_date: Some(date.to_owned()),
            genres: vec!["Anime".into()],
            ..Default::default()
        };
        let ep1 = make_ep(1, "2024-05-01");
        let ep2 = make_ep(2, "2024-05-08");
        let entries = [
            super::SyncEntry {
                stop_sec: 1200,
                progress: 100.0,
                completed: true,
                played_marked: true,
                data: &ep1,
            },
            super::SyncEntry {
                stop_sec: 1200,
                progress: 100.0,
                completed: true,
                played_marked: true,
                data: &ep2,
            },
        ];

        let mut report = super::SyncBatchReport::default();
        super::sync_bangumi_with_base_urls(
            &state,
            &entries,
            &mut report,
            &super::capture_settlement_snapshot(&state),
            &url,
            &url,
            false,
        )
        .await;
        let summary = report.into_summary();
        assert_eq!(
            summary.items.len(),
            1,
            "both episodes belong to one season record"
        );
        let d = summary
            .items
            .first()
            .and_then(|i| i.bangumi_diagnostic.as_ref())
            .ok_or("failed season must carry a diagnostic")?;
        assert_eq!(
            d.episodes,
            vec![1, 2],
            "the second episode must not overwrite the season diagnostic"
        );
        assert_eq!(d.season_number, Some(1));
        assert_eq!(d.series_name, "MultiShow");
        assert_eq!(d.media_type, "episode");
        assert_eq!(
            d.tmdb_id.as_deref(),
            Some("555111"),
            "series-level TMDB id must survive"
        );
        assert!(
            d.emby_series_premiere
                .as_deref()
                .is_some_and(|v| v.starts_with("2023-10-22")),
            "series premiere must survive, got {:?}",
            d.emby_series_premiere
        );
        assert!(
            !d.reason.is_empty(),
            "failure reason must be recorded on the diagnostic"
        );
        Ok(())
    }

    #[test]
    fn local_playback_records_without_sync_and_coalesces_episodes()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let ep9 = PlaybackData {
            server: etlp_core::Server::Emby,
            scheme: "https".to_owned(),
            netloc: "user:pass@emby.home:8096".to_owned(),
            api_key: "super-secret-api-key".to_owned(),
            item_id: "10009".to_owned(),
            series_id: "500".to_owned(),
            item_type: "Episode".to_owned(),
            series_name: "葬送的芙莉莲".to_owned(),
            media_title: "Frieren".to_owned(),
            season_number: Some(1),
            index: Some(9),
            file_path: r"D:\Anime\Frieren\S01E09.mkv".to_owned(),
            ..PlaybackData::default()
        };
        let mut ep10 = ep9.clone();
        ep10.item_id = "10010".to_owned();
        ep10.index = Some(10);

        let mut report = super::SyncBatchReport::default();
        // Feed episodes in reverse order (E10 before E9) to ensure HashMap
        // iteration order cannot downgrade jump-back target to an earlier ep.
        report.record_local_playback(&ep10);
        report.record_local_playback(&ep9);

        let summary = report.into_summary();
        assert_eq!(summary.items.len(), 1);
        let rec = summary.items.first().ok_or("missing local record")?;
        assert!(rec.results.is_empty());
        assert_eq!(rec.watched_summary, "E9–E10");
        assert!(rec.is_actionable());
        assert!(!rec.has_progress_or_failure());
        let pb = rec.playback.as_ref().ok_or("missing playback metadata")?;
        assert_eq!(pb.server, "emby");
        assert_eq!(pb.item_id.as_deref(), Some("10010"));
        assert_eq!(pb.host_label.as_deref(), Some("emby.home:8096"));
        assert_eq!(
            pb.web_url.as_deref(),
            Some("https://emby.home:8096/web/index.html#!/item?id=10010")
        );
        let json = serde_json::to_string(rec)?;
        assert!(!json.contains("super-secret-api-key"));
        assert!(!json.contains("user:pass"));
        assert!(!json.contains("S01E09.mkv"));
        Ok(())
    }

    #[test]
    fn local_playback_tie_breaker_is_order_independent()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        // Same episode as two files (same index, both jumpable):
        // whichever order the HashMap yields them in, the same
        // deterministic winner must survive.
        let base = PlaybackData {
            server: etlp_core::Server::Emby,
            scheme: "https".to_owned(),
            netloc: "emby.home:8096".to_owned(),
            series_id: "500".to_owned(),
            item_type: "Episode".to_owned(),
            series_name: "Frieren".to_owned(),
            season_number: Some(1),
            index: Some(9),
            ..PlaybackData::default()
        };
        let mut file_a = base.clone();
        file_a.item_id = "ep-a".to_owned();
        let mut file_b = base;
        file_b.item_id = "ep-b".to_owned();

        for entries in [[&file_a, &file_b], [&file_b, &file_a]] {
            let mut report = super::SyncBatchReport::default();
            for entry in entries {
                report.record_local_playback(entry);
            }
            let summary = report.into_summary();
            let pb = summary
                .items
                .first()
                .and_then(|rec| rec.playback.as_ref())
                .ok_or("missing playback metadata")?;
            assert_eq!(
                pb.item_id.as_deref(),
                Some("ep-b"),
                "tie winner must not depend on visit order"
            );
        }

        // Both without an index (e.g. a movie as two files): same
        // order-independence through the tie-breaker.
        let mut movie_a = file_a.clone();
        movie_a.index = None;
        movie_a.season_number = None;
        let mut movie_b = file_b;
        movie_b.index = None;
        movie_b.season_number = None;
        for entries in [[&movie_a, &movie_b], [&movie_b, &movie_a]] {
            let mut report = super::SyncBatchReport::default();
            for entry in entries {
                report.record_local_playback(entry);
            }
            let summary = report.into_summary();
            let pb = summary
                .items
                .first()
                .and_then(|rec| rec.playback.as_ref())
                .ok_or("missing playback metadata")?;
            assert_eq!(pb.item_id.as_deref(), Some("ep-b"));
        }
        Ok(())
    }

    #[test]
    fn local_playback_history_opt_out_suppresses_only_local_only_records()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let ep = PlaybackData {
            server: etlp_core::Server::Emby,
            scheme: "https".to_owned(),
            netloc: "emby.home:8096".to_owned(),
            item_id: "10010".to_owned(),
            series_id: "500".to_owned(),
            item_type: "Episode".to_owned(),
            series_name: "葬送的芙莉莲".to_owned(),
            media_title: "Frieren".to_owned(),
            season_number: Some(1),
            index: Some(10),
            ..PlaybackData::default()
        };

        // Opted out + no sync result: nothing is emitted, so nothing
        // reaches the persisted JSONL history.
        let mut report = super::SyncBatchReport {
            local_playback_history: false,
            ..super::SyncBatchReport::default()
        };
        report.record_local_playback(&ep);
        assert!(report.into_summary().items.is_empty());

        // Opted out + a configured-sync result: the record still
        // emits with its playback metadata and watched summary, so
        // sync history (and timeline jump-back) is unchanged.
        let mut report = super::SyncBatchReport {
            local_playback_history: false,
            ..super::SyncBatchReport::default()
        };
        report.record_local_playback(&ep);
        report
            .group_mut(&ep)
            .push_bangumi_error(crate::sync_notify::REASON_UNMATCHED);
        let summary = report.into_summary();
        assert_eq!(summary.items.len(), 1);
        let rec = summary.items.first().ok_or("missing sync record")?;
        assert_eq!(rec.results.len(), 1);
        assert_eq!(rec.watched_summary, "E10");
        assert_eq!(
            rec.playback
                .as_ref()
                .and_then(|pb| pb.host_label.as_deref()),
            Some("emby.home:8096")
        );
        Ok(())
    }

    /// Both sync accounts changed after enqueue (`all_dropped`):
    /// no sync runs, but the completed playback still emits its
    /// local timeline record — it is unrelated to either sync
    /// account. The `local_playback_history` opt-out suppresses
    /// that local-only record on the same path.
    #[tokio::test]
    async fn all_dropped_settlement_still_emits_local_playback_record() {
        let (state, _dir) = test_state();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.set_sync_notify_sink(Some(
            crate::sync_notify::SyncNotifySink::new(
                tx,
                crate::sync_notify::SyncHistoryEpoch::default(),
            ),
        ));

        // Intent fingerprints bind the pre-switch accounts; then
        // both accounts switch before the settlement executes.
        save_test_session(&state, 81);
        let intent = intent_test_intent(&state, 81);
        {
            let mut cfg = state.config.write().expect("config");
            cfg.trakt.user_name = "bob".into();
            cfg.bangumi.username = "bob-bgm".into();
        }
        assert!(
            super::settlement_gate(
                &intent,
                &super::capture_settlement_snapshot(&state),
            )
            .all_dropped(),
            "fixture must stage the all-dropped gate"
        );
        assert!(super::enqueue_settlement_task(
            state.clone(),
            intent,
            vec![intent_test_entry()],
        ));
        let event = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("local record emitted despite all_dropped")
            .expect("host channel open");
        let crate::sync_notify::HostEvent::SyncBatch { batch, .. } = event
        else {
            panic!("expected a sync batch, got {event:?}");
        };
        assert_eq!(batch.items.len(), 1);
        let rec = batch.items.first().expect("local record");
        assert!(
            rec.results.is_empty(),
            "dropped platforms produce no sync results"
        );
        assert_eq!(rec.watched_summary, "E3");
        assert!(rec.playback.is_some(), "local record keeps jump-back");

        // Opted out: the same all-dropped settlement emits
        // nothing, even though it runs to completion (session
        // removed).
        save_test_session(&state, 82);
        let intent = intent_test_intent(&state, 82);
        {
            let mut cfg = state.config.write().expect("config");
            cfg.gui.local_playback_history = false;
            cfg.trakt.user_name = "carol".into();
            cfg.bangumi.username = "carol-bgm".into();
        }
        assert!(super::enqueue_settlement_task(
            state.clone(),
            intent,
            vec![intent_test_entry()],
        ));
        for _ in 0..200 {
            if !session_present(&state, 82) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            !session_present(&state, 82),
            "opted-out settlement ran to completion"
        );
        assert!(
            rx.try_recv().is_err(),
            "opt-out suppresses the all-dropped local-only record"
        );
    }
}
