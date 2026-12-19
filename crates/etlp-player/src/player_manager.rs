//! Player orchestration layer.
//!
//! [`PlayerHandle`] is a type-erased enum over all supported player handles.
//! [`PlayerManager`] wraps a running player and coordinates:
//!   1. Waiting for the player to exit and collecting per-episode stop times.
//!   2. Writing progress back to the originating media server.
//!
//! Background loops ([`realtime_playing_feedback_loop`],
//! [`redirect_next_ep_loop`]) are spawned by [`PlayerManager::start_loops`]
//! immediately after playback begins. They are mpv-only; non-mpv players skip
//! them silently.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use etlp_core::{ChaptersPriority, MediaChapter, PlaybackData};
use etlp_net::{
    HttpClient, PlaybackEvent, mark_as_played, realtime_progress,
    update_progress,
};
use tokio::sync::broadcast;
use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, info, warn};

use crate::dandan::DanDanHandle;
use crate::mpc::MpcHandle;
use crate::mpv::{Chapter, MpvHandle};
use crate::pot::{PotHandle, stop_sec_pot};
use crate::protocol::Event;
use crate::transport::{ClientError, MpvClient};
use crate::vlc::VlcHandle;

// ── PlayerHandle ──────────────────────────────────────────────────────────────

/// A running player process, wrapping all supported player handle types.
///
/// Call [`PlayerHandle::stop_sec`] to block until the player exits and return
/// the last observed playback position in whole seconds.
pub enum PlayerHandle {
    Mpv(MpvHandle),
    Vlc(VlcHandle),
    Mpc(MpcHandle),
    Pot(PotHandle),
    DanDan(DanDanHandle),
    /// Test-only stub that returns `None` immediately without blocking.
    #[cfg(test)]
    Stub,
}

impl PlayerHandle {
    /// OS process id of the underlying player, when one is tracked.
    ///
    /// Used by the server layer to raise the player window to the foreground
    /// after launch. Returns `None` for players launched via a detached
    /// protocol handler (e.g. DandanPlay over HTTP on Windows) and for the
    /// test stub.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        match self {
            PlayerHandle::Mpv(h) => h.pid(),
            PlayerHandle::Vlc(h) => h.pid(),
            PlayerHandle::Mpc(h) => h.pid(),
            PlayerHandle::Pot(h) => Some(h.pid),
            PlayerHandle::DanDan(h) => h.pid(),
            #[cfg(test)]
            PlayerHandle::Stub => None,
        }
    }

    /// Block asynchronously until the player exits; return the last observed
    /// position in whole seconds, or `None` when it could not be determined.
    pub async fn stop_sec(&self) -> Option<i64> {
        match self {
            PlayerHandle::Mpv(h) => mpv_stop_sec(h).await,
            PlayerHandle::Vlc(h) => h.stop_sec().await,
            PlayerHandle::Mpc(h) => h.stop_sec().await,
            PlayerHandle::Pot(h) => stop_sec_pot(h.pid).await,
            PlayerHandle::DanDan(h) => h.stop_sec().await,
            #[cfg(test)]
            PlayerHandle::Stub => None,
        }
    }
}

/// Poll mpv's `time-pos` property until IPC disconnects (player closed).
async fn mpv_stop_sec(handle: &MpvHandle) -> Option<i64> {
    let mut last: Option<i64> = None;
    loop {
        match handle.time_pos().await {
            // `>= 0`: a seek back to the very start must overwrite a stale
            // later position, otherwise the old (possibly >80%) value wins.
            Ok(Some(pos)) if pos >= 0.0 => {
                last = Some(pos as i64);
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Ok(_) => {
                // When time-pos is unavailable because mpv reached EOF,
                // duration represents the true end of the video.
                if let Ok(Some(true)) = handle.eof_reached().await
                    && let Ok(Some(dur)) = handle.duration().await
                {
                    last = Some(dur as i64);
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Err(_) => {
                info!("mpv IPC disconnected, last position: {last:?}s");
                return last;
            }
        }
    }
}

// ── PlayerManager ─────────────────────────────────────────────────────────────

/// Orchestrates a running player: collects stop times and writes progress back.
pub struct PlayerManager {
    /// The running player handle.
    pub handle: PlayerHandle,
    /// Primary episode data (the first file played).
    pub data: PlaybackData,
    /// Ordered playlist items passed to the player (e.g. m3u8 entries).
    pub ordered_playlist: Vec<PlaybackData>,
    /// Playlist: key (media_title) → episode data.
    ///
    /// Populated by the server layer via `register_playlist`.
    pub playlist: HashMap<String, PlaybackData>,
    /// Collected stop times after the player exits: key → seconds.
    pub stop_times: HashMap<String, i64>,
    /// Per-episode total durations reported by the player (mpv only for now).
    pub total_secs: HashMap<String, i64>,
    /// Latest playback position of every episode seen while an mpv playlist
    /// advanced, keyed by media-title. Populated live by
    /// [`playlist_completion_loop`]; merged into `stop_times` once the player
    /// exits so continuously-played later episodes are written back and synced,
    /// not only the episode the user opened.
    playlist_stops: Arc<Mutex<HashMap<String, i64>>>,
    /// Episodes that were *left* (switched away from) at or past the completion
    /// threshold during this playlist session, keyed by media-title, with the
    /// position they were left at.
    ///
    /// Populated by [`playlist_completion_loop`] at the moment the playlist
    /// moves to another entry. When the user later revisits such an episode
    /// and quits at a low position, the remembered completed position is used
    /// instead, so the episode is still written back as played and synced to
    /// Trakt/Bangumi as watched (instead of being reset / scrobbled as 1 %).
    completed_episodes: Arc<Mutex<HashMap<String, i64>>>,
    /// Durations probed live by mpv for each episode in the playlist.
    playlist_durations: Arc<Mutex<HashMap<String, i64>>>,
    /// Active episode currently playing in mpv, updated live by loops.
    active_episode: Arc<Mutex<Option<String>>>,
    /// Redirect-resolved stream URLs (`resolved_url -> episode_key`) populated
    /// live by [`redirect_next_ep_loop`] and shared with the progress/title
    /// loops so replaced playlist entries without `#EXTINF` titles remain
    /// identifiable.
    resolved_urls: Arc<Mutex<HashMap<String, String>>>,
    /// Set to `true` by the realtime feedback loop when it successfully sends
    /// the initial `Sessions/Playing` (Start) event. `write_progress` reads
    /// this to avoid sending a redundant Start when the loop already ran.
    realtime_started: Arc<AtomicBool>,
    /// When `true`, skip realtime progress reports and `update_progress`; only
    /// call `mark_as_played` after the completion threshold is reached.
    pub disable_progress_report: bool,
    /// Strategy for injecting Emby/Jellyfin chapters into mpv on `file-loaded`.
    pub chapters_priority: ChaptersPriority,
}

impl PlayerManager {
    /// Create a new manager wrapping the given player handle and primary data.
    pub fn new(handle: PlayerHandle, data: PlaybackData) -> Self {
        let initial_active = Some(data.media_title.clone());
        let mut initial_resolved = HashMap::new();
        if !data.media_path.is_empty() && !data.media_title.is_empty() {
            initial_resolved
                .insert(data.media_path.clone(), data.media_title.clone());
        }
        Self {
            handle,
            data,
            ordered_playlist: Vec::new(),
            playlist: HashMap::new(),
            stop_times: HashMap::new(),
            total_secs: HashMap::new(),
            playlist_stops: Arc::new(Mutex::new(HashMap::new())),
            completed_episodes: Arc::new(Mutex::new(HashMap::new())),
            playlist_durations: Arc::new(Mutex::new(HashMap::new())),
            active_episode: Arc::new(Mutex::new(initial_active)),
            resolved_urls: Arc::new(Mutex::new(initial_resolved)),
            realtime_started: Arc::new(AtomicBool::new(false)),
            disable_progress_report: false,
            chapters_priority: ChaptersPriority::Fallback,
        }
    }

    /// Set the ordered playlist items (mirroring the order passed to the player).
    pub fn set_ordered_playlist(&mut self, list: Vec<PlaybackData>) {
        self.ordered_playlist = list;
    }

    /// Register playlist episode data for progress tracking.
    ///
    /// The key should be `media_title` (or `basename` for players that report
    /// the filename instead of the title).
    pub fn register_playlist(&mut self, key: String, ep: PlaybackData) {
        self.playlist.insert(key, ep);
    }

    /// Wait for the player to exit, then collect every watched episode's stop
    /// time.
    ///
    /// For mpv playlists, [`playlist_completion_loop`] records each episode's
    /// last position live; this method merges those: the opened (primary)
    /// episode is always included, and any *later* episode is included only when
    /// watched past [`PLAYBACK_COMPLETION_RATIO`] so skipped entries are ignored.
    /// For single-file playback (no playlist loop) it falls back to the precise
    /// final position reported by the player backend, keyed by the primary
    /// episode's `media_title`.
    pub async fn collect_stop_times(&mut self) {
        // Blocks until the player exits.
        let final_stop = self.handle.stop_sec().await;

        let active_title =
            self.active_episode.lock().ok().and_then(|m| m.clone());

        // Merge per-episode positions captured while the playlist advanced.
        let captured: Vec<(String, i64)> = self
            .playlist_stops
            .lock()
            .map(|m| m.iter().map(|(k, &v)| (k.clone(), v)).collect())
            .unwrap_or_default();

        let have_playlist_data = !captured.is_empty();

        if let Ok(durs) = self.playlist_durations.lock() {
            for (k, &v) in durs.iter() {
                self.total_secs.insert(k.clone(), v);
            }
        }
        if !have_playlist_data
            && let PlayerHandle::Mpv(ref h) = self.handle
            && let Ok(Some(dur)) = h.duration().await
            && dur > 0.0
        {
            self.total_secs
                .insert(self.data.media_title.clone(), dur as i64);
        }

        // Update active episode position with final_stop if reported so seeks
        // right before player exit are never lost to loop polling latency.
        if let (Some(title), Some(sec)) = (&active_title, final_stop) {
            if let Ok(mut stops) = self.playlist_stops.lock() {
                stops.insert(title.clone(), sec);
            }
            let dur = self.total_secs.get(title).copied().filter(|&d| d > 0);
            if let Some(ep) = self.playlist.get(title)
                && ep.is_complete_at_duration(sec, dur.unwrap_or(ep.total_sec))
                && let Ok(mut comp) = self.completed_episodes.lock()
            {
                let entry = comp.entry(title.clone()).or_insert(sec);
                *entry = (*entry).max(sec);
            }
        }

        let historically_completed = self
            .completed_episodes
            .lock()
            .map(|m| m.clone())
            .unwrap_or_default();
        for (title, pos) in captured {
            let ep = self.playlist.get(&title);
            // The opened episode. Matched by item id as well: for remote
            // `.strm` versions the playlist title can differ from the title
            // parsed from the click payload, and a title-only match would
            // drop the opened episode's progress entirely.
            let is_primary = title == self.data.media_title
                || ep.is_some_and(|e| e.item_id == self.data.item_id);
            let is_active_at_exit = active_title.as_deref() == Some(&title);
            let dur = self.total_secs.get(&title).copied().filter(|&d| d > 0);
            let completed = ep.is_some_and(|e| {
                e.is_complete_at_duration(pos, dur.unwrap_or(e.total_sec))
            });
            let historical = historically_completed.get(&title).copied();
            if is_primary
                || is_active_at_exit
                || completed
                || historical.is_some()
            {
                let effective = effective_stop_sec(ep, pos, historical, dur);
                self.stop_times.insert(title, effective);
            }
        }

        // Single-file playback: no playlist loop ran, so use the precise final
        // position for the opened episode. Skip when `active_title` was
        // cleared (multi-episode session exited on an external video before
        // any episode position was captured).
        if !have_playlist_data
            && active_title.is_some()
            && let Some(sec) = final_stop
        {
            self.stop_times.insert(self.data.media_title.clone(), sec);
        }
    }

    /// Write stop progress back to the originating media server for all
    /// episodes whose stop time was collected.
    pub async fn write_progress(&self, http: &HttpClient) {
        for (key, &stop_sec) in &self.stop_times {
            let ep = match self.playlist.get(key) {
                Some(ep) => ep,
                None => {
                    if key == &self.data.media_title {
                        &self.data
                    } else {
                        warn!(
                            "write_progress: no episode found for key {key:?}"
                        );
                        continue;
                    }
                }
            };

            let mut ep_to_write = ep.clone();
            let emby_strm_miss_runtime =
                ep.runtime_missing() || ep.total_sec <= 0;
            let mpv_total_sec = self.total_secs.get(key).copied().unwrap_or(0);
            if emby_strm_miss_runtime && mpv_total_sec > 0 {
                ep_to_write.total_sec = mpv_total_sec;
            }

            // Skip update progress if playback failed or quit immediately (< 20s delta from start)
            let start_sec = ep_to_write.start_sec;
            if !ep_to_write.is_complete_at(stop_sec)
                && (stop_sec - start_sec).abs() < 20
            {
                info!(
                    "skip update progress, {:?} start_sec ({start_sec}s) and stop_sec ({stop_sec}s) too close",
                    ep.basename
                );
                continue;
            }

            if emby_strm_miss_runtime {
                let completed_by_mpv =
                    mpv_total_sec > 0 && ep_to_write.is_complete_at(stop_sec);

                if completed_by_mpv {
                    ep_to_write.total_sec = mpv_total_sec;
                } else {
                    info!("strm: fetching playback info for {:?}", ep.basename);
                    match etlp_net::fetch_playback_runtime(http, &ep_to_write)
                        .await
                    {
                        Some(info) => {
                            let server_total_sec = info.total_sec;
                            ep_to_write.total_sec = server_total_sec;
                            if let Some(id) = info.item_id {
                                ep_to_write.item_id = id;
                            }
                            if let Some(src_id) = info.media_source_id {
                                ep_to_write.media_source_id = src_id;
                            }
                            info!(
                                "strm: total_sec ({server_total_sec}s) found by server data for {:?}",
                                ep.basename
                            );
                        }
                        None => {
                            info!(
                                "skip update progress, {:?} miss runtime data on server",
                                ep.basename
                            );
                            continue;
                        }
                    }
                }
            }

            let ep = &ep_to_write;

            if self.disable_progress_report {
                if ep.is_complete_at(stop_sec) {
                    // Watched past the completion threshold: mark as played.
                    match mark_as_played(http, ep).await {
                        Ok(()) => info!(
                            "marked as played: {:?} @ {stop_sec}s",
                            ep.basename
                        ),
                        Err(e) => warn!(
                            "mark_as_played failed for {:?}: {e}",
                            ep.basename
                        ),
                    }
                } else {
                    // Below the completion threshold: report final position.
                    match update_progress(http, ep, stop_sec, false).await {
                        Ok(()) => info!(
                            "progress written (dpr): {:?} @ {stop_sec}s",
                            ep.basename
                        ),
                        Err(e) => warn!(
                            "progress write failed for {:?}: {e}",
                            ep.basename
                        ),
                    }
                }
                continue;
            }

            let update_success = self.realtime_started.load(Ordering::Acquire);
            match update_progress(http, ep, stop_sec, update_success).await {
                Ok(()) => {
                    info!("progress written: {:?} @ {stop_sec}s", ep.basename)
                }
                Err(e) => {
                    warn!("progress write failed for {:?}: {e}", ep.basename)
                }
            }

            if ep.is_complete_at(stop_sec) {
                match mark_as_played(http, ep).await {
                    Ok(()) => info!(
                        "marked as played: {:?} @ {stop_sec}s",
                        ep.basename
                    ),
                    Err(e) => warn!(
                        "mark_as_played failed for {:?}: {e}",
                        ep.basename
                    ),
                }
            }
        }
    }
    /// Return a [`SyncEntry`] for every episode whose stop time was collected.
    ///
    /// Used by the Trakt/Bangumi sync layer after `write_progress`. Each entry
    /// carries the watched percentage and a `completed` flag so the
    /// sync layer can distinguish "watched" from merely "in-progress".
    #[must_use]
    pub fn completed_entries(&self) -> Vec<SyncEntry<'_>> {
        self.stop_times
            .iter()
            .map(|(key, &stop_sec)| {
                // Fall back to primary data for single-episode playback.
                let ep = self.playlist.get(key).unwrap_or(&self.data);
                let dur = self
                    .total_secs
                    .get(key)
                    .copied()
                    .filter(|&d| d > 0)
                    .unwrap_or(ep.total_sec);
                let progress = ep.progress_percent_duration(stop_sec, dur);
                let is_historical_completed = self
                    .completed_episodes
                    .lock()
                    .map(|m| m.contains_key(key))
                    .unwrap_or(false);
                SyncEntry {
                    stop_sec,
                    progress,
                    completed: ep.is_complete_percent(progress)
                        || is_historical_completed,
                    data: ep,
                }
            })
            .collect()
    }
}

/// A watched episode/movie surfaced to the third-party (Trakt/Bangumi) sync
/// layer after playback ends.
///
/// `completed` mirrors the `mark_as_played` threshold: when the viewer reached
/// the completion threshold the item is marked watched, otherwise it is
/// reported as in-progress ("watching" / "Up Next") only.
#[derive(Debug, Clone, Copy)]
pub struct SyncEntry<'a> {
    /// Final playback position in whole seconds.
    pub stop_sec: i64,
    /// Watched percentage in the range `0.0..=100.0`.
    pub progress: f64,
    /// Whether `progress` reached the completion threshold.
    pub completed: bool,
    /// The episode/movie metadata.
    pub data: &'a PlaybackData,
}

impl PlayerManager {
    /// Spawn the background feedback and redirect loops for mpv.
    ///
    /// `cancel_tx`: when provided, the feedback loop sends each outgoing
    /// episode's download task-id (= `media_source_id || item_id`) through
    /// this channel so the caller can cancel in-progress downloads.
    ///
    /// Safe to call for non-mpv players: the functions detect the wrong variant
    /// and return immediately, so the spawned tasks finish instantly.
    pub fn start_loops(
        &self,
        http: HttpClient,
        cancel_tx: Option<UnboundedSender<String>>,
    ) {
        let PlayerHandle::Mpv(ref handle) = self.handle else {
            return;
        };
        let client = handle.client.clone();
        let playlist = self.playlist.clone();
        let data = self.data.clone();
        let http2 = http.clone();
        let realtime_started = self.realtime_started.clone();
        let disable_progress_report = self.disable_progress_report;
        let ordered_playlist = self.ordered_playlist.clone();
        let resolved_urls = self.resolved_urls.clone();

        if self.chapters_priority != ChaptersPriority::Off {
            let events = client.subscribe_events();
            tokio::spawn(chapter_injection_loop(
                client.clone(),
                events,
                self.chapters_priority,
                playlist.clone(),
                data.clone(),
                resolved_urls.clone(),
            ));
        }
        if !disable_progress_report {
            tokio::spawn(realtime_playing_feedback_loop_inner(
                data,
                client.clone(),
                http2,
                playlist.clone(),
                ordered_playlist.clone(),
                cancel_tx,
                realtime_started,
                self.playlist_stops.clone(),
                self.completed_episodes.clone(),
                resolved_urls.clone(),
            ));
        }
        tokio::spawn(force_playlist_title_loop(
            client.clone(),
            resolved_urls.clone(),
        ));
        // Always track per-episode stop positions so continuously-played later
        // episodes are written back / synced, independent of progress reporting.
        tokio::spawn(playlist_completion_loop(
            client.clone(),
            self.playlist.clone(),
            ordered_playlist,
            self.playlist_stops.clone(),
            self.completed_episodes.clone(),
            self.active_episode.clone(),
            self.playlist_durations.clone(),
            resolved_urls.clone(),
        ));
        tokio::spawn(redirect_next_ep_loop(
            client,
            playlist,
            http,
            resolved_urls,
        ));
    }
}

/// Timeout for individual chapter-list IPC commands so a stalled player
/// never blocks or interrupts playback loops.
const CHAPTER_IPC_TIMEOUT: Duration = Duration::from_secs(5);

/// Decide whether to inject Emby chapters into mpv, and build the payload.
///
/// Never merges embedded and Emby chapters: either keeps embedded chapters
/// (`None`) or replaces `chapter-list` with the Emby chapters (`Some`).
#[must_use]
pub fn decide_chapters_to_inject(
    priority: ChaptersPriority,
    existing_count: usize,
    emby_chapters: &[MediaChapter],
) -> Option<Vec<Chapter>> {
    if emby_chapters.is_empty() {
        return None;
    }
    let should_inject = match priority {
        ChaptersPriority::Off => false,
        ChaptersPriority::Fallback => existing_count == 0,
        ChaptersPriority::Override => true,
    };
    should_inject.then(|| {
        emby_chapters
            .iter()
            .map(Chapter::from_media_chapter)
            .collect()
    })
}

/// Inspect the currently loaded mpv episode and inject its Emby chapters
/// according to `priority`.
///
/// Returns `false` only when the IPC connection is closed and the caller loop
/// should terminate. Any transient IPC error or timeout is logged and ignored.
async fn inject_chapters_for_current_episode(
    client: &MpvClient,
    priority: ChaptersPriority,
    playlist: &HashMap<String, PlaybackData>,
    primary: &PlaybackData,
    resolved_urls: &Mutex<HashMap<String, String>>,
) -> bool {
    use serde_json::json;

    if priority == ChaptersPriority::Off {
        return true;
    }

    let episode = match tokio::time::timeout(
        CHAPTER_IPC_TIMEOUT,
        query_current_episode(client, playlist, Some(primary), resolved_urls),
    )
    .await
    {
        Ok(ep) => ep,
        Err(_) => {
            warn!("chapters: timed out resolving current episode");
            return true;
        }
    };

    let (title, ep) = match episode {
        PollEpisode::Matched { title, ep } => (title, ep),
        PollEpisode::Disconnected => return false,
        PollEpisode::Loading | PollEpisode::Unmatched => return true,
    };

    if ep.chapters.is_empty() {
        debug!(episode = %title, "chapters: no Emby chapters available, skipping");
        return true;
    }

    let existing_count = match priority {
        ChaptersPriority::Off => return true,
        ChaptersPriority::Override => 0,
        ChaptersPriority::Fallback => {
            match tokio::time::timeout(
                CHAPTER_IPC_TIMEOUT,
                client.command("get_property", &[json!("chapter-list")]),
            )
            .await
            {
                Ok(Ok(Some(serde_json::Value::Array(arr)))) => arr.len(),
                Ok(Ok(Some(serde_json::Value::Null))) => {
                    // Same semantics as `MpvHandle::chapter_list`: an
                    // explicit null means no chapters, so inject.
                    // Title matching alone does not prove the file
                    // finished loading; if null did mean not-yet-
                    // loaded, the `file-loaded` recheck re-runs this
                    // and self-corrects, whereas skipping here could
                    // leave an already-loaded file without chapters
                    // for its whole playback.
                    0
                }
                Ok(Ok(None)) => {
                    // File not fully loaded yet; wait for `file-loaded`.
                    debug!(
                        episode = %title,
                        "chapters: chapter-list property unavailable, deferring"
                    );
                    return true;
                }
                Ok(Ok(Some(_))) => {
                    debug!(
                        episode = %title,
                        "chapters: unexpected non-array chapter-list, skipping"
                    );
                    return true;
                }
                Ok(Err(ClientError::Disconnected)) => return false,
                Ok(Err(e)) => {
                    warn!(
                        episode = %title,
                        "chapters: failed to query chapter-list: {e}"
                    );
                    return true;
                }
                Err(_) => {
                    warn!(
                        episode = %title,
                        "chapters: timed out querying chapter-list"
                    );
                    return true;
                }
            }
        }
    };

    let Some(to_write) =
        decide_chapters_to_inject(priority, existing_count, &ep.chapters)
    else {
        debug!(
            episode = %title,
            existing_count,
            ?priority,
            "chapters: keeping embedded chapters"
        );
        return true;
    };

    let payload = match serde_json::to_value(&to_write) {
        Ok(v) => v,
        Err(e) => {
            warn!(episode = %title, "chapters: failed to serialize chapters: {e}");
            return true;
        }
    };

    match tokio::time::timeout(
        CHAPTER_IPC_TIMEOUT,
        client.command("set_property", &[json!("chapter-list"), payload]),
    )
    .await
    {
        Ok(Ok(_)) => {
            debug!(
                episode = %title,
                count = to_write.len(),
                ?priority,
                "chapters: injected Emby chapter-list into mpv"
            );
        }
        Ok(Err(ClientError::Disconnected)) => return false,
        Ok(Err(e)) => {
            warn!(
                episode = %title,
                "chapters: failed to set chapter-list: {e}"
            );
        }
        Err(_) => {
            warn!(episode = %title, "chapters: timed out setting chapter-list");
        }
    }

    true
}

/// Listen for mpv `file-loaded` events and inject Emby chapters for the loaded
/// episode according to `priority`.
///
/// Runs one immediate check on startup in case the first episode finished
/// loading before `start_loops` subscribed to IPC events.
pub async fn chapter_injection_loop(
    client: MpvClient,
    mut events: broadcast::Receiver<Event>,
    priority: ChaptersPriority,
    playlist: HashMap<String, PlaybackData>,
    primary: PlaybackData,
    resolved_urls: Arc<Mutex<HashMap<String, String>>>,
) {
    if priority == ChaptersPriority::Off {
        return;
    }

    // Catch the first episode if `file-loaded` already fired before this loop
    // subscribed.
    if !inject_chapters_for_current_episode(
        &client,
        priority,
        &playlist,
        &primary,
        &resolved_urls,
    )
    .await
    {
        return;
    }

    loop {
        match events.recv().await {
            Ok(ev) => {
                if ev.event == "file-loaded"
                    && !inject_chapters_for_current_episode(
                        &client,
                        priority,
                        &playlist,
                        &primary,
                        &resolved_urls,
                    )
                    .await
                {
                    break;
                }
            }
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                debug!(
                    skipped,
                    "chapters: event stream lagged; re-checking current episode"
                );
                if !inject_chapters_for_current_episode(
                    &client,
                    priority,
                    &playlist,
                    &primary,
                    &resolved_urls,
                )
                .await
                {
                    break;
                }
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

/// Position to write back / sync for an episode whose last observed position
/// is `pos`.
///
/// When the last visit itself reached the completion threshold, `pos` is used.
/// Otherwise, if an earlier visit in this session left the episode completed
/// (`historical`), that completed position wins, so revisiting a finished
/// episode and quitting near the start neither resets the media server's
/// played state nor downgrades the Trakt/Bangumi sync to "in progress".
fn effective_stop_sec(
    ep: Option<&PlaybackData>,
    pos: i64,
    historical: Option<i64>,
    dur: Option<i64>,
) -> i64 {
    let last_visit_completed = ep.is_some_and(|e| {
        e.is_complete_at_duration(pos, dur.unwrap_or(e.total_sec))
    });
    match historical {
        Some(done) if !last_visit_completed => done.max(pos),
        _ => pos,
    }
}

/// Tracks playlist entry switches for [`playlist_completion_loop`].
///
/// Each poll records the current entry's position into `stops`. When the
/// playing entry changes, the entry being left is judged on the position it
/// was *left at*: only if that reaches the completion threshold is it added to
/// `completed`. Watching past completion threshold and then seeking back before
/// leaving therefore does not count, while leaving at threshold+ is remembered
/// even if the episode is revisited later.
struct VisitContext<'a> {
    playlist: &'a HashMap<String, PlaybackData>,
    stops: &'a Mutex<HashMap<String, i64>>,
    completed: &'a Mutex<HashMap<String, i64>>,
    durations: &'a Mutex<HashMap<String, i64>>,
}

#[derive(Debug, Default)]
struct VisitTracker {
    current: Option<String>,
}

impl VisitTracker {
    fn observe(
        &mut self,
        title: &str,
        pos_sec: Option<i64>,
        cx: &VisitContext<'_>,
    ) {
        // Ignore the brief window before mpv reports a known title.
        if !cx.playlist.contains_key(title) {
            return;
        }

        if self.current.as_deref() != Some(title) {
            if let Some(prev_title) = self.current.take() {
                Self::settle(&prev_title, cx);
            }
            self.current = Some(title.to_owned());
        }

        if let Some(pos) = pos_sec.filter(|p| *p >= 0)
            && let Ok(mut map) = cx.stops.lock()
        {
            map.insert(title.to_owned(), pos);
        }
    }

    /// Settle the currently tracked episode when mpv switches to an entry
    /// outside this session's playlist (e.g. a manually inserted video).
    fn leave_current(&mut self, cx: &VisitContext<'_>) {
        if let Some(prev_title) = self.current.take() {
            Self::settle(&prev_title, cx);
        }
    }

    /// Judge the entry that was left using its last recorded position.
    fn settle(title: &str, cx: &VisitContext<'_>) {
        let Some(left_at) =
            cx.stops.lock().ok().and_then(|m| m.get(title).copied())
        else {
            return;
        };
        let dur = cx.durations.lock().ok().and_then(|m| m.get(title).copied());
        if cx.playlist.get(title).is_some_and(|ep| {
            let total = dur.filter(|&d| d > 0).unwrap_or(ep.total_sec);
            ep.is_complete_at_duration(left_at, total)
        }) && let Ok(mut map) = cx.completed.lock()
        {
            let entry = map.entry(title.to_owned()).or_insert(left_at);
            *entry = (*entry).max(left_at);
            debug!(title, left_at, "playlist: episode left completed");
        }
    }
}

/// Compare two media paths, normalizing `/` vs `\` and ASCII case on Windows.
fn paths_match(a: &str, b: &str) -> bool {
    #[cfg(windows)]
    {
        a == b
            || a.replace('/', "\\")
                .eq_ignore_ascii_case(&b.replace('/', "\\"))
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

/// Returns `true` when mpv's `playlist/{pos}/filename` matches `ep`.
fn matches_episode_filename(ep: &PlaybackData, filename: &str) -> bool {
    if filename.is_empty() {
        return false;
    }
    if ep.media_path == filename
        || (!ep.stream_url.is_empty() && ep.stream_url == filename)
        || ep.redirect_url.as_deref() == Some(filename)
    {
        return true;
    }
    if !ep.file_path.is_empty() && paths_match(&ep.file_path, filename) {
        return true;
    }
    !ep.media_path.starts_with("http") && paths_match(&ep.media_path, filename)
}

/// Resolve the currently playing mpv entry against `playlist` (and optional
/// `primary` episode for single-file sessions).
///
/// Resolution priority (never trusts `playlist-pos` index against a static
/// list, since users can reorder, delete, or insert items in mpv's playlist):
/// 1. `playlist/{pos}/title` (exact match, then `#EXTINF` newline-normalized).
/// 2. `playlist/{pos}/filename` against `media_path` / `stream_url` /
///    `redirect_url` / `file_path`.
/// 3. `media-title` fallback **only** when neither `entry_title` nor
///    `entry_filename` is available — preventing a stale global
///    `force-media-title` from misattributing an external playlist item.
fn resolve_episode_key<'a>(
    entry_title: Option<&str>,
    entry_filename: Option<&str>,
    media_title: Option<&str>,
    playlist: &'a HashMap<String, PlaybackData>,
    primary: Option<&'a PlaybackData>,
    resolved_urls: Option<&HashMap<String, String>>,
) -> Option<(String, &'a PlaybackData)> {
    let entry_title = entry_title.filter(|s| !s.is_empty());
    let entry_filename = entry_filename.filter(|s| !s.is_empty());

    if let Some(t) = entry_title {
        if let Some(ep) = playlist.get(t) {
            return Some((t.to_owned(), ep));
        }
        if let Some(p) = primary
            && p.media_title == t
        {
            return Some((p.media_title.clone(), p));
        }
        // `#EXTINF` replaces '\n' / '\r' with spaces when building the m3u8.
        if let Some((k, ep)) = playlist
            .iter()
            .find(|(k, _)| k.replace(['\n', '\r'], " ") == t)
        {
            return Some((k.clone(), ep));
        }
        if let Some(p) = primary
            && p.media_title.replace(['\n', '\r'], " ") == t
        {
            return Some((p.media_title.clone(), p));
        }
    }

    if let Some(f) = entry_filename {
        if let Some(key) = resolved_urls.and_then(|m| m.get(f))
            && let Some(ep) = playlist.get(key)
        {
            return Some((key.clone(), ep));
        }
        if let Some((k, ep)) = playlist
            .iter()
            .find(|(_, ep)| matches_episode_filename(ep, f))
        {
            return Some((k.clone(), ep));
        }
        if let Some(p) = primary
            && matches_episode_filename(p, f)
        {
            return Some((p.media_title.clone(), p));
        }
    }

    // Only fall back to `media-title` when mpv gave us no per-entry identity.
    if entry_title.is_none()
        && entry_filename.is_none()
        && let Some(t) = media_title.filter(|s| !s.is_empty())
    {
        if let Some(ep) = playlist.get(t) {
            return Some((t.to_owned(), ep));
        }
        if let Some(p) = primary
            && p.media_title == t
        {
            return Some((p.media_title.clone(), p));
        }
    }

    None
}

enum PollEpisode<'a> {
    /// Current mpv entry matches a registered episode.
    Matched { title: String, ep: &'a PlaybackData },
    /// mpv is actively playing an entry that is not in this session's playlist
    /// (e.g. a manually inserted external video).
    Unmatched,
    /// mpv has not reported a valid playlist entry yet (still loading).
    Loading,
    /// mpv IPC disconnected.
    Disconnected,
}

/// Query mpv for the currently playing entry and resolve it to a registered
/// episode without relying on `playlist-pos` indexing into a static list.
async fn query_current_episode<'a>(
    client: &MpvClient,
    playlist: &'a HashMap<String, PlaybackData>,
    primary: Option<&'a PlaybackData>,
    resolved_urls: &Mutex<HashMap<String, String>>,
) -> PollEpisode<'a> {
    use serde_json::json;

    let playlist_pos = match client
        .command("get_property", &[json!("playlist-pos")])
        .await
    {
        Ok(Some(v)) => v.as_i64(),
        Ok(None) => None,
        Err(_) => return PollEpisode::Disconnected,
    };

    if let Some(pos) = playlist_pos {
        // Explicit negative index (e.g. `-1` when idle after deleting all
        // entries): treat as loading/idle rather than falling back to a
        // potentially stale `media-title`.
        if pos < 0 {
            return PollEpisode::Loading;
        }

        let entry_title = match client
            .command("get_property", &[json!(format!("playlist/{pos}/title"))])
            .await
        {
            Ok(Some(v)) => {
                v.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
            }
            Ok(None) => None,
            Err(_) => return PollEpisode::Disconnected,
        };

        // Fast path: `#EXTINF` title matched directly (1 extra IPC call).
        if let Some((title, ep)) = resolve_episode_key(
            entry_title.as_deref(),
            None,
            None,
            playlist,
            primary,
            None,
        ) {
            return PollEpisode::Matched { title, ep };
        }

        let entry_filename = match client
            .command(
                "get_property",
                &[json!(format!("playlist/{pos}/filename"))],
            )
            .await
        {
            Ok(Some(v)) => {
                v.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
            }
            Ok(None) => None,
            Err(_) => return PollEpisode::Disconnected,
        };

        let media_title = if entry_title.is_none() && entry_filename.is_none() {
            match client
                .command("get_property", &[json!("media-title")])
                .await
            {
                Ok(Some(v)) => {
                    v.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
                }
                Ok(None) => None,
                Err(_) => return PollEpisode::Disconnected,
            }
        } else {
            None
        };

        let resolved_guard = resolved_urls.lock().ok();
        return match resolve_episode_key(
            entry_title.as_deref(),
            entry_filename.as_deref(),
            media_title.as_deref(),
            playlist,
            primary,
            resolved_guard.as_deref(),
        ) {
            Some((title, ep)) => PollEpisode::Matched { title, ep },
            None if entry_title.is_some() || entry_filename.is_some() => {
                PollEpisode::Unmatched
            }
            None => PollEpisode::Loading,
        };
    }

    // `playlist-pos` property unavailable: fall back to `media-title`.
    let media_title = match client
        .command("get_property", &[json!("media-title")])
        .await
    {
        Ok(Some(v)) => v.as_str().filter(|s| !s.is_empty()).map(str::to_owned),
        Ok(None) => None,
        Err(_) => return PollEpisode::Disconnected,
    };
    match resolve_episode_key(
        None,
        None,
        media_title.as_deref(),
        playlist,
        primary,
        None,
    ) {
        Some((title, ep)) => PollEpisode::Matched { title, ep },
        None => PollEpisode::Loading,
    }
}

/// Record the latest playback position of every episode an mpv playlist visits,
/// keyed by media-title, into `stops`, and remember episodes that were left at
/// or past the completion threshold in `completed`.
///
/// Runs for multi-episode playlists only and polls until mpv's IPC disconnects.
/// Unlike [`realtime_playing_feedback_loop`] it sends nothing to the media
/// server, so it runs even when progress reporting is disabled. The captured
/// positions are merged into `stop_times` by [`PlayerManager::collect_stop_times`]
/// after the player exits.
#[allow(clippy::too_many_arguments)]
pub async fn playlist_completion_loop(
    client: MpvClient,
    playlist: HashMap<String, PlaybackData>,
    _ordered_playlist: Vec<PlaybackData>,
    stops: Arc<Mutex<HashMap<String, i64>>>,
    completed: Arc<Mutex<HashMap<String, i64>>>,
    active_episode: Arc<Mutex<Option<String>>>,
    durations: Arc<Mutex<HashMap<String, i64>>>,
    resolved_urls: Arc<Mutex<HashMap<String, String>>>,
) {
    use serde_json::json;

    if playlist.len() <= 1 {
        return;
    }

    let mut tracker = VisitTracker::default();
    loop {
        let title = match query_current_episode(
            &client,
            &playlist,
            None,
            &resolved_urls,
        )
        .await
        {
            PollEpisode::Matched { title, .. } => title,
            PollEpisode::Unmatched => {
                // Playing an external item outside this session's playlist:
                // settle the previous episode and clear `active_episode` so
                // player exit does not overwrite it with the external item's
                // stop position.
                let cx = VisitContext {
                    playlist: &playlist,
                    stops: &stops,
                    completed: &completed,
                    durations: &durations,
                };
                tracker.leave_current(&cx);
                if let Ok(mut act) = active_episode.lock() {
                    *act = None;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            PollEpisode::Loading => {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            PollEpisode::Disconnected => break,
        };

        // `None` while mpv has no position yet (file still loading); a real
        // `0` (seeked back to the start) is kept so it overwrites stale values.
        let mut pos_sec: Option<i64> =
            match client.command("get_property", &[json!("time-pos")]).await {
                Ok(Some(v)) => v.as_f64().map(|p| p as i64),
                Ok(None) => None,
                Err(_) => break,
            };

        if pos_sec.is_none() {
            let eof = client
                .command("get_property", &[json!("eof-reached")])
                .await
                .ok()
                .flatten()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if eof && let Some(ep) = playlist.get(&title) {
                pos_sec = Some(ep.total_sec);
            }
        }

        if let Ok(Some(dur_val)) =
            client.command("get_property", &[json!("duration")]).await
            && let Some(dur_sec) = dur_val.as_f64().map(|d| d as i64)
            && dur_sec > 0
            && let Ok(mut durs) = durations.lock()
        {
            durs.insert(title.clone(), dur_sec);
        }

        if let Ok(mut act) = active_episode.lock() {
            *act = Some(title.clone());
        }

        let cx = VisitContext {
            playlist: &playlist,
            stops: &stops,
            completed: &completed,
            durations: &durations,
        };
        tracker.observe(&title, pos_sec, &cx);

        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    if let Some(last) = tracker.current.take() {
        let cx = VisitContext {
            playlist: &playlist,
            stops: &stops,
            completed: &completed,
            durations: &durations,
        };
        VisitTracker::settle(&last, &cx);
    }
}

/// Force the current playlist entry's title to win over the file's embedded
/// `title` metadata.
///
/// mpv resolves `media-title` as `force-media-title` → embedded metadata title →
/// playlist entry title → filename. When a stream carries its own `title` tag it
/// therefore overrides the episode name we put in the `#EXTINF` line, so the OSD
/// and window show the wrong title and the progress loop (which keys episodes by
/// `media-title`) fails to match. This loop watches the current entry's unique
/// `playlist/{pos}/id` and, on every entry change (including when the active
/// entry is deleted and the next entry slides into the same index), copies that
/// entry's playlist title into `force-media-title`, guaranteeing the playlist
/// name is what mpv displays and reports.
///
/// Exits when mpv's IPC disconnects.
pub async fn force_playlist_title_loop(
    client: MpvClient,
    resolved_urls: Arc<Mutex<HashMap<String, String>>>,
) {
    use serde_json::json;

    let mut last_entry_id: Option<i64> = None;
    let mut applied_force_title = false;
    loop {
        let pos = match client
            .command("get_property", &[json!("playlist-pos")])
            .await
        {
            Ok(Some(v)) => v.as_i64().unwrap_or(-1),
            Ok(None) => -1,
            Err(_) => break,
        };

        if pos >= 0 {
            // `playlist/{pos}/id` is unique per entry and stays stable across
            // reordering while changing when the active entry is deleted and
            // replaced at the same index. Fall back to negative index if absent.
            let entry_id = match client
                .command("get_property", &[json!(format!("playlist/{pos}/id"))])
                .await
            {
                Ok(Some(v)) => v.as_i64().or(Some(-pos - 1)),
                Ok(None) => Some(-pos - 1),
                Err(_) => break,
            };

            if entry_id != last_entry_id {
                // Read the title mpv parsed from the playlist's #EXTINF line,
                // falling back to `resolved_urls` for entries replaced by
                // `redirect_next_ep_loop` (whose `playlist/{pos}/title` is
                // read-only / unset in mpv).
                let mut title = client
                    .command(
                        "get_property",
                        &[json!(format!("playlist/{pos}/title"))],
                    )
                    .await
                    .ok()
                    .flatten()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .filter(|s| !s.is_empty());

                if title.is_none()
                    && let Ok(Some(fn_val)) = client
                        .command(
                            "get_property",
                            &[json!(format!("playlist/{pos}/filename"))],
                        )
                        .await
                    && let Some(filename) =
                        fn_val.as_str().filter(|s| !s.is_empty())
                {
                    title = resolved_urls
                        .lock()
                        .ok()
                        .and_then(|m| m.get(filename).cloned());
                }

                if let Some(title) = title {
                    let _ = client
                        .command(
                            "set_property",
                            &[json!("force-media-title"), json!(title)],
                        )
                        .await;
                    applied_force_title = true;
                } else if applied_force_title {
                    // Clear our previous override when switching to an external
                    // entry that has no `#EXTINF` title (without disturbing
                    // single-file `--force-media-title` CLI overrides).
                    let _ = client
                        .command(
                            "set_property",
                            &[json!("force-media-title"), json!("")],
                        )
                        .await;
                    applied_force_title = false;
                }
                last_entry_id = entry_id;
            }
        }

        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

// ── Background loops (mpv-only) ───────────────────────────────────────────────

/// Returns the download task-id for `ep`: `media_source_id` when non-empty,
/// otherwise `item_id`. Mirrors the scheme used by the `/gui` route handler.
fn dl_task_id(ep: &PlaybackData) -> &str {
    if !ep.media_source_id.is_empty() {
        &ep.media_source_id
    } else {
        &ep.item_id
    }
}

/// Interval between realtime progress heartbeats during normal playback.
const PROGRESS_INTERVAL_SECS: u64 = 30;

/// Minimum interval between seek-triggered realtime progress reports.
///
/// A large seek reports immediately only when no progress report was
/// sent inside this window; every report the loop sends (heartbeat,
/// pause/resume transition, seek, trailing) anchors the window, so a
/// seek right after a heartbeat coalesces into one trailing report at
/// window expiry instead of pairing with it seconds later. Continuous
/// scrubbing (or very high playback speed, which also trips the seek
/// threshold every poll) therefore cannot turn into a stream of server
/// requests. Pause/resume, episode switch and close reports themselves
/// are not gated by this. This equals the heartbeat interval: a due
/// heartbeat satisfies any pending trailing report in the same request,
/// and every report the loop sends restarts its heartbeat timer, so
/// continuous scrubbing settles at one report per window rather than
/// a trailing report plus a separate heartbeat.
const SEEK_REPORT_COALESCE_SECS: u64 = 30;

/// Playback speed above which seek detection stops scaling the
/// threshold. Scaling further would only raise the threshold enough
/// to swallow real seeks after a long gap (32x over a 10.5 s gap
/// would need a 339 s jump). The cap is not where steady-state
/// polls start tripping detection: at the 500 ms poll interval the
/// capped threshold is 3 + 0.5 * 8 = 7 s, so steady playback only
/// trips it above 14x (jump over 7 s per poll), and the coalescer
/// bounds those reports to one per window. Above the cap a slow
/// report can still be misread as a seek — 10x over a 4.5 s gap
/// advances 45 s against a capped threshold of 39 s — likewise
/// bounded by the coalescer until reports get fast again.
const SEEK_SPEED_CAP: f64 = 8.0;

/// Map an mpv `time-pos` reading to a position. `Value::Null`
/// (property unavailable while loading) and a missing property are
/// both `None`, never a real position 0 — reporting 0 would leave
/// the server at `Start(pos=0)` and disarm the start-position
/// correction. A real 0 stays `Some(0.0)`.
fn mpv_time_pos(value: Option<&serde_json::Value>) -> Option<f64> {
    value.and_then(serde_json::Value::as_f64)
}

/// Map an mpv `pause` reading to the pause state. Null/unavailable
/// keeps the previous state instead of fabricating a resume
/// transition.
fn mpv_pause(value: Option<&serde_json::Value>, was_paused: bool) -> bool {
    value
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(was_paused)
}

/// Whether this poll owes an immediate transition report: the pause
/// state flipped since the last poll, or a start-position correction
/// is due — the first real sample after a placeholder-0 `Start`
/// (`time-pos` unavailable), or its spaced retry after a failed
/// attempt (see [`StartPosCorrection`]). The correction must not
/// depend on the pause state flipping — pausing while loading, with
/// the first real position arriving in the same poll, would
/// otherwise swallow the correction into the paused branch and leave
/// the server at `Start(pos=0, IsPaused=false)` until resume.
fn transition_report_due(
    paused: bool,
    was_paused: bool,
    correction_due: bool,
) -> bool {
    paused != was_paused || correction_due
}

/// Correction owed after a placeholder-0 `Start`, with spaced retry.
///
/// The correction clears only when a `Playing` report carrying the
/// real position succeeds — the correction itself, or any later
/// transition/heartbeat/seek report, which reports the same real
/// position. A failed attempt keeps the correction pending and
/// re-arms it one heartbeat interval later: without the retry, a
/// correction that fails while paused would leave the server at
/// `Start(pos=0)` until resume, since steady paused polls never
/// report. The retry rides the transition branch (see
/// [`transition_report_due`]), so it anchors the seek window and
/// resets the heartbeat timer like any other report; in playing
/// state it falls due just before the heartbeat it displaced, so
/// the two never pair into separate requests. No separate backoff:
/// a hanging server sees the same one-attempt-per-interval cadence
/// as a failing heartbeat.
#[derive(Default)]
struct StartPosCorrection {
    pending: bool,
    /// Sample time of the last failed attempt; `None` until the
    /// first attempt, which is due immediately.
    last_attempt: Option<std::time::Instant>,
}

impl StartPosCorrection {
    /// `Start` went out with a placeholder 0 for a new episode.
    fn arm(&mut self) {
        self.pending = true;
        self.last_attempt = None;
    }

    /// Episode changed with a real start position, or playback left
    /// the playlist: nothing is owed.
    fn clear(&mut self) {
        self.pending = false;
        self.last_attempt = None;
    }

    /// Whether this poll owes a correction attempt.
    fn due(&self, now: std::time::Instant) -> bool {
        self.pending
            && self.last_attempt.is_none_or(|last| {
                now.saturating_duration_since(last)
                    >= Duration::from_secs(PROGRESS_INTERVAL_SECS)
            })
    }

    /// Record a `Playing` report attempt made at sample time
    /// `attempted_at` (the same anchor the seek window uses, so a
    /// slow failure's wait counts toward the retry interval).
    /// Success discharges the correction; failure keeps it pending
    /// for the next interval. Reports made while nothing is owed
    /// never arm it.
    fn on_report(&mut self, attempted_at: std::time::Instant, succeeded: bool) {
        if !self.pending {
            return;
        }
        if succeeded {
            self.clear();
        } else {
            self.last_attempt = Some(attempted_at);
        }
    }
}

/// Sanitize an mpv `speed` reading for seek detection: anything
/// missing, non-finite or non-positive falls back to 1x (the previous
/// behavior), and the value is capped at [`SEEK_SPEED_CAP`].
fn seek_speed(speed: Option<f64>) -> f64 {
    match speed {
        Some(s) if s.is_finite() && s > 0.0 => s.min(SEEK_SPEED_CAP),
        _ => 1.0,
    }
}

/// Whether the position jump between two polls is a user seek rather
/// than normal playback advance.
///
/// `elapsed` is the monotonic time between the two position samples.
/// It is usually just the 500 ms poll interval, but progress reports
/// are awaited serially inside the poll loop, so a slow server stretches
/// it by the report duration (heartbeat, pause/resume, episode-switch
/// `End`+`Start` and trailing reports all count). Playback keeps
/// advancing during that wait — at `speed` times real time — so
/// `elapsed * speed` explains forward motion and must raise the
/// forward threshold: without the elapsed term, a report slower than
/// ~2.5 s makes the next poll read normal advance as a seek, and that
/// report is slow again — a self-sustaining one-report-per-window
/// loop during plain playback; without the speed term the same loop
/// returns whenever playback speed and report latency combine past
/// `3 / (speed - 1)` seconds (1.5x with a ~5.5 s report, 2x with
/// ~2.5 s, 4x with ~0.5 s). Elapsed time never explains backward
/// motion, so the backward threshold stays fixed; a frozen position
/// over a long gap (buffering, system sleep) is therefore not a seek
/// either. At the normal poll interval and 1x the thresholds match
/// the old fixed rule exactly (forward jump of 4 s or more, backward
/// of 4 s or more, positions being whole seconds).
///
/// Boundary: `elapsed` is a wall-clock upper bound on advance, not
/// the advance itself. If playback stalls (buffering) and a forward
/// seek land in the same sample gap — a slow report's wait, or the
/// `Loading` branch which does not rebase the sample — the raised
/// threshold can swallow that seek; the position then reaches the
/// server via the 30 s heartbeat, pause/resume or exit instead of
/// immediately. A stall spanning several polls does not swallow
/// anything: each poll rebases the sample, so the threshold never
/// inflates. The speed reading is likewise the speed at query time,
/// not integrated over the gap, so changing speed mid-gap shifts
/// the threshold by up to `elapsed * |speed change|`.
fn is_seek_jump(
    prev_pos_sec: i64,
    pos_sec: i64,
    elapsed: Duration,
    speed: f64,
) -> bool {
    let jump = (pos_sec - prev_pos_sec) as f64;
    jump > 3.0 + elapsed.as_secs_f64() * seek_speed(Some(speed)) || jump < -3.0
}

/// Seek detection for one playing-state poll, querying the playback
/// speed only when the forward jump clears the fixed 3 s floor — a
/// seek candidate. Normal 1x polls jump ~0.5 s and never pay the
/// extra IPC; candidates are real seeks, slow-report gaps and >6x
/// playback, all infrequent outside continuous scrubbing (which
/// queries once per poll for its duration, still local-pipe cheap).
/// The wider gate (3 s floor, not the 1x threshold) is what lets
/// slow motion shrink the threshold below the 1x value. Backward
/// jumps never query: speed only explains forward motion. A failed
/// or unusable reading (`None`) falls back to 1x; it must never
/// break the poll loop the way a time-pos/pause error does. The
/// query wait itself lands in the next poll's elapsed, since the
/// caller keeps this poll's `sampled_at` as the baseline — that
/// ordering is structural, not covered by the unit tests below.
async fn detect_seek<F, Fut>(
    prev_sample: Option<(i64, std::time::Instant)>,
    pos_sec: i64,
    sampled_at: std::time::Instant,
    query_speed: F,
) -> bool
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Option<f64>>,
{
    let Some((prev, prev_at)) = prev_sample else {
        return false;
    };
    let elapsed = sampled_at.saturating_duration_since(prev_at);
    let speed = if pos_sec - prev > 3 {
        query_speed().await.unwrap_or(1.0)
    } else {
        1.0
    };
    is_seek_jump(prev, pos_sec, elapsed, speed)
}

/// Coalesces seek-triggered progress reports to at most one per
/// [`SEEK_REPORT_COALESCE_SECS`] since the last report of any kind,
/// with a trailing report so the settled position is never left
/// unreported until the next heartbeat.
#[derive(Default)]
struct SeekReportCoalescer {
    /// When the last progress report (heartbeat, pause/resume
    /// transition, seek or trailing) was decided. Anchoring on every
    /// report keeps a seek seconds after a heartbeat from pairing
    /// with it; the trailing report still lands at window expiry.
    last_report: Option<std::time::Instant>,
    /// A seek was suppressed inside the window and owes a trailing
    /// report at window expiry.
    pending_trailing: bool,
}

impl SeekReportCoalescer {
    /// Decide whether this playing-state poll sends a progress report.
    ///
    /// `seeked` is the large-jump detection for this poll;
    /// `heartbeat_due` is the periodic 30 s report, which always sends,
    /// satisfies any pending trailing report in the same request, and
    /// anchors the window like any other report.
    fn on_playing_poll(
        &mut self,
        now: std::time::Instant,
        seeked: bool,
        heartbeat_due: bool,
    ) -> bool {
        let window = Duration::from_secs(SEEK_REPORT_COALESCE_SECS);
        let window_expired = self
            .last_report
            .is_none_or(|last| now.saturating_duration_since(last) >= window);
        if heartbeat_due {
            self.pending_trailing = false;
            // Anchor unconditionally: a seek seconds after this
            // heartbeat coalesces into the trailing report instead of
            // sending a second report right behind it.
            self.last_report = Some(now);
            return true;
        }
        if seeked {
            if window_expired {
                self.last_report = Some(now);
                self.pending_trailing = false;
                return true;
            }
            self.pending_trailing = true;
            return false;
        }
        if self.pending_trailing && window_expired {
            // Trailing report at the current position; it re-anchors
            // the window so the one-per-window cap holds across bursts.
            self.last_report = Some(now);
            self.pending_trailing = false;
            return true;
        }
        false
    }

    /// A pause/resume transition just reported the current position:
    /// no trailing report is owed, and the transition anchors the
    /// window like any other report, so a seek right after resuming
    /// coalesces instead of pairing with the resume report. The
    /// transition itself is never gated; only the following seek is.
    /// `now` is the position's sample time, taken before the pause
    /// property query, so the anchor can precede the report decision
    /// by that one local IPC round trip; seek/heartbeat anchors are
    /// taken at decision time, after any speed query. Either way a
    /// slow report's wait counts toward the window, as it does for
    /// elapsed seek detection.
    fn on_transition_report(&mut self, now: std::time::Instant) {
        self.pending_trailing = false;
        self.last_report = Some(now);
    }

    /// Episode changed (or playback left the playlist): the next
    /// episode's first large seek reports immediately again.
    fn reset(&mut self) {
        self.last_report = None;
        self.pending_trailing = false;
    }
}

/// Report realtime playback position to Emby / Jellyfin.
///
/// Sends `Start` when the playing episode changes, `Playing` for periodic
/// heartbeats, and `End` when switching away from an episode.
///
/// Heartbeat cadence:
/// - Playing: every `PROGRESS_INTERVAL_SECS` (30 s); a large seek
///   reports immediately only if no report was sent within
///   `SEEK_REPORT_COALESCE_SECS` (30 s), otherwise it coalesces into
///   one trailing report at window expiry.
/// - Paused: transition reports once; the same paused position is never
///   re-reported.
///
/// Exits when mpv's IPC disconnects. Plex and STRM media are skipped.
/// Finish the outgoing episode in [`realtime_playing_feedback_loop`]: cancel
/// any in-flight download, report `PlaybackEvent::End` with the most accurate
/// position, and mark as played when the completion threshold was reached.
#[allow(clippy::too_many_arguments)]
async fn finish_realtime_episode(
    http: &HttpClient,
    prev_ep: &PlaybackData,
    prev_title: Option<&str>,
    req_sec: i64,
    cancel_tx: Option<&UnboundedSender<String>>,
    stops: &Mutex<HashMap<String, i64>>,
    completed_eps: &Mutex<HashMap<String, i64>>,
) {
    if let Some(tx) = cancel_tx {
        let id = dl_task_id(prev_ep).to_owned();
        let _ = tx.send(id);
    }
    let mut final_req_sec = req_sec;
    if let Some(prev_title) = prev_title {
        // Prefer the 250 ms-resolution position from the completion
        // loop over the last heartbeat.
        if let Some(saved_pos) =
            stops.lock().ok().and_then(|m| m.get(prev_title).copied())
        {
            final_req_sec = saved_pos;
        }
        // Leaving a revisited episode that an earlier visit
        // finished: do not reset its played state on the server.
        let historical = completed_eps
            .lock()
            .ok()
            .and_then(|m| m.get(prev_title).copied());
        final_req_sec =
            effective_stop_sec(Some(prev_ep), final_req_sec, historical, None);
    }
    let _ = realtime_progress(
        http,
        prev_ep,
        final_req_sec,
        PlaybackEvent::End,
        false,
    )
    .await;
    if prev_ep.is_complete_at(final_req_sec) {
        let _ = mark_as_played(http, prev_ep).await;
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn realtime_playing_feedback_loop(
    data: PlaybackData,
    client: MpvClient,
    http: HttpClient,
    playlist: HashMap<String, PlaybackData>,
    ordered_playlist: Vec<PlaybackData>,
    cancel_tx: Option<UnboundedSender<String>>,
    realtime_started: Arc<AtomicBool>,
    stops: Arc<Mutex<HashMap<String, i64>>>,
    completed_eps: Arc<Mutex<HashMap<String, i64>>>,
) {
    realtime_playing_feedback_loop_inner(
        data,
        client,
        http,
        playlist,
        ordered_playlist,
        cancel_tx,
        realtime_started,
        stops,
        completed_eps,
        Arc::new(Mutex::new(HashMap::new())),
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::collapsible_if)]
async fn realtime_playing_feedback_loop_inner(
    data: PlaybackData,
    client: MpvClient,
    http: HttpClient,
    playlist: HashMap<String, PlaybackData>,
    _ordered_playlist: Vec<PlaybackData>,
    cancel_tx: Option<UnboundedSender<String>>,
    realtime_started: Arc<AtomicBool>,
    stops: Arc<Mutex<HashMap<String, i64>>>,
    completed_eps: Arc<Mutex<HashMap<String, i64>>>,
    resolved_urls: Arc<Mutex<HashMap<String, String>>>,
) {
    // STRM sentinel (total_sec == 86400) and Plex are not supported.
    if data.runtime_missing() || data.server == etlp_core::Server::Plex {
        info!("realtime_feedback: skip (STRM or Plex)");
        return;
    }

    let interval = Duration::from_secs(PROGRESS_INTERVAL_SECS);
    let poll_interval = Duration::from_millis(500);
    let mut last_key: Option<String> = None;
    let mut last_ep: Option<PlaybackData> = None;
    let mut req_sec: i64 = 0;
    let mut was_paused: bool = false;
    let mut last_heartbeat = std::time::Instant::now();
    // Previous position sample and when it was taken; the pair must
    // always be written together, seek detection compares the jump
    // against the time between samples (see is_seek_jump).
    let mut prev_sample: Option<(i64, std::time::Instant)> = None;
    let mut seek_gate = SeekReportCoalescer::default();
    // `Start` went out with a placeholder 0 (title matched before
    // `time-pos` was available); the first real sample still owes the
    // server a correction report, retried at heartbeat cadence
    // until one succeeds (see StartPosCorrection).
    let mut start_pos_correction = StartPosCorrection::default();

    loop {
        let (title, ep) = match query_current_episode(
            &client,
            &playlist,
            Some(&data),
            &resolved_urls,
        )
        .await
        {
            PollEpisode::Matched { title, ep } => (title, ep),
            PollEpisode::Unmatched => {
                // User switched to an external video outside this session:
                // end the outgoing episode cleanly instead of misreporting.
                if let Some(prev_ep) = last_ep.take() {
                    finish_realtime_episode(
                        &http,
                        &prev_ep,
                        last_key.as_deref(),
                        req_sec,
                        cancel_tx.as_ref(),
                        &stops,
                        &completed_eps,
                    )
                    .await;
                    last_key = None;
                    seek_gate.reset();
                    prev_sample = None;
                    start_pos_correction.clear();
                }
                tokio::time::sleep(poll_interval).await;
                continue;
            }
            PollEpisode::Loading => {
                tokio::time::sleep(poll_interval).await;
                continue;
            }
            PollEpisode::Disconnected => break,
        };

        let pos_sec_opt: Option<i64> = match client
            .command("get_property", &[serde_json::json!("time-pos")])
            .await
        {
            Ok(v) => mpv_time_pos(v.as_ref()).map(|p| p as i64),
            Err(_) => break,
        };
        // When this position was sampled, before any report below is
        // awaited: the next poll's seek detection charges the report
        // wait to elapsed time instead of reading it as a seek.
        let sampled_at = std::time::Instant::now();
        let paused: bool = match client
            .command("get_property", &[serde_json::json!("pause")])
            .await
        {
            Ok(v) => mpv_pause(v.as_ref(), was_paused),
            Err(_) => break,
        };

        if last_key.as_deref() != Some(&title) {
            // Episode changed: cancel stale download, send End + Start.
            if let Some(prev_ep) = last_ep.take() {
                finish_realtime_episode(
                    &http,
                    &prev_ep,
                    last_key.as_deref(),
                    req_sec,
                    cancel_tx.as_ref(),
                    &stops,
                    &completed_eps,
                )
                .await;
            }
            let start_pos = pos_sec_opt.unwrap_or(0);
            let _ = realtime_progress(
                &http,
                ep,
                start_pos,
                PlaybackEvent::Start,
                paused,
            )
            .await;
            realtime_started.store(true, Ordering::Release);
            last_key = Some(title.clone());
            last_ep = Some(ep.clone());
            req_sec = start_pos;
            was_paused = paused;
            // The seek baseline belongs to the previous episode; keeping
            // it would read the new episode's start position as a large
            // seek and send a redundant report right after `Start`.
            prev_sample = pos_sec_opt.map(|pos| (pos, sampled_at));
            seek_gate.reset();
            // `Start` above reported a placeholder 0 if the title
            // matched before `time-pos` was available; the first real
            // sample then owes a correction report (see
            // transition_report_due), whatever the pause state does
            // while loading, retried until one succeeds.
            if pos_sec_opt.is_none() {
                start_pos_correction.arm();
            } else {
                start_pos_correction.clear();
            }
            last_heartbeat = std::time::Instant::now();
            tokio::time::sleep(poll_interval).await;
            continue;
        }

        // Within the same episode, do not report fake 0s while mpv is still loading/opening
        let Some(pos_sec) = pos_sec_opt else {
            tokio::time::sleep(poll_interval).await;
            continue;
        };
        // Pause/resume transition (or a due correction owed after a
        // placeholder-0 `Start`, including its spaced retries while
        // steady-paused): report exactly once, then switch cadence.
        // A failed correction stays pending for the next interval;
        // was_paused/prev_sample/req_sec sync either way, so the
        // retry never depends on pause-state bookkeeping.
        if transition_report_due(
            paused,
            was_paused,
            start_pos_correction.due(sampled_at),
        ) {
            let reported = realtime_progress(
                &http,
                ep,
                pos_sec,
                PlaybackEvent::Playing,
                paused,
            )
            .await;
            start_pos_correction.on_report(sampled_at, reported.is_ok());
            req_sec = pos_sec;
            was_paused = paused;
            // This transition just reported the current position: no
            // trailing seek report is owed, and this position is the
            // seek baseline (a seek+pause inside one poll interval must
            // not re-trigger as a seek after resuming).
            prev_sample = Some((pos_sec, sampled_at));
            seek_gate.on_transition_report(sampled_at);
            last_heartbeat = std::time::Instant::now();
            tokio::time::sleep(poll_interval).await;
            continue;
        }
        was_paused = paused;

        if paused {
            // Pause transition already reported once; never
            // re-report the same paused position.
            prev_sample = Some((pos_sec, sampled_at));
            tokio::time::sleep(poll_interval).await;
            continue;
        }

        // Playing: seek = jump vs previous poll beyond what the time
        // between samples explains (normal advance is ~0.5s/poll, but
        // a slow report awaited in between stretches the gap; see
        // is_seek_jump), not vs last reported position. Seek reports
        // are coalesced to one per SEEK_REPORT_COALESCE_SECS with a
        // trailing report, so continuous scrubbing cannot stream
        // requests; a suppressed seek does not reset the heartbeat
        // timer, only an actual report does.
        // Speed is queried only for seek candidates (see
        // detect_seek); a failed reading falls back to 1x and must
        // never break the loop the way a time-pos/pause error does.
        let seeked = detect_seek(prev_sample, pos_sec, sampled_at, || async {
            client
                .command("get_property", &[serde_json::json!("speed")])
                .await
                .ok()
                .flatten()
                .and_then(|v| v.as_f64())
        })
        .await;
        prev_sample = Some((pos_sec, sampled_at));
        let heartbeat_due = last_heartbeat.elapsed() >= interval;
        let report_now = seek_gate.on_playing_poll(
            std::time::Instant::now(),
            seeked,
            heartbeat_due,
        );
        if seeked && !report_now {
            // Coalesced away, but keep the fallback position for a
            // possible episode-switch `End` at the scrubbed-to spot
            // rather than where scrubbing started.
            req_sec = pos_sec;
        }
        if report_now {
            let reported = realtime_progress(
                &http,
                ep,
                pos_sec,
                PlaybackEvent::Playing,
                paused,
            )
            .await;
            // A heartbeat/seek report carries the real position, so
            // its success also discharges a pending start correction;
            // its failure re-arms the correction retry from here.
            start_pos_correction.on_report(sampled_at, reported.is_ok());
            req_sec = pos_sec;
            last_heartbeat = std::time::Instant::now();
        }
        tokio::time::sleep(poll_interval).await;
    }

    // The final Sessions/Playing/Stopped is sent by write_progress, which
    // uses the position captured by mpv_stop_sec (polled at 500 ms) for
    // higher accuracy than the last heartbeat position here.
    let _ = last_ep;
    let _ = last_key;

    info!("realtime_feedback loop exited");
}

/// Watch the playlist for episodes that have reached 50 % completion and
/// pre-resolve their successor's redirect URL in mpv's internal playlist.
///
/// Exits when mpv's IPC disconnects or the playlist is exhausted. Only
/// handles HTTP sources (`media_path.starts_with("http")`); local files are
/// skipped. When appending the resolved URL, the episode title is included
/// so mpv shows it in the playlist UI instead of the bare URL.
pub async fn redirect_next_ep_loop(
    client: MpvClient,
    playlist: HashMap<String, PlaybackData>,
    http: HttpClient,
    shared_resolved_urls: Arc<Mutex<HashMap<String, String>>>,
) {
    if playlist.len() <= 1 {
        return;
    }

    // Sort keys by PlaybackData::order so the sequence matches the mpv
    // playlist order. HashMap iteration order is non-deterministic; using
    // it directly causes next-episode lookups to pick the wrong entry,
    // leading to a permanent "filename mismatch" on every 5-second poll.
    let mut keys: Vec<String> = playlist.keys().cloned().collect();
    keys.sort_by_key(|k| {
        playlist.get(k).and_then(|e| e.order).unwrap_or(i64::MAX)
    });
    let mut done: HashSet<String> = HashSet::new();
    let mut attempts: HashMap<String, u32> = HashMap::new();
    let mut resolved_urls: HashMap<String, String> = HashMap::new();
    let mut new_loadfile_fmt: Option<bool> = None;

    'outer: loop {
        // Poll mpv: exit when IPC disconnects.
        let title_val = match client
            .command("get_property", &[serde_json::json!("media-title")])
            .await
        {
            Ok(v) => v,
            Err(_) => break,
        };
        let cur_title = title_val.and_then(|v| v.as_str().map(str::to_owned));
        let pos_sec: f64 = match client
            .command("get_property", &[serde_json::json!("time-pos")])
            .await
        {
            // Null while loading: skip this round, same as
            // property unavailable.
            Ok(v) => match mpv_time_pos(v.as_ref()) {
                Some(p) => p,
                None => {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
            },
            _ => {
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };

        for (ep_idx, key) in keys.iter().enumerate() {
            if done.contains(key) {
                continue;
            }
            let ep = match playlist.get(key) {
                Some(e) => e,
                None => continue,
            };

            // Only redirect HTTP sources.
            if !ep.media_path.starts_with("http") {
                return;
            }

            // Check if this episode's position has passed 50 %.
            let is_current = cur_title.as_deref() == Some(key.as_str());
            if is_current && ep.total_sec > 0 {
                let progress = pos_sec / ep.total_sec as f64;
                if progress < 0.5 {
                    continue;
                }
            } else if !is_current {
                continue;
            }

            // Last entry — nothing to redirect.
            let next_idx = ep_idx + 1;
            if next_idx >= keys.len() {
                break 'outer;
            }
            let next_key = match keys.get(next_idx) {
                Some(k) => k,
                None => break 'outer,
            };
            let next_ep = match playlist.get(next_key) {
                Some(e) => e,
                None => continue,
            };

            // Find the current entry's index in mpv's actual playlist.
            let mpv_playlist = match client
                .command("get_property", &[serde_json::json!("playlist")])
                .await
            {
                Ok(Some(v)) => v,
                _ => break 'outer,
            };
            let entries: Vec<serde_json::Value> =
                match serde_json::from_value(mpv_playlist) {
                    Ok(v) => v,
                    Err(_) => continue,
                };

            let cu_url = &ep.stream_url;
            let cu_re_url = resolved_urls
                .get(key)
                .map(String::as_str)
                .or(ep.redirect_url.as_deref());

            let cur_mpv_idx =
                find_current_mpv_index(&entries, cu_url, cu_re_url);

            let Some(cur_mpv_idx) = cur_mpv_idx else {
                info!(
                    "redirect_next_ep: current entry not found in mpv \
                     playlist for {key:?}"
                );
                done.insert(key.clone());
                continue;
            };
            let next_mpv_idx = cur_mpv_idx + 1;
            if next_mpv_idx >= entries.len() {
                break 'outer;
            }
            let next_filename = entries
                .get(next_mpv_idx)
                .and_then(|e| e.get("filename"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if next_filename != next_ep.stream_url {
                debug!(
                    next_key = ?next_key,
                    expected = %next_ep.stream_url,
                    got = %next_filename,
                    "redirect_next_ep: next entry filename mismatch, skip"
                );
                continue;
            }

            // Resolve the redirect URL for the next episode.
            let ne_re_url =
                match http.resolve_redirect(&next_ep.stream_url).await {
                    Ok(url) => url,
                    Err(e) => {
                        warn!("redirect_next_ep: resolve_redirect failed: {e}");
                        let n = attempts.entry(key.clone()).or_default();
                        *n += 1;
                        if *n >= 3 {
                            done.insert(key.clone());
                        }
                        continue;
                    }
                };

            if ne_re_url == next_ep.stream_url {
                // No redirect: leave playlist untouched.
                done.insert(key.clone());
                continue;
            }
            // Append the resolved URL with per-file title options passed as a
            // JSON object (handling mpv >= 0.38's `index` parameter via
            // `command-list` detection).
            let new_fmt = match new_loadfile_fmt {
                Some(v) => v,
                None => {
                    let v =
                        crate::mpv::detect_new_loadfile_format_client(&client)
                            .await;
                    new_loadfile_fmt = Some(v);
                    v
                }
            };
            let opts = crate::mpv::LoadOptions {
                media_title: Some(next_ep.media_title.clone()),
                ..crate::mpv::LoadOptions::default()
            };
            let total = entries.len() as i64;
            let ni = next_mpv_idx as i64;
            if crate::mpv::loadfile_client(
                &client,
                &ne_re_url,
                crate::mpv::LoadMode::Append,
                &opts,
                new_fmt,
            )
            .await
            .is_err()
            {
                break 'outer;
            }
            // Register the resolved URL before moving the entry into place so
            // `playlist_completion_loop`, `realtime_playing_feedback_loop`, and
            // `force_playlist_title_loop` can identify it even if mpv ignores
            // `set_property playlist/{idx}/title`.
            if let Ok(mut map) = shared_resolved_urls.lock() {
                map.insert(ne_re_url.clone(), next_key.clone());
            }
            // Set the playlist entry title for the just-appended item so
            // mpv's playlist UI shows the episode name instead of the URL
            // even before that entry starts playing.
            let _ = client
                .command(
                    "set_property",
                    &[
                        serde_json::json!(format!("playlist/{total}/title")),
                        serde_json::json!(next_ep.media_title),
                    ],
                )
                .await;
            // Move the newly appended entry to position ni, pushing the
            // original (unresolved) next entry to ni+1, then remove it.
            if client
                .command(
                    "playlist-move",
                    &[serde_json::json!(total), serde_json::json!(ni)],
                )
                .await
                .is_err()
            {
                break 'outer;
            }
            if client
                .command("playlist-remove", &[serde_json::json!(ni + 1)])
                .await
                .is_err()
            {
                break 'outer;
            }

            info!("redirect_next_ep: resolved {next_key:?} → {ne_re_url}");
            resolved_urls.insert(next_key.clone(), ne_re_url);
            done.insert(key.clone());
        }

        tokio::time::sleep(Duration::from_secs(5)).await;
    }

    info!("redirect_next_ep loop exited");
}

/// Locate the currently playing entry in mpv's `playlist` property by matching
/// against either the original `stream_url` or a previously resolved
/// `redirect_url`.
fn find_current_mpv_index(
    entries: &[serde_json::Value],
    stream_url: &str,
    redirect_url: Option<&str>,
) -> Option<usize> {
    entries.iter().position(|e| {
        let filename = e.get("filename").and_then(|v| v.as_str()).unwrap_or("");
        let is_active =
            e.get("playing").and_then(|v| v.as_bool()).unwrap_or(false)
                || e.get("current").and_then(|v| v.as_bool()).unwrap_or(false);
        is_active
            && (filename == stream_url
                || redirect_url.is_some_and(|re| filename == re))
    })
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use etlp_core::{IntroMarkers, PlaybackData, Server, Subtitle};
    use std::collections::BTreeMap;

    fn dummy_data(media_title: &str, start_sec: i64) -> PlaybackData {
        PlaybackData {
            server: Server::Emby,
            scheme: "http".into(),
            netloc: "localhost:8096".into(),
            api_key: "key".into(),
            device_id: "dev".into(),
            client_id: None,
            play_session_id: "session".into(),
            headers: BTreeMap::new(),
            user_id: "user".into(),
            server_version: "4.8.0".into(),
            item_id: format!("item-{media_title}"),
            media_source_id: "src1".into(),
            rating_key: None,
            file_path: "/mnt/video.mkv".into(),
            source_path: "/mnt/video.mkv".into(),
            basename: "video.mkv".into(),
            media_basename: "video.mkv".into(),
            stream_url: "http://localhost:8096/videos/item1/stream".into(),
            media_path: "/mnt/video.mkv".into(),
            media_title: media_title.into(),
            fake_name: String::new(),
            start_sec,
            total_sec: 3600,
            position: 0.0,
            size: 0,
            completion_percent: 0.0,
            mount_disk_mode: false,
            is_multiple_episodes: false,
            is_strm: false,
            strm_direct: false,
            is_http_source: false,
            is_http_direct_strm: false,
            sub: Subtitle::default(),
            audio_inner_index: None,
            intro: IntroMarkers::default(),
            chapters: Vec::new(),
            order: None,
            index: None,
            is_start_file: true,
            redirect_url: None,
            stop_sec: None,
            item_type: String::new(),
            provider_ids: BTreeMap::new(),
            series_id: String::new(),
            series_name: String::new(),
            original_title: String::new(),
            item_name: String::new(),
            season_number: None,
            premiere_date: None,
            genres: Vec::new(),
        }
    }

    fn make_mgr(data: PlaybackData) -> PlayerManager {
        PlayerManager::new(PlayerHandle::Stub, data)
    }

    // ── collect_stop_times (unit logic, no real player) ──────────────────────

    #[test]
    fn stop_times_populated_after_collect() {
        let data = dummy_data("Anime S01E01", 0);
        let mut mgr = make_mgr(data);
        mgr.stop_times.insert("Anime S01E01".into(), 1800);
        assert_eq!(mgr.stop_times.get("Anime S01E01"), Some(&1800));
    }

    #[test]
    fn stub_handle_reports_no_pid() {
        let data = dummy_data("Anime S01E01", 0);
        let mgr = make_mgr(data);
        // The test stub tracks no OS process, so window activation is skipped.
        assert_eq!(mgr.handle.pid(), None);
    }

    // ── is_seek_jump ─────────────────────────────────────────────────────

    #[test]
    fn seek_jump_slow_report_is_not_a_seek() {
        // A report awaited serially in the poll loop stretches the gap
        // between samples; playback advances through the wait. The old
        // fixed threshold read every one of these as a seek and the
        // slow trailing report re-triggered it indefinitely.
        // 4 s report + 0.5 s poll sleep: position advanced ~4.5 s.
        assert!(!is_seek_jump(100, 105, Duration::from_millis(4500), 1.0));
        // Hung server: 5 s timeout x2 attempts + sleep.
        assert!(!is_seek_jump(100, 111, Duration::from_millis(10500), 1.0));
        // Episode switch End+Start serially slow: ~20 s gap.
        assert!(!is_seek_jump(30, 51, Duration::from_millis(20500), 1.0));
    }

    #[test]
    fn seek_jump_real_seeks_still_detected() {
        let poll = Duration::from_millis(500);
        // +5 s fast-forward key at normal poll cadence.
        assert!(is_seek_jump(100, 105, poll, 1.0));
        // Smallest detected forward jump, and the accepted +3 s
        // residual below it.
        assert!(is_seek_jump(100, 104, poll, 1.0));
        assert!(!is_seek_jump(100, 103, poll, 1.0));
        // Fast-back is symmetric and elapsed never explains it, even
        // after a slow report.
        assert!(is_seek_jump(100, 95, poll, 1.0));
        assert!(is_seek_jump(100, 96, Duration::from_millis(4500), 1.0));
        // A seek during a slow report wait still shows past the
        // raised threshold: 4.5 s of advance + a +5 s seek.
        assert!(is_seek_jump(100, 110, Duration::from_millis(4500), 1.0));
    }

    #[test]
    fn seek_jump_speed_and_stalls_are_not_seeks() {
        let poll = Duration::from_millis(500);
        // Normal advance and up to 6x playback speed (3 s per poll).
        assert!(!is_seek_jump(100, 101, poll, 1.0));
        assert!(!is_seek_jump(100, 102, poll, 1.0)); // 4x
        assert!(!is_seek_jump(100, 103, poll, 1.0)); // 6x
        // 8x steady state: the candidate query reads speed 8, so the
        // threshold covers the 4 s/poll advance. (At the 1x fallback
        // it would trip, as the second assertion pins.)
        assert!(!is_seek_jump(100, 104, poll, 8.0));
        assert!(is_seek_jump(100, 104, poll, 1.0));
        // Frozen position over a long gap: buffering stall, system
        // sleep. Not a seek in either direction.
        assert!(!is_seek_jump(100, 100, Duration::from_secs(30), 1.0));
        assert!(!is_seek_jump(100, 100, Duration::from_secs(3600), 1.0));
        // A large seek during a stall still clears the raised
        // threshold when the position returns.
        assert!(is_seek_jump(100, 160, Duration::from_secs(10), 1.0));
    }

    #[test]
    fn seek_jump_playback_speed_scales_threshold() {
        // Speed playback + slow report: advance is elapsed * speed.
        // Every "not a seek" case here trips the old 1x threshold
        // (3 + elapsed) and would sustain the report loop.
        // 1.5x over a hung-server gap: advance ~15.75 s.
        assert!(!is_seek_jump(100, 116, Duration::from_millis(10500), 1.5));
        // 2x over a 4 s report + poll sleep: advance 9 s.
        assert!(!is_seek_jump(100, 109, Duration::from_millis(4500), 2.0));
        // 4x over the same gap: advance 18 s.
        assert!(!is_seek_jump(100, 118, Duration::from_millis(4500), 4.0));
        // Real seeks at speed still clear the scaled threshold:
        // 2x advance 9 s plus a +10 s seek in the same gap, and a
        // +5 s key at 1.5x normal poll cadence.
        assert!(is_seek_jump(100, 119, Duration::from_millis(4500), 2.0));
        assert!(is_seek_jump(100, 106, Duration::from_millis(500), 1.5));
        // Speed is capped: at 32x over a hung-server gap the
        // threshold stops at 3 + 10.5 * 8 = 87, so a 100 s jump is
        // still a seek instead of being swallowed by a 339 s
        // threshold.
        assert!(is_seek_jump(100, 200, Duration::from_millis(10500), 32.0));
        // Slow motion shrinks the threshold: 0.5x over a 4.5 s gap
        // advances ~2.25 s, so advance + a +5 s seek (jump 7) is
        // detected where the 1x threshold (7.5) swallowed it.
        assert!(is_seek_jump(100, 107, Duration::from_millis(4500), 0.5));
        assert!(!is_seek_jump(100, 107, Duration::from_millis(4500), 1.0));
        // Unusable readings fall back to 1x exactly.
        for bad in [f64::NAN, f64::INFINITY, 0.0, -2.0] {
            assert!(!is_seek_jump(100, 105, Duration::from_millis(4500), bad));
            assert!(is_seek_jump(100, 110, Duration::from_millis(4500), bad));
        }
        assert_eq!(seek_speed(None), 1.0);
        assert_eq!(seek_speed(Some(0.5)), 0.5);
        assert_eq!(seek_speed(Some(32.0)), SEEK_SPEED_CAP);
    }

    #[test]
    fn mpv_null_readings_are_not_real_values() {
        // time-pos: null/missing is unavailable, never position 0;
        // a real 0 stays Some. Guards against regressing to
        // `as_f64().unwrap_or(0.0)` at the poll/redirect sites.
        assert_eq!(mpv_time_pos(Some(&serde_json::Value::Null)), None);
        assert_eq!(mpv_time_pos(None), None);
        assert_eq!(mpv_time_pos(Some(&serde_json::json!(0))), Some(0.0));
        assert_eq!(mpv_time_pos(Some(&serde_json::json!(12.5))), Some(12.5));
        assert_eq!(mpv_time_pos(Some(&serde_json::json!("12"))), None);
        // pause: null/missing keeps the previous state both ways.
        assert!(mpv_pause(Some(&serde_json::Value::Null), true));
        assert!(!mpv_pause(Some(&serde_json::Value::Null), false));
        assert!(mpv_pause(None, true));
        assert!(mpv_pause(Some(&serde_json::json!(true)), false));
        assert!(!mpv_pause(Some(&serde_json::json!(false)), true));
    }

    #[test]
    fn transition_report_due_covers_correction_due() {
        // Normal playing poll, nothing owed.
        assert!(!transition_report_due(false, false, false));
        // Steady paused poll, nothing owed.
        assert!(!transition_report_due(true, true, false));
        // Ordinary pause / resume transitions.
        assert!(transition_report_due(true, false, false));
        assert!(transition_report_due(false, true, false));
        // Placeholder-0 Start, first real sample while playing.
        assert!(transition_report_due(false, false, true));
        // Placeholder-0 Start that began paused: no flip, still owed.
        assert!(transition_report_due(true, true, true));
        // Paused while loading, first real position in the same poll
        // as the toggle: owed regardless of the flip bookkeeping.
        assert!(transition_report_due(true, false, true));
        // Resumed while loading likewise.
        assert!(transition_report_due(false, true, true));
    }

    #[test]
    fn start_pos_correction_retries_failed_report_at_cadence() {
        let t0 = std::time::Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        let mut correction = StartPosCorrection::default();
        // Nothing owed: never due, and a failed ordinary report
        // does not arm a correction.
        assert!(!correction.due(at(0)));
        correction.on_report(at(0), false);
        assert!(!correction.due(at(3600)));

        // Placeholder-0 Start: first real sample is due at once.
        correction.arm();
        assert!(correction.due(at(0)));
        // Failed correction (e.g. while paused): retained, not
        // retried inside the interval, due again at expiry. The
        // old clear-before-request logic lost it here.
        correction.on_report(at(0), false);
        assert!(!correction.due(at(1)));
        assert!(!correction.due(at(29)));
        assert!(correction.due(at(30)));
        // Repeated failure keeps the same cadence, never faster.
        correction.on_report(at(30), false);
        assert!(!correction.due(at(59)));
        assert!(correction.due(at(60)));
        // Success discharges it for good.
        correction.on_report(at(60), true);
        assert!(!correction.due(at(90)));
        assert!(!correction.due(at(3600)));

        // First-try success clears immediately.
        correction.arm();
        correction.on_report(at(0), true);
        assert!(!correction.due(at(30)));

        // Episode switch / unmatched clears a pending retry, and
        // re-arming for a new placeholder Start is due at once
        // rather than inheriting the old attempt time.
        correction.arm();
        correction.on_report(at(0), false);
        correction.clear();
        assert!(!correction.due(at(3600)));
        correction.arm();
        assert!(correction.due(at(1)));
    }

    #[tokio::test]
    async fn detect_seek_queries_speed_only_for_candidates() {
        use std::cell::Cell;

        let t0 = std::time::Instant::now();
        let poll = t0 + Duration::from_millis(500);

        // Normal advance and the +3 s residual boundary: no query,
        // no seek. An unconditional query would break the zero-IPC
        // steady state this gate exists for.
        for pos in [101, 103] {
            let calls = Cell::new(0);
            let seeked = detect_seek(Some((100, t0)), pos, poll, || {
                calls.set(calls.get() + 1);
                async { Some(1.0) }
            })
            .await;
            assert!(!seeked, "pos {pos} must not be a seek");
            assert_eq!(calls.get(), 0, "pos {pos} must not query speed");
        }

        // Backward seek: detected without querying — speed only
        // explains forward motion.
        let calls = Cell::new(0);
        let seeked = detect_seek(Some((100, t0)), 95, poll, || {
            calls.set(calls.get() + 1);
            async { Some(4.0) }
        })
        .await;
        assert!(seeked);
        assert_eq!(calls.get(), 0, "backward jump must not query speed");

        // No baseline (first poll / after episode switch): no
        // query, no seek, however far the position sits.
        let calls = Cell::new(0);
        let seeked = detect_seek(None, 500, poll, || {
            calls.set(calls.get() + 1);
            async { Some(1.0) }
        })
        .await;
        assert!(!seeked);
        assert_eq!(calls.get(), 0);

        // Candidate: 1.5x over a hung-server gap queries exactly
        // once and the scaled threshold clears it. Never querying
        // (or ignoring the reading) would misread this as a seek.
        let calls = Cell::new(0);
        let seeked = detect_seek(
            Some((100, t0)),
            116,
            t0 + Duration::from_millis(10500),
            || {
                calls.set(calls.get() + 1);
                async { Some(1.5) }
            },
        )
        .await;
        assert!(!seeked);
        assert_eq!(calls.get(), 1);

        // Slow motion candidate: the 3 s floor lets the query run
        // so the shrunken threshold detects the +5 s seek.
        let calls = Cell::new(0);
        let seeked = detect_seek(
            Some((100, t0)),
            107,
            t0 + Duration::from_millis(4500),
            || {
                calls.set(calls.get() + 1);
                async { Some(0.5) }
            },
        )
        .await;
        assert!(seeked);
        assert_eq!(calls.get(), 1);

        // Failed query (None) falls back to exactly the 1x rule and
        // still answers: slow-report advance is not a seek, advance
        // plus a real seek is. It must not error out or exit.
        for (pos, expected) in [(105, false), (110, true)] {
            let calls = Cell::new(0);
            let seeked = detect_seek(
                Some((100, t0)),
                pos,
                t0 + Duration::from_millis(4500),
                || {
                    calls.set(calls.get() + 1);
                    async { None::<f64> }
                },
            )
            .await;
            assert_eq!(seeked, expected, "pos {pos} at 1x fallback");
            assert_eq!(calls.get(), 1);
        }
    }

    // ── SeekReportCoalescer ──────────────────────────────────────────────

    fn at(base: std::time::Instant, secs: u64) -> std::time::Instant {
        base + Duration::from_secs(secs)
    }

    #[test]
    fn seek_coalescer_first_seek_immediate_then_trailing() {
        let t0 = std::time::Instant::now();
        let mut gate = SeekReportCoalescer::default();
        // First large seek reports immediately.
        assert!(gate.on_playing_poll(t0, true, false));
        // Continuous scrubbing inside the window: all suppressed.
        for secs in 1..30 {
            assert!(
                !gate.on_playing_poll(at(t0, secs), true, false),
                "seek at +{secs}s must be coalesced"
            );
        }
        // Settled, no more seeks: exactly one trailing report at expiry.
        assert!(gate.on_playing_poll(at(t0, 30), false, false));
        assert!(!gate.on_playing_poll(at(t0, 31), false, false));
        // The trailing report re-anchors the window: a seek 1 s later is
        // coalesced again, not immediate.
        assert!(!gate.on_playing_poll(at(t0, 31), true, false));
        assert!(gate.on_playing_poll(at(t0, 60), false, false));
    }

    #[test]
    fn seek_coalescer_single_seek_has_no_trailing() {
        let t0 = std::time::Instant::now();
        let mut gate = SeekReportCoalescer::default();
        assert!(gate.on_playing_poll(t0, true, false));
        // Normal playback afterwards: no trailing, and a seek after the
        // window is immediate again.
        assert!(!gate.on_playing_poll(at(t0, 30), false, false));
        assert!(gate.on_playing_poll(at(t0, 31), true, false));
        // A seek landing exactly at expiry while a trailing is owed
        // reports immediately and clears the pending flag: no second
        // trailing at the next expiry. Same for the trailing report
        // itself.
        let mut gate = SeekReportCoalescer::default();
        assert!(gate.on_playing_poll(t0, true, false));
        assert!(!gate.on_playing_poll(at(t0, 4), true, false));
        assert!(gate.on_playing_poll(at(t0, 30), true, false));
        assert!(!gate.on_playing_poll(at(t0, 60), false, false));
        let mut gate = SeekReportCoalescer::default();
        assert!(gate.on_playing_poll(t0, true, false));
        assert!(!gate.on_playing_poll(at(t0, 4), true, false));
        assert!(gate.on_playing_poll(at(t0, 30), false, false));
        assert!(!gate.on_playing_poll(at(t0, 60), false, false));
    }

    #[test]
    fn seek_coalescer_scrub_past_window_reports_once_per_window() {
        let t0 = std::time::Instant::now();
        let mut gate = SeekReportCoalescer::default();
        let mut reports = 0;
        // Scrubbing continuously for 95 s, a seek on every poll.
        for secs in 0..=95 {
            if gate.on_playing_poll(at(t0, secs), true, false) {
                reports += 1;
            }
        }
        // t=0, 30, 60, 90: one per window, never a stream.
        assert_eq!(reports, 4);
    }

    #[test]
    fn seek_coalescer_transition_report_anchors_window() {
        let t0 = std::time::Instant::now();
        let mut gate = SeekReportCoalescer::default();
        assert!(gate.on_playing_poll(t0, true, false));
        assert!(!gate.on_playing_poll(at(t0, 3), true, false));
        // Pause transition at +4 s reported the position itself: no
        // trailing owed, and it re-anchors the window.
        gate.on_transition_report(at(t0, 4));
        assert!(!gate.on_playing_poll(at(t0, 30), false, false));
        // At the transition-anchored expiry (+4+30 s) still no
        // trailing: the transition cleared the pending flag, not
        // just re-anchored the window.
        assert!(!gate.on_playing_poll(at(t0, 34), false, false));
        // A seek right after resuming coalesces against the resume
        // report instead of pairing with it; trailing at +30 s.
        let mut gate = SeekReportCoalescer::default();
        gate.on_transition_report(t0);
        assert!(!gate.on_playing_poll(at(t0, 1), true, false));
        assert!(gate.on_playing_poll(at(t0, 30), false, false));
        // A seek after the window is immediate again.
        let mut gate = SeekReportCoalescer::default();
        gate.on_transition_report(t0);
        assert!(gate.on_playing_poll(at(t0, 31), true, false));
    }

    #[test]
    fn seek_coalescer_reset_makes_next_seek_immediate() {
        let t0 = std::time::Instant::now();
        let mut gate = SeekReportCoalescer::default();
        assert!(gate.on_playing_poll(t0, true, false));
        assert!(!gate.on_playing_poll(at(t0, 2), true, false));
        // Episode switch: pending trailing dropped, first seek immediate.
        gate.reset();
        assert!(!gate.on_playing_poll(at(t0, 3), false, false));
        assert!(gate.on_playing_poll(at(t0, 3), true, false));
    }

    #[test]
    fn seek_coalescer_heartbeat_satisfies_pending() {
        let t0 = std::time::Instant::now();
        let mut gate = SeekReportCoalescer::default();
        assert!(gate.on_playing_poll(t0, true, false));
        assert!(!gate.on_playing_poll(at(t0, 4), true, false));
        // Heartbeat due inside the window: one report covers both, and
        // no trailing follows at expiry. (Gate-level timing: in the
        // real loop the heartbeat timer restarts after the report
        // returns while the window anchors before it is sent, so a
        // pending trailing can fire first instead — still one report,
        // and it restarts the heartbeat timer.)
        assert!(gate.on_playing_poll(at(t0, 6), false, true));
        assert!(!gate.on_playing_poll(at(t0, 30), false, false));
        // At the heartbeat-anchored expiry (+6+30 s) still no
        // trailing: the heartbeat cleared the pending flag, not
        // just re-anchored the window.
        assert!(!gate.on_playing_poll(at(t0, 36), false, false));
        // A plain heartbeat anchors the window too: a seek 1 s later
        // coalesces into the trailing report at expiry instead of
        // pairing with the heartbeat.
        let mut gate = SeekReportCoalescer::default();
        assert!(gate.on_playing_poll(t0, false, true));
        assert!(!gate.on_playing_poll(at(t0, 1), true, false));
        assert!(gate.on_playing_poll(at(t0, 30), false, false));
        // A seek after the window is immediate again.
        let mut gate = SeekReportCoalescer::default();
        assert!(gate.on_playing_poll(t0, false, true));
        assert!(gate.on_playing_poll(at(t0, 31), true, false));
        // Heartbeat coinciding with a seek anchors the window.
        let mut gate = SeekReportCoalescer::default();
        assert!(gate.on_playing_poll(t0, true, true));
        assert!(!gate.on_playing_poll(at(t0, 5), true, false));
        assert!(gate.on_playing_poll(at(t0, 30), false, false));
    }

    #[test]
    fn progress_report_intervals_are_30s() {
        // Pin the cadence: 30 s heartbeat and 30 s seek coalescing
        // (2 reports/minute worst case, a third of Tsukimi's ~10 s
        // rhythm). Changing either is a deliberate product decision,
        // not a drive-by edit.
        assert_eq!(PROGRESS_INTERVAL_SECS, 30);
        assert_eq!(SEEK_REPORT_COALESCE_SECS, 30);
    }

    #[test]
    fn register_playlist_stores_episode() {
        let data = dummy_data("Anime S01E01", 0);
        let ep2 = dummy_data("Anime S01E02", 0);
        let mut mgr = make_mgr(data);
        mgr.register_playlist("Anime S01E02".into(), ep2);
        assert!(mgr.playlist.contains_key("Anime S01E02"));
    }

    // ── collect_stop_times playlist merge ─────────────────────────────────────

    #[tokio::test]
    async fn collect_merges_completed_playlist_episodes() {
        let completion_sec =
            (3600.0 * etlp_core::PLAYBACK_COMPLETION_RATIO).round() as i64;
        let mut mgr = make_mgr(dummy_data("Anime S01E01", 0));
        mgr.register_playlist(
            "Anime S01E01".into(),
            dummy_data("Anime S01E01", 0),
        );
        mgr.register_playlist(
            "Anime S01E02".into(),
            dummy_data("Anime S01E02", 0),
        );
        mgr.register_playlist(
            "Anime S01E03".into(),
            dummy_data("Anime S01E03", 0),
        );

        {
            let mut stops = mgr.playlist_stops.lock().unwrap();
            stops.insert("Anime S01E01".into(), 1000); // primary: kept regardless
            stops.insert("Anime S01E02".into(), completion_sec);
            stops.insert("Anime S01E03".into(), completion_sec - 1);
        }

        // The Stub handle returns None from stop_sec(), so only the merged
        // playlist data drives the result.
        mgr.collect_stop_times().await;

        assert_eq!(mgr.stop_times.get("Anime S01E01"), Some(&1000));
        assert_eq!(mgr.stop_times.get("Anime S01E02"), Some(&completion_sec));
        assert!(
            !mgr.stop_times.contains_key("Anime S01E03"),
            "a later episode below the threshold must not be marked"
        );
    }

    // ── completed_entries completion flag ─────────────────────────────────────

    #[test]
    fn completed_entries_flags_watched_vs_in_progress() {
        let completion_sec =
            (3600.0 * etlp_core::PLAYBACK_COMPLETION_RATIO).round() as i64;
        let mut mgr = make_mgr(dummy_data("Anime S01E01", 0));
        mgr.register_playlist(
            "Anime S01E01".into(),
            dummy_data("Anime S01E01", 0),
        );
        mgr.register_playlist(
            "Anime S01E02".into(),
            dummy_data("Anime S01E02", 0),
        );
        mgr.stop_times.insert("Anime S01E01".into(), 1800); // 50 %: watching
        mgr.stop_times.insert("Anime S01E02".into(), completion_sec);

        let entries = mgr.completed_entries();
        let by_title = |title: &str| {
            entries
                .iter()
                .find(|e| e.data.media_title == title)
                .copied()
                .unwrap()
        };

        let e1 = by_title("Anime S01E01");
        assert!(!e1.completed, "50 % must report as in-progress");
        assert!((e1.progress - 50.0).abs() < 0.001);

        let e2 = by_title("Anime S01E02");
        assert!(e2.completed, "completion threshold must report as watched");
        assert!(
            (e2.progress - etlp_core::PLAYBACK_COMPLETION_PERCENT).abs()
                < 0.001
        );
    }

    #[test]
    fn completed_entries_respects_custom_completion_threshold() {
        let mut d1 = dummy_data("Anime S01E01", 0);
        d1.completion_percent = 80.0;
        let mut mgr = make_mgr(d1.clone());
        mgr.register_playlist("Anime S01E01".into(), d1);
        mgr.stop_times.insert("Anime S01E01".into(), 2880); // 80 % of 3600

        let entries = mgr.completed_entries();
        assert!(
            entries.first().is_some_and(|e| e.completed),
            "80 % must complete when threshold is 80 %"
        );
    }

    #[test]
    fn completed_entries_progress_zero_when_duration_unknown() {
        let mut data = dummy_data("Movie", 0);
        data.total_sec = 0; // unknown runtime
        let mut mgr = make_mgr(data);
        mgr.stop_times.insert("Movie".into(), 1200);

        let entries = mgr.completed_entries();
        let e = entries.first().unwrap();
        assert!(!e.completed);
        assert_eq!(e.progress, 0.0);
    }

    // ── multi-visit completion tracking ───────────────────────────────────────

    const EP1: &str = "Anime S01E01";
    const EP2: &str = "Anime S01E02";
    const EP3: &str = "Anime S01E03";
    /// 90 % of the 3600 s fixture runtime.
    const DONE: i64 = 3240;

    fn playlist_mgr() -> PlayerManager {
        let mut mgr = make_mgr(dummy_data(EP1, 0));
        for t in [EP1, EP2, EP3] {
            mgr.register_playlist(t.into(), dummy_data(t, 0));
        }
        mgr
    }

    /// Feed a sequence of `(title, pos)` mpv polls through the tracker.
    fn simulate(mgr: &PlayerManager, polls: &[(&str, Option<i64>)]) {
        let mut tracker = VisitTracker::default();
        let cx = VisitContext {
            playlist: &mgr.playlist,
            stops: &mgr.playlist_stops,
            completed: &mgr.completed_episodes,
            durations: &mgr.playlist_durations,
        };
        for (title, pos) in polls {
            tracker.observe(title, *pos, &cx);
        }
    }

    fn entry<'a>(entries: &'a [SyncEntry<'a>], title: &str) -> SyncEntry<'a> {
        *entries
            .iter()
            .find(|e| e.data.media_title == title)
            .unwrap_or_else(|| panic!("no entry for {title}"))
    }

    /// 漏标: EP1 finished, moved on, came back to EP1 and quit near the start.
    /// EP1 must still be written back at its completed position and synced
    /// as watched (Trakt history / Bangumi), not scrobbled as in-progress.
    #[tokio::test]
    async fn revisited_completed_episode_stays_watched() {
        let mut mgr = playlist_mgr();
        simulate(
            &mgr,
            &[
                (EP1, Some(100)),
                (EP1, Some(DONE)),
                (EP2, None), // loading
                (EP2, Some(30)),
                (EP1, Some(0)),
                (EP1, Some(5)),
            ],
        );
        mgr.collect_stop_times().await;

        assert_eq!(mgr.stop_times.get(EP1), Some(&DONE));
        let entries = mgr.completed_entries();
        assert!(entry(&entries, EP1).completed, "EP1 must sync as watched");
        // EP2 was only sampled (30 s) and is not the opened episode.
        assert!(!mgr.stop_times.contains_key(EP2));
    }

    /// 错标: seeking past threshold and back to the start *before* leaving
    /// episode must not mark it watched.
    #[tokio::test]
    async fn seek_past_threshold_then_back_is_not_completed() {
        let mut mgr = playlist_mgr();
        simulate(
            &mgr,
            &[
                (EP2, Some(10)),
                (EP2, Some(DONE)),
                (EP2, Some(0)), // dragged back to 0 s
                (EP3, Some(20)),
            ],
        );
        mgr.collect_stop_times().await;

        assert!(
            mgr.completed_episodes.lock().unwrap().is_empty(),
            "EP2 was left at 0 s"
        );
        assert!(!mgr.stop_times.contains_key(EP2));
        assert!(mgr.completed_entries().iter().all(|e| !e.completed));
    }

    /// Seeking the opened episode back to 0 s must record 0 (reset), not the
    /// stale later position.
    #[tokio::test]
    async fn seek_to_zero_overwrites_stale_position() {
        let mut mgr = playlist_mgr();
        simulate(&mgr, &[(EP1, Some(DONE)), (EP1, Some(0))]);
        mgr.collect_stop_times().await;

        assert_eq!(mgr.stop_times.get(EP1), Some(&0));
        assert!(!entry(&mgr.completed_entries(), EP1).completed);
    }

    /// Episodes played straight through (auto-advance) are all synced.
    #[tokio::test]
    async fn continuous_playback_marks_each_finished_episode() {
        let mut mgr = playlist_mgr();
        simulate(
            &mgr,
            &[
                (EP1, Some(3590)),
                (EP2, Some(0)),
                (EP2, Some(3595)),
                (EP3, Some(100)),
            ],
        );
        mgr.collect_stop_times().await;

        let entries = mgr.completed_entries();
        assert!(entry(&entries, EP1).completed);
        assert!(entry(&entries, EP2).completed);
        assert!(!mgr.stop_times.contains_key(EP3));
    }

    /// The opened episode is matched by item id when its playlist title
    /// differs from the click-payload title (remote `.strm` versions), so its
    /// progress is not silently dropped.
    #[tokio::test]
    async fn primary_matched_by_item_id_when_title_differs() {
        let mut data = dummy_data("Show S01E54.strm", 0);
        data.item_id = "item-Show S01E54.mp4".into();
        let mut mgr = make_mgr(data);
        for t in ["Show S01E54.mp4", "Show S01E55.mp4"] {
            mgr.register_playlist(t.into(), dummy_data(t, 0));
        }
        simulate(&mgr, &[("Show S01E54.mp4", Some(1050))]);
        mgr.collect_stop_times().await;

        assert_eq!(mgr.stop_times.get("Show S01E54.mp4"), Some(&1050));
        assert_eq!(mgr.completed_entries().len(), 1);
    }

    #[test]
    fn effective_stop_prefers_latest_completed_visit() {
        let ep = dummy_data(EP1, 0);
        assert_eq!(effective_stop_sec(Some(&ep), 5, None, None), 5);
        assert_eq!(effective_stop_sec(Some(&ep), 5, Some(DONE), None), DONE);
        // Latest visit itself completed: keep the real position.
        assert_eq!(effective_stop_sec(Some(&ep), 3500, Some(DONE), None), 3500);
    }

    /// Without the old 20 s guard a stop close to the start is still kept.
    #[tokio::test]
    async fn short_session_progress_is_kept() {
        let mut mgr = playlist_mgr();
        mgr.data.start_sec = 500;
        simulate(&mgr, &[(EP1, Some(500)), (EP1, Some(505))]);
        mgr.collect_stop_times().await;
        assert_eq!(mgr.stop_times.get(EP1), Some(&505));
    }

    /// Exiting on a later episode saves its progress as active-at-exit.
    #[tokio::test]
    async fn exit_on_later_episode_saves_active_progress() {
        let mut mgr = playlist_mgr();
        *mgr.active_episode.lock().unwrap() = Some(EP2.into());
        {
            let mut stops = mgr.playlist_stops.lock().unwrap();
            stops.insert(EP1.into(), DONE);
            stops.insert(EP2.into(), 500); // 500s in EP2 (< 80%)
        }
        mgr.completed_episodes
            .lock()
            .unwrap()
            .insert(EP1.into(), DONE);
        mgr.collect_stop_times().await;

        assert_eq!(mgr.stop_times.get(EP1), Some(&DONE));
        assert_eq!(mgr.stop_times.get(EP2), Some(&500));
        let entries = mgr.completed_entries();
        assert!(entry(&entries, EP1).completed);
        assert!(!entry(&entries, EP2).completed);
    }

    #[tokio::test]
    async fn write_progress_skips_failed_or_short_delta()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        // Should NOT receive any Stopped call
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 0);
        data.netloc = host;
        data.start_sec = 100;

        let mut mgr = PlayerManager::new(PlayerHandle::Stub, data);
        // delta is 5s (< 20s) and realtime_started is true
        mgr.realtime_started.store(true, Ordering::Release);
        mgr.stop_times.insert("EP1".into(), 105);

        let http = HttpClient::new()?;
        mgr.write_progress(&http).await;
        Ok(())
    }

    #[tokio::test]
    async fn write_progress_strm_short_video_completed_not_skipped()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/emby/Users/user/PlayedItems/item-EP1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 0);
        data.netloc = host;
        data.total_sec = 86_400; // missing runtime sentinel

        let mut mgr = PlayerManager::new(PlayerHandle::Stub, data);
        // Short video: mpv probed total duration is 15s (< 20s)
        mgr.total_secs.insert("EP1".into(), 15);
        // Watched 15s (100% completed)
        mgr.stop_times.insert("EP1".into(), 15);

        let http = HttpClient::new()?;
        mgr.write_progress(&http).await;
        Ok(())
    }

    #[tokio::test]
    async fn write_progress_strm_completed_skips_playback_info() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        // Should NOT receive PlaybackInfo
        Mock::given(method("GET"))
            .and(path("/emby/Items/item-EP1/PlaybackInfo"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/emby/Users/user/PlayedItems/item-EP1"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 0);
        data.netloc = host;
        data.total_sec = 86_400; // missing runtime sentinel

        let mut mgr = PlayerManager::new(PlayerHandle::Stub, data);
        mgr.total_secs.insert("EP1".into(), 1000);
        // 950s out of 1000s (> 90%)
        mgr.stop_times.insert("EP1".into(), 950);

        let http = HttpClient::new().unwrap();
        mgr.write_progress(&http).await;
    }

    #[tokio::test]
    async fn write_progress_strm_incomplete_fetches_playback_info() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        // Should call PlaybackInfo once
        Mock::given(method("GET"))
            .and(path("/emby/Items/item-EP1/PlaybackInfo"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "MediaSources": [{
                        "Id": "src1",
                        "RunTimeTicks": 1000 * 10_000_000i64
                    }]
                }),
            ))
            .expect(1)
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&mock_server)
            .await;

        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 0);
        data.netloc = host;
        data.total_sec = 86_400; // missing runtime sentinel

        let mut mgr = PlayerManager::new(PlayerHandle::Stub, data);
        mgr.total_secs.insert("EP1".into(), 1000);
        // 200s out of 1000s (20% < 90%)
        mgr.stop_times.insert("EP1".into(), 200);

        let http = HttpClient::new().unwrap();
        mgr.write_progress(&http).await;
    }

    #[test]
    fn find_current_mpv_index_matches_stream_or_resolved_redirect_url() {
        let entries = vec![
            serde_json::json!({
                "filename": "https://emby.example/ep1",
                "playing": false,
                "current": false,
            }),
            serde_json::json!({
                "filename": "https://cdn.example/stream?sign=abc",
                "playing": true,
                "current": true,
            }),
            serde_json::json!({
                "filename": "https://emby.example/ep3",
                "playing": false,
                "current": false,
            }),
        ];
        // Without the resolved redirect URL recorded, ep2 cannot be matched.
        assert_eq!(
            find_current_mpv_index(&entries, "https://emby.example/ep2", None),
            None
        );
        // Once the redirect URL from the previous episode is recorded, ep2 matches.
        assert_eq!(
            find_current_mpv_index(
                &entries,
                "https://emby.example/ep2",
                Some("https://cdn.example/stream?sign=abc"),
            ),
            Some(1)
        );
    }

    #[test]
    fn resolve_episode_key_matches_by_entry_title_and_filename() {
        let mut ep1 = dummy_data(EP1, 0);
        ep1.media_path = "https://emby.example/stream/1".into();
        ep1.stream_url = "https://emby.example/stream/1".into();
        let mut ep2 = dummy_data(EP2, 0);
        ep2.media_path = "https://emby.example/stream/2".into();
        ep2.stream_url = "https://emby.example/stream/2".into();
        ep2.redirect_url = Some("https://cdn.example/ep2.mkv".into());

        let mut playlist = HashMap::new();
        playlist.insert(EP1.to_owned(), ep1);
        playlist.insert(EP2.to_owned(), ep2);

        // Matches by `#EXTINF` entry title regardless of playlist position.
        let matched = resolve_episode_key(
            Some(EP2),
            None,
            Some(EP1),
            &playlist,
            None,
            None,
        );
        assert_eq!(matched.map(|(k, _)| k), Some(EP2.to_owned()));

        // Falls back to entry filename (stream_url / redirect_url) when entry
        // title is absent (e.g. loadfile append fallback).
        let by_redirect = resolve_episode_key(
            None,
            Some("https://cdn.example/ep2.mkv"),
            Some(EP1),
            &playlist,
            None,
            None,
        );
        assert_eq!(by_redirect.map(|(k, _)| k), Some(EP2.to_owned()));
    }

    #[test]
    fn resolve_episode_key_matches_shared_resolved_redirect_url() {
        let mut ep2 = dummy_data(EP2, 0);
        ep2.media_path = "https://emby.example/stream/2".into();
        ep2.stream_url = "https://emby.example/stream/2".into();
        ep2.redirect_url = None;

        let mut playlist = HashMap::new();
        playlist.insert(EP2.to_owned(), ep2);

        let mut resolved_urls = HashMap::new();
        resolved_urls.insert(
            "https://cdn.example/signed-ep2.mkv".to_owned(),
            EP2.to_owned(),
        );

        // When `redirect_next_ep_loop` replaces EP2 via `loadfile`, mpv has no
        // `playlist/{pos}/title`; `shared_resolved_urls` identifies EP2.
        let matched = resolve_episode_key(
            None,
            Some("https://cdn.example/signed-ep2.mkv"),
            None,
            &playlist,
            None,
            Some(&resolved_urls),
        );
        assert_eq!(matched.map(|(k, _)| k), Some(EP2.to_owned()));
    }

    #[test]
    fn resolve_episode_key_ignores_stale_media_title_for_external_entry() {
        let mut ep1 = dummy_data(EP1, 0);
        ep1.media_path = "https://emby.example/stream/1".into();
        let mut playlist = HashMap::new();
        playlist.insert(EP1.to_owned(), ep1.clone());

        // External video inserted into mpv's playlist (e.g. another anime):
        // even if global `force-media-title` is still stale as EP1, we must
        // NOT attribute it to EP1.
        let external_with_title = resolve_episode_key(
            Some("Other Anime S04E15"),
            Some("https://other.example/ep15.mkv"),
            Some(EP1),
            &playlist,
            Some(&ep1),
            None,
        );
        assert!(external_with_title.is_none());

        let external_filename_only = resolve_episode_key(
            None,
            Some("/videos/other_show.mkv"),
            Some(EP1),
            &playlist,
            Some(&ep1),
            None,
        );
        assert!(external_filename_only.is_none());
    }

    #[test]
    fn resolve_episode_key_falls_back_to_media_title_only_without_entry_info() {
        let ep1 = dummy_data(EP1, 0);
        let playlist = HashMap::new();

        // Single-file session where mpv has not exposed playlist entry props.
        let matched = resolve_episode_key(
            None,
            None,
            Some(EP1),
            &playlist,
            Some(&ep1),
            None,
        );
        assert_eq!(matched.map(|(k, _)| k), Some(EP1.to_owned()));
    }

    #[tokio::test]
    async fn leaving_episode_for_external_video_settles_completed_state() {
        let mut mgr = playlist_mgr();
        let mut tracker = VisitTracker::default();
        let cx = VisitContext {
            playlist: &mgr.playlist,
            stops: &mgr.playlist_stops,
            completed: &mgr.completed_episodes,
            durations: &mgr.playlist_durations,
        };
        // Watch EP1 past completion, switch to an external video, then return
        // to EP1 at 5 s and quit. EP1 must remain completed.
        tracker.observe(EP1, Some(DONE), &cx);
        tracker.leave_current(&cx);
        tracker.observe(EP1, Some(5), &cx);
        mgr.collect_stop_times().await;

        assert_eq!(mgr.stop_times.get(EP1), Some(&DONE));
        let entries = mgr.completed_entries();
        assert!(entry(&entries, EP1).completed);
    }

    // ── mock MpvClient loop integration tests ─────────────────────────────────

    /// Create a mock `MpvClient` backed by an in-memory duplex stream.
    fn make_mock_mpv_client() -> (MpvClient, tokio::io::DuplexStream) {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (r, w) = tokio::io::split(client_io);
        let client = MpvClient::from_halves(Box::new(r), Box::new(w), None);
        (client, server_io)
    }

    /// Drive a mock mpv IPC server until `handler` returns `None` (disconnect).
    fn spawn_mock_mpv(
        server: tokio::io::DuplexStream,
        mut handler: impl FnMut(&[serde_json::Value]) -> Option<serde_json::Value>
        + Send
        + 'static,
    ) -> tokio::task::JoinHandle<()> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(server);
            let mut reader = BufReader::new(r);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    break;
                }
                let Ok(req) = serde_json::from_str::<serde_json::Value>(
                    line.trim_end_matches('\n'),
                ) else {
                    break;
                };
                let Some(id) = req.get("request_id").and_then(|v| v.as_u64())
                else {
                    break;
                };
                let cmd = req
                    .get("command")
                    .and_then(|v| v.as_array())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let Some(data) = handler(cmd) else {
                    break;
                };
                let resp = serde_json::json!({
                    "request_id": id,
                    "error": "success",
                    "data": data,
                });
                let Ok(mut bytes) = serde_json::to_vec(&resp) else {
                    break;
                };
                bytes.push(b'\n');
                if w.write_all(&bytes).await.is_err() {
                    break;
                }
            }
        })
    }

    /// End-to-end loop test through mock mpv IPC covering:
    /// 1. Reordered playlist (EP2 moved to index 0 where `ordered_playlist[0]`
    ///    is EP1) — must attribute progress to EP2, never EP1.
    /// 2. Switching to an external video while `media-title` is still stale as
    ///    EP2 and `time-pos` is 5 s (simulating the `0469c52` race window) —
    ///    must settle EP2 as completed without overwriting it with 5 s.
    /// 3. Switching to a `redirect_next_ep_loop`-replaced EP3 whose
    ///    `playlist/{pos}/title` is null — must match via shared `resolved_urls`.
    #[tokio::test]
    async fn completion_loop_tracks_reordered_external_and_resolved_entries() {
        use serde_json::json;

        let (client, server) = make_mock_mpv_client();
        let ep1 = dummy_data(EP1, 0);
        let ep2 = dummy_data(EP2, 0);
        let ep3 = dummy_data(EP3, 0);

        let mut playlist = HashMap::new();
        playlist.insert(EP1.to_owned(), ep1.clone());
        playlist.insert(EP2.to_owned(), ep2.clone());
        playlist.insert(EP3.to_owned(), ep3.clone());
        // Static initial order: [EP1, EP2, EP3] — intentionally mismatched
        // against the reordered mpv indices below.
        let ordered_playlist = vec![ep1, ep2, ep3];

        let stops = Arc::new(Mutex::new(HashMap::new()));
        let completed = Arc::new(Mutex::new(HashMap::new()));
        let active = Arc::new(Mutex::new(Some(EP1.to_owned())));
        let durations = Arc::new(Mutex::new(HashMap::new()));
        let resolved_urls = Arc::new(Mutex::new(HashMap::from([(
            "https://cdn.example/resolved-ep3.mkv".to_owned(),
            EP3.to_owned(),
        )])));

        let mut poll = 0usize;
        let server_task = spawn_mock_mpv(server, move |cmd| {
            let prop = cmd.get(1).and_then(|v| v.as_str()).unwrap_or("");
            if prop == "playlist-pos" {
                poll += 1;
                return match poll {
                    1 => Some(json!(0)),
                    2 => Some(json!(1)),
                    3 => Some(json!(2)),
                    _ => None, // disconnect after 3 polls
                };
            }
            match (poll, prop) {
                // Poll 1: EP2 reordered to index 0, watched past threshold.
                (1, "playlist/0/title") => Some(json!(EP2)),
                (1, "time-pos") => Some(json!(3300.0)),
                (1, "duration") => Some(json!(3600.0)),

                // Poll 2: External video at index 1 with stale `media-title`
                // still showing EP2 and `time-pos = 5`.
                (2, "playlist/1/title") => Some(json!("Other Anime S04E15")),
                (2, "playlist/1/filename") => {
                    Some(json!("https://other.example/ep15.mkv"))
                }
                (2, "media-title") => Some(json!(EP2)),
                (2, "time-pos") => Some(json!(5.0)),

                // Poll 3: Redirect-resolved EP3 at index 2 with null title.
                (3, "playlist/2/title") => Some(serde_json::Value::Null),
                (3, "playlist/2/filename") => {
                    Some(json!("https://cdn.example/resolved-ep3.mkv"))
                }
                (3, "time-pos") => Some(json!(3400.0)),
                (3, "duration") => Some(json!(3600.0)),

                _ => Some(serde_json::Value::Null),
            }
        });

        playlist_completion_loop(
            client,
            playlist,
            ordered_playlist,
            stops.clone(),
            completed.clone(),
            active.clone(),
            durations,
            resolved_urls,
        )
        .await;
        let _ = server_task.await;

        let stops_map = stops.lock().unwrap();
        let comp_map = completed.lock().unwrap();
        assert!(
            !stops_map.contains_key(EP1),
            "EP1 must not be polluted by reordered index 0"
        );
        assert_eq!(stops_map.get(EP2), Some(&3300));
        assert_eq!(comp_map.get(EP2), Some(&3300));
        assert_eq!(stops_map.get(EP3), Some(&3400));
        assert_eq!(comp_map.get(EP3), Some(&3400));
        assert_eq!(*active.lock().unwrap(), Some(EP3.to_owned()));
    }

    /// Exiting while playing an external video clears `active_episode` so
    /// `collect_stop_times` does not overwrite the previous episode's stop
    /// time with the external video's exit position.
    #[tokio::test]
    async fn completion_loop_clears_active_episode_on_external_video_exit() {
        use serde_json::json;

        let (client, server) = make_mock_mpv_client();
        let ep1 = dummy_data(EP1, 0);
        let ep2 = dummy_data(EP2, 0);
        let mut playlist = HashMap::new();
        playlist.insert(EP1.to_owned(), ep1.clone());
        playlist.insert(EP2.to_owned(), ep2.clone());

        let stops = Arc::new(Mutex::new(HashMap::new()));
        let completed = Arc::new(Mutex::new(HashMap::new()));
        let active = Arc::new(Mutex::new(Some(EP1.to_owned())));
        let durations = Arc::new(Mutex::new(HashMap::new()));
        let resolved_urls = Arc::new(Mutex::new(HashMap::new()));

        let mut poll = 0usize;
        let server_task = spawn_mock_mpv(server, move |cmd| {
            let prop = cmd.get(1).and_then(|v| v.as_str()).unwrap_or("");
            if prop == "playlist-pos" {
                poll += 1;
                return match poll {
                    1 | 2 => Some(json!(0)),
                    _ => None,
                };
            }
            match (poll, prop) {
                (1, "playlist/0/title") => Some(json!(EP1)),
                (1, "time-pos") => Some(json!(1000.0)),
                (1, "duration") => Some(json!(3600.0)),
                // Poll 2: EP1 deleted and replaced at index 0 by an external file.
                (2, "playlist/0/title") => Some(serde_json::Value::Null),
                (2, "playlist/0/filename") => {
                    Some(json!("/videos/external.mkv"))
                }
                _ => Some(serde_json::Value::Null),
            }
        });

        playlist_completion_loop(
            client,
            playlist,
            vec![ep1, ep2],
            stops.clone(),
            completed,
            active.clone(),
            durations,
            resolved_urls,
        )
        .await;
        let _ = server_task.await;

        assert_eq!(stops.lock().unwrap().get(EP1), Some(&1000));
        assert_eq!(*active.lock().unwrap(), None);
    }

    /// `force_playlist_title_loop` must update `force-media-title` when:
    /// - active entry is deleted and the next entry slides into the same index
    ///   (detected via `playlist/{pos}/id`),
    /// - switching to a `redirect_next_ep_loop` entry (resolved via shared map),
    /// - switching to an unknown external entry (clears stale override to "").
    #[tokio::test]
    async fn force_playlist_title_loop_handles_delete_resolved_and_external() {
        use serde_json::json;

        let (client, server) = make_mock_mpv_client();
        let resolved_urls = Arc::new(Mutex::new(HashMap::from([(
            "https://cdn.example/resolved-ep3.mkv".to_owned(),
            EP3.to_owned(),
        )])));
        let applied_titles: Arc<Mutex<Vec<String>>> =
            Arc::new(Mutex::new(Vec::new()));
        let recorded = applied_titles.clone();

        let mut poll = 0usize;
        let server_task = spawn_mock_mpv(server, move |cmd| {
            let op = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
            let prop = cmd.get(1).and_then(|v| v.as_str()).unwrap_or("");
            if op == "set_property" && prop == "force-media-title" {
                if let Some(t) = cmd.get(2).and_then(|v| v.as_str())
                    && let Ok(mut list) = recorded.lock()
                {
                    list.push(t.to_owned());
                }
                return Some(serde_json::Value::Null);
            }
            if prop == "playlist-pos" {
                poll += 1;
                return match poll {
                    1 | 2 => Some(json!(0)),
                    3 => Some(json!(1)),
                    4 => Some(json!(2)),
                    _ => None,
                };
            }
            match (poll, prop) {
                // Poll 1: EP1 at pos 0, id 10
                (1, "playlist/0/id") => Some(json!(10)),
                (1, "playlist/0/title") => Some(json!(EP1)),
                // Poll 2: EP1 deleted; EP2 slides into pos 0 with new id 11
                (2, "playlist/0/id") => Some(json!(11)),
                (2, "playlist/0/title") => Some(json!(EP2)),
                // Poll 3: redirect-resolved EP3 at pos 1 with null title
                (3, "playlist/1/id") => Some(json!(12)),
                (3, "playlist/1/title") => Some(serde_json::Value::Null),
                (3, "playlist/1/filename") => {
                    Some(json!("https://cdn.example/resolved-ep3.mkv"))
                }
                // Poll 4: unknown external file at pos 2 with null title
                (4, "playlist/2/id") => Some(json!(13)),
                (4, "playlist/2/title") => Some(serde_json::Value::Null),
                (4, "playlist/2/filename") => {
                    Some(json!("/videos/external.mkv"))
                }
                _ => Some(serde_json::Value::Null),
            }
        });

        force_playlist_title_loop(client, resolved_urls).await;
        let _ = server_task.await;

        assert_eq!(
            *applied_titles.lock().unwrap(),
            vec![
                EP1.to_owned(),
                EP2.to_owned(),
                EP3.to_owned(),
                String::new(),
            ]
        );
    }

    #[test]
    fn decide_chapters_to_inject_respects_priority_modes() {
        let emby = vec![
            MediaChapter {
                title: "Opening".into(),
                time: 90.0,
            },
            MediaChapter {
                title: "Credits".into(),
                time: 1320.5,
            },
        ];

        // Off never injects.
        assert!(
            decide_chapters_to_inject(ChaptersPriority::Off, 0, &emby)
                .is_none()
        );
        assert!(
            decide_chapters_to_inject(ChaptersPriority::Off, 3, &emby)
                .is_none()
        );

        // Fallback injects only when embedded chapter count is 0.
        let injected =
            decide_chapters_to_inject(ChaptersPriority::Fallback, 0, &emby);
        assert_eq!(injected.as_ref().map(Vec::len), Some(2));
        assert!(
            decide_chapters_to_inject(ChaptersPriority::Fallback, 2, &emby)
                .is_none()
        );

        // Override injects regardless of embedded chapter count.
        let forced =
            decide_chapters_to_inject(ChaptersPriority::Override, 4, &emby);
        assert_eq!(forced.as_ref().map(Vec::len), Some(2));

        // Empty Emby chapters never inject in any mode.
        assert!(
            decide_chapters_to_inject(ChaptersPriority::Override, 0, &[])
                .is_none()
        );
        assert!(
            decide_chapters_to_inject(ChaptersPriority::Fallback, 0, &[])
                .is_none()
        );
    }

    #[tokio::test]
    async fn chapter_injection_loop_fallback_and_switch_on_file_loaded() {
        use serde_json::json;
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (client_io, server_io) = tokio::io::duplex(8192);
        let (cr, cw) = tokio::io::split(client_io);
        let client = MpvClient::from_halves(Box::new(cr), Box::new(cw), None);
        let events = client.subscribe_events();

        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.chapters = vec![
            MediaChapter {
                title: "Opening".into(),
                time: 90.0,
            },
            MediaChapter {
                title: "Credits".into(),
                time: 1400.0,
            },
        ];
        let mut ep2 = dummy_data("Show S1:E2", 0);
        ep2.chapters = vec![MediaChapter {
            title: "Opening".into(),
            time: 60.0,
        }];

        let mut playlist = HashMap::new();
        playlist.insert(ep1.media_title.clone(), ep1.clone());
        playlist.insert(ep2.media_title.clone(), ep2.clone());
        let resolved_urls = Arc::new(Mutex::new(HashMap::new()));

        let written_chapters: Arc<Mutex<Vec<serde_json::Value>>> =
            Arc::new(Mutex::new(Vec::new()));
        let written_clone = Arc::clone(&written_chapters);
        let stage = Arc::new(AtomicUsize::new(0));
        let stage_clone = Arc::clone(&stage);

        let server_task = tokio::spawn(async move {
            let (sr, mut sw) = tokio::io::split(server_io);
            let mut reader = BufReader::new(sr);
            let mut line = String::new();
            let mut sent_ep2_event = false;

            while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                let req: serde_json::Value =
                    serde_json::from_str(line.trim()).unwrap_or_default();
                line.clear();
                let id =
                    req.get("request_id").and_then(|v| v.as_u64()).unwrap_or(0);
                let cmd = req
                    .get("command")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let prop = cmd.get(1).and_then(|v| v.as_str()).unwrap_or("");
                let cur_stage = stage_clone.load(Ordering::Relaxed);

                let data = match (verb, prop, cur_stage) {
                    ("get_property", "playlist-pos", 0) => json!(0),
                    ("get_property", "playlist/0/title", 0) => {
                        json!("Show S1:E1")
                    }
                    // EP1 has no embedded chapters.
                    ("get_property", "chapter-list", 0) => json!([]),
                    ("set_property", "chapter-list", _) => {
                        if let Some(val) = cmd.get(2) {
                            written_clone.lock().unwrap().push(val.clone());
                        }
                        stage_clone.store(1, Ordering::Relaxed);
                        serde_json::Value::Null
                    }
                    ("get_property", "playlist-pos", 1) => json!(1),
                    ("get_property", "playlist/1/title", 1) => {
                        json!("Show S1:E2")
                    }
                    // EP2 already has an embedded chapter -> fallback keeps it.
                    ("get_property", "chapter-list", 1) => {
                        stage_clone.store(2, Ordering::Relaxed);
                        json!([{"title": "Native Ch1", "time": 0.0}])
                    }
                    _ => serde_json::Value::Null,
                };

                let resp = format!(
                    "{}\n",
                    json!({ "request_id": id, "error": "success", "data": data })
                );
                if sw.write_all(resp.as_bytes()).await.is_err() {
                    break;
                }

                if stage_clone.load(Ordering::Relaxed) == 1 && !sent_ep2_event {
                    sent_ep2_event = true;
                    let ev = "{\"event\":\"file-loaded\"}\n";
                    if sw.write_all(ev.as_bytes()).await.is_err() {
                        break;
                    }
                } else if stage_clone.load(Ordering::Relaxed) == 2 {
                    break;
                }
            }
        });

        chapter_injection_loop(
            client,
            events,
            ChaptersPriority::Fallback,
            playlist,
            ep1,
            resolved_urls,
        )
        .await;
        let _ = server_task.await;

        let writes = written_chapters.lock().unwrap();
        // Only EP1 should be written; EP2 had embedded chapters.
        assert_eq!(writes.len(), 1);
        assert_eq!(
            writes.first(),
            Some(&json!([
                {"title": "Opening", "time": 90.0},
                {"title": "Credits", "time": 1400.0},
            ]))
        );
    }

    #[tokio::test]
    async fn chapter_injection_fallback_null_chapter_list_injects() {
        // Explicit null chapter-list means "no chapters", matching
        // `MpvHandle::chapter_list`; Fallback must inject rather than
        // skip this file as an unexpected shape.
        use serde_json::json;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (client_io, server_io) = tokio::io::duplex(8192);
        let (cr, cw) = tokio::io::split(client_io);
        let client = MpvClient::from_halves(Box::new(cr), Box::new(cw), None);
        let events = client.subscribe_events();

        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.chapters = vec![MediaChapter {
            title: "Opening".into(),
            time: 90.0,
        }];
        let mut playlist = HashMap::new();
        playlist.insert(ep1.media_title.clone(), ep1.clone());
        let resolved_urls = Arc::new(Mutex::new(HashMap::new()));

        let written_chapters: Arc<Mutex<Vec<serde_json::Value>>> =
            Arc::new(Mutex::new(Vec::new()));
        let written_clone = Arc::clone(&written_chapters);

        let server_task = tokio::spawn(async move {
            let (sr, mut sw) = tokio::io::split(server_io);
            let mut reader = BufReader::new(sr);
            let mut line = String::new();
            while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                let req: serde_json::Value =
                    serde_json::from_str(line.trim()).unwrap_or_default();
                line.clear();
                let id =
                    req.get("request_id").and_then(|v| v.as_u64()).unwrap_or(0);
                let cmd = req
                    .get("command")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let prop = cmd.get(1).and_then(|v| v.as_str()).unwrap_or("");
                let mut done = false;
                let data = match (verb, prop) {
                    ("get_property", "playlist-pos") => json!(0),
                    ("get_property", "playlist/0/title") => {
                        json!("Show S1:E1")
                    }
                    ("get_property", "chapter-list") => serde_json::Value::Null,
                    ("set_property", "chapter-list") => {
                        if let Some(val) = cmd.get(2) {
                            written_clone.lock().unwrap().push(val.clone());
                        }
                        done = true;
                        serde_json::Value::Null
                    }
                    _ => serde_json::Value::Null,
                };
                let resp = format!(
                    "{}\n",
                    json!({ "request_id": id, "error": "success", "data": data })
                );
                if sw.write_all(resp.as_bytes()).await.is_err() || done {
                    break;
                }
            }
        });

        // Timeout so a regression (null treated as unexpected, no
        // injection) fails the assertion instead of hanging the loop.
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            chapter_injection_loop(
                client,
                events,
                ChaptersPriority::Fallback,
                playlist,
                ep1,
                resolved_urls,
            ),
        )
        .await;
        server_task.abort();

        let writes = written_chapters.lock().unwrap();
        assert_eq!(
            writes.first(),
            Some(&json!([{"title": "Opening", "time": 90.0}]))
        );
    }

    #[tokio::test]
    async fn chapter_injection_loop_override_replaces_without_querying() {
        use serde_json::json;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (client_io, server_io) = tokio::io::duplex(8192);
        let (cr, cw) = tokio::io::split(client_io);
        let client = MpvClient::from_halves(Box::new(cr), Box::new(cw), None);
        let events = client.subscribe_events();

        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.chapters = vec![MediaChapter {
            title: "Credits".into(),
            time: 2466.856,
        }];
        let mut playlist = HashMap::new();
        playlist.insert(ep1.media_title.clone(), ep1.clone());
        let resolved_urls = Arc::new(Mutex::new(HashMap::new()));

        let queried_chapter_list = Arc::new(AtomicBool::new(false));
        let queried_clone = Arc::clone(&queried_chapter_list);
        let written_chapters: Arc<Mutex<Vec<serde_json::Value>>> =
            Arc::new(Mutex::new(Vec::new()));
        let written_clone = Arc::clone(&written_chapters);

        let server_task = tokio::spawn(async move {
            let (sr, mut sw) = tokio::io::split(server_io);
            let mut reader = BufReader::new(sr);
            let mut line = String::new();

            while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                let req: serde_json::Value =
                    serde_json::from_str(line.trim()).unwrap_or_default();
                line.clear();
                let id =
                    req.get("request_id").and_then(|v| v.as_u64()).unwrap_or(0);
                let cmd = req
                    .get("command")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let prop = cmd.get(1).and_then(|v| v.as_str()).unwrap_or("");

                let mut done = false;
                let data = match (verb, prop) {
                    ("get_property", "playlist-pos") => json!(0),
                    ("get_property", "playlist/0/title") => json!("Show S1:E1"),
                    ("get_property", "chapter-list") => {
                        queried_clone.store(true, Ordering::Relaxed);
                        json!([{"title": "Embedded", "time": 0.0}])
                    }
                    ("set_property", "chapter-list") => {
                        if let Some(val) = cmd.get(2) {
                            written_clone.lock().unwrap().push(val.clone());
                        }
                        done = true;
                        serde_json::Value::Null
                    }
                    _ => serde_json::Value::Null,
                };

                let resp = format!(
                    "{}\n",
                    json!({ "request_id": id, "error": "success", "data": data })
                );
                if sw.write_all(resp.as_bytes()).await.is_err() || done {
                    break;
                }
            }
        });

        chapter_injection_loop(
            client,
            events,
            ChaptersPriority::Override,
            playlist,
            ep1,
            resolved_urls,
        )
        .await;
        let _ = server_task.await;

        assert!(!queried_chapter_list.load(Ordering::Relaxed));
        let writes = written_chapters.lock().unwrap();
        assert_eq!(writes.len(), 1);
        assert_eq!(
            writes.first(),
            Some(&json!([{"title": "Credits", "time": 2466.856}]))
        );
    }
}
