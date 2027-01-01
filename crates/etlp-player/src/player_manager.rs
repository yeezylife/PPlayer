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

use etlp_core::{
    ChaptersPriority, MediaChapter, PlaybackData, Server, Subtitle,
};
use etlp_net::{
    HttpClient, PlaybackEvent, apply_resume_rewind, effective_written_stop_sec,
    mark_as_played, realtime_progress, update_progress,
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
    mpv_stop_sec_and_duration(&handle.client).await.0
}

/// Poll mpv's `time-pos` (and probe `duration` once while live) until IPC
/// disconnects (player closed).
async fn mpv_stop_sec_and_duration(
    client: &MpvClient,
) -> (Option<i64>, Option<i64>) {
    let mut last: Option<i64> = None;
    let mut last_dur: Option<i64> = None;
    loop {
        match client
            .command("get_property", &[serde_json::json!("time-pos")])
            .await
        {
            // `>= 0`: a seek back to the very start must overwrite a stale
            // later position, otherwise the old (possibly >80%) value wins.
            Ok(Some(v)) if v.as_f64().is_some_and(|p| p >= 0.0) => {
                if let Some(pos) = v.as_f64() {
                    last = Some(pos as i64);
                }
                if last_dur.is_none()
                    && let Ok(Some(dv)) = client
                        .command(
                            "get_property",
                            &[serde_json::json!("duration")],
                        )
                        .await
                    && let Some(dur) = dv.as_f64()
                    && dur > 0.0
                {
                    last_dur = Some(dur as i64);
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Ok(_) => {
                // When time-pos is unavailable because mpv reached EOF,
                // duration represents the true end of the video.
                if let Ok(Some(ev)) = client
                    .command(
                        "get_property",
                        &[serde_json::json!("eof-reached")],
                    )
                    .await
                    && ev.as_bool() == Some(true)
                {
                    if let Ok(Some(dv)) = client
                        .command(
                            "get_property",
                            &[serde_json::json!("duration")],
                        )
                        .await
                        && let Some(dur) = dv.as_f64()
                        && dur > 0.0
                    {
                        let dur_i = dur as i64;
                        last = Some(dur_i);
                        last_dur = Some(dur_i);
                    } else if let Some(dur_i) = last_dur {
                        last = Some(dur_i);
                    }
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Err(_) => {
                info!("mpv IPC disconnected, last position: {last:?}s");
                return (last, last_dur);
            }
        }
    }
}

/// The player's final position with the identity of the playlist entry
/// it was sampled from. Position, duration and title always come from
/// one confirmed sample: pairing a position from one poller with a
/// title another poller left behind misattributes the position whenever
/// an episode switch lands between the two.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct FinalPlaybackSample {
    /// Playlist key of the sampled entry; `None` when the backend
    /// cannot identify it (non-mpv players), in which case the caller
    /// falls back to the primary episode.
    title: Option<String>,
    /// Last confirmed playback position in seconds.
    stop_sec: Option<i64>,
    /// Duration of the same entry, when probed successfully.
    duration_sec: Option<i64>,
    /// Entry current at exit, so a stale sample left behind when the user
    /// moved to an external video or loading another entry is not treated
    /// as the episode the user quit on.
    exit_entry: ExitEntry,
}

/// Identity of the entry that was still current when the player
/// disconnected. `Unknown` when the backend cannot observe entry identity
/// or no poll resolved an entry.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
enum ExitEntry {
    #[default]
    Unknown,
    /// A registered playlist episode was still current at exit.
    Matched(String),
    /// Playback had left this session's playlist (external video).
    OutsidePlaylist,
    /// mpv had no resolved entry yet (loading/idle).
    Loading,
}

/// Poll mpv until IPC disconnects, keeping the last position sample
/// whose entry identity was confirmed unchanged across the sample.
///
/// Each poll resolves the current entry, reads `time-pos` (and
/// `duration` when the entry changed or is still unknown), then
/// resolves the entry again; a switch anywhere in between discards the
/// sample instead of attributing one episode's position to another.
/// The cost of a discarded sample is bounded: the previous confirmed
/// sample stands, so at worst the final instant of a just-switched
/// episode is missed rather than written to the wrong episode.
///
/// The returned [`FinalPlaybackSample::exit_entry`] records the entry
/// current after the last poll, so a sample from an episode the player
/// later left (external video, loading the next entry) is not mistaken
/// for the episode active at exit.
async fn mpv_final_sample(
    client: &MpvClient,
    playlist: &HashMap<String, PlaybackData>,
    primary: &PlaybackData,
    resolved_urls: &Mutex<HashMap<String, String>>,
) -> FinalPlaybackSample {
    use serde_json::json;

    // Identity is confirmed even for a single-entry playlist: the user
    // can switch mpv to a video outside this session (the realtime
    // loop handles that as `Unmatched`), and its position must not be
    // attributed to the primary episode.
    let mut last = FinalPlaybackSample::default();
    let mut exit_entry = ExitEntry::Unknown;

    // Resolve the current entry state: `Err` on disconnect, otherwise
    // the matched playlist title or why no playlist entry is current.
    async fn current_entry(
        client: &MpvClient,
        playlist: &HashMap<String, PlaybackData>,
        primary: &PlaybackData,
        resolved_urls: &Mutex<HashMap<String, String>>,
    ) -> Result<ExitEntry, ()> {
        match query_current_episode(
            client,
            playlist,
            Some(primary),
            resolved_urls,
        )
        .await
        {
            PollEpisode::Matched { title, .. } => Ok(ExitEntry::Matched(title)),
            PollEpisode::Unmatched => Ok(ExitEntry::OutsidePlaylist),
            PollEpisode::Loading => Ok(ExitEntry::Loading),
            PollEpisode::Disconnected => Err(()),
        }
    }

    loop {
        let entry =
            match current_entry(client, playlist, primary, resolved_urls).await
            {
                Ok(entry) => entry,
                Err(()) => break,
            };
        let title = match &entry {
            ExitEntry::Matched(title) => Some(title.clone()),
            ExitEntry::OutsidePlaylist
            | ExitEntry::Loading
            | ExitEntry::Unknown => None,
        };
        exit_entry = entry;

        let mut stop_sec: Option<i64> = None;
        let mut duration_sec: Option<i64> = None;
        match client.command("get_property", &[json!("time-pos")]).await {
            // `>= 0`: a seek back to the very start must overwrite a
            // stale later position.
            Ok(Some(v)) if v.as_f64().is_some_and(|p| p >= 0.0) => {
                stop_sec = v.as_f64().map(|p| p as i64);
                // Probe the duration once per entry; a duration carried
                // over from a previous episode would corrupt this
                // episode's completion threshold.
                if last.title == title && last.duration_sec.is_some() {
                    duration_sec = last.duration_sec;
                } else if let Ok(Some(dv)) =
                    client.command("get_property", &[json!("duration")]).await
                    && let Some(dur) = dv.as_f64()
                    && dur > 0.0
                {
                    duration_sec = Some(dur as i64);
                }
            }
            Ok(_) => {
                // `time-pos` unavailable at EOF: the duration is the
                // true end of the entry.
                let eof = client
                    .command("get_property", &[json!("eof-reached")])
                    .await
                    .ok()
                    .flatten()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if eof {
                    if let Ok(Some(dv)) = client
                        .command("get_property", &[json!("duration")])
                        .await
                        && let Some(dur) = dv.as_f64()
                        && dur > 0.0
                    {
                        duration_sec = Some(dur as i64);
                        stop_sec = duration_sec;
                    } else if last.title == title {
                        duration_sec = last.duration_sec;
                        stop_sec = duration_sec;
                    }
                }
            }
            Err(_) => break,
        }

        if let (Some(title), Some(stop_sec)) = (title, stop_sec) {
            // Confirm the entry did not switch while sampling; on any
            // mismatch (including disconnect) keep the previous
            // confirmed sample but remember the entry state just seen.
            let confirmation =
                current_entry(client, playlist, primary, resolved_urls).await;
            let confirmed = matches!(
                &confirmation,
                Ok(ExitEntry::Matched(after)) if after == &title
            );
            if let Ok(entry) = confirmation {
                exit_entry = entry;
            }
            if confirmed {
                last = FinalPlaybackSample {
                    title: Some(title),
                    stop_sec: Some(stop_sec),
                    duration_sec,
                    exit_entry: ExitEntry::Unknown,
                };
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    last.exit_entry = exit_entry;

    info!(
        "mpv IPC disconnected, last sample: {:?} @ {:?}s, exit entry: {:?}",
        last.title, last.stop_sec, last.exit_entry
    );
    last
}

// ── PlayerManager ─────────────────────────────────────────────────────────────

/// Server-side session identity: `(item_id, play_session_id)`.
type SessionKey = (String, String);

fn session_key(ep: &PlaybackData) -> SessionKey {
    (ep.item_id.clone(), ep.play_session_id.clone())
}

/// A realtime `Sessions/Playing` session that still needs an `End`.
#[derive(Debug)]
struct OpenSession {
    /// Playlist key (media title) used by `write_progress` bookkeeping.
    key: String,
    /// Episode that opened the session.
    ep: PlaybackData,
    /// Fallback close position when no settled final position exists. Starts
    /// at `start_sec`, advances to the latest successfully reported `Playing`
    /// position, and becomes the attempted `End` position when an episode-
    /// switch `End` fails.
    close_sec: i64,
}

/// Outcome of a realtime `Playing` report handled by [`send_playing_report`].
enum PlayingReport {
    /// Finalization began or finished while this report was handled: it
    /// was suppressed, queued for a correction by `write_progress`, or
    /// immediately followed by a corrective `End` once finalization had
    /// finished. The feedback loop should stop.
    Finalized,
    /// Normal result of the report (`true` on success).
    Sent(bool),
}

/// Phase of `write_progress` settling the player exit.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum FinalizationPhase {
    /// Normal playback: realtime reports are tracked as they are sent.
    #[default]
    Active,
    /// `write_progress` is sending final writes, closing dangling
    /// sessions and draining queued corrections. New reports are
    /// suppressed; settlements of requests already in flight are queued
    /// instead of racing the final writes.
    Finalizing,
    /// Finalization finished. A request that was still in flight is
    /// corrected immediately against `final_positions`.
    Finalized,
}

/// Outcome of a realtime `Start` report handled by the loop.
#[derive(Debug)]
enum StartReport {
    /// Playback continues normally; the opened session is tracked for
    /// cleanup.
    Tracked,
    /// `Start` failed while playback was still active: playback continues
    /// and the possibly-open session is tracked for cleanup, but the
    /// `Start` is unconfirmed, so `realtime_started` stays unset.
    Unconfirmed,
    /// Finalization began or finished while `Start` was in flight. The
    /// loop should stop; a close position is returned when finalization
    /// already finished (otherwise the correction is queued).
    Finalized(Option<i64>),
}

/// A late realtime request settled while `write_progress` was finalizing;
/// it is reconciled after the final writes and dangling-session closes.
#[derive(Debug)]
enum PendingCorrection {
    /// A `Playing` report settled, successfully or with an error whose
    /// server-side outcome is unknown (a timeout may still have been
    /// processed): re-close at the settled position when one exists,
    /// otherwise at the report's own position.
    Playing { ep: PlaybackData, pos_sec: i64 },
    /// A switch-time `End` succeeded: re-close at the settled position when
    /// it differs from `end_sec`.
    EndSucceeded { ep: PlaybackData, end_sec: i64 },
    /// A switch-time `End` failed: retry at the settled position when one
    /// exists, otherwise at the switch-time position.
    EndFailed { ep: PlaybackData, end_sec: i64 },
    /// A `Start` settled in flight, successfully or with an error whose
    /// server-side outcome is unknown: close at the settled position when
    /// one exists, otherwise at the position the `Start` reported (or the
    /// episode's `start_sec` when no position was sampled yet).
    StartOpened {
        ep: PlaybackData,
        pos_sec: Option<i64>,
    },
}

/// Tracks which realtime `Sessions/Playing` sessions are still open and
/// the phases of `write_progress` settling the player exit.
#[derive(Debug, Default)]
struct RealtimeSessionState {
    /// Sessions that may be open on the server and have not been confirmed
    /// closed, keyed by `(item_id, play_session_id)`: opened by a
    /// successful `Start`, or by a failed one whose server-side outcome is
    /// unknown. Keeping all of them
    /// (not just the latest) preserves failed `End`s while another episode
    /// starts, so the exit cleanup can still close them.
    open_sessions: HashMap<SessionKey, OpenSession>,
    /// Effective stop positions `write_progress` settled on, keyed by
    /// `(item_id, play_session_id)`. Recorded whether the write succeeded or
    /// failed: an in-flight `Start`/`End`/`Playing` that finishes after
    /// finalization closes (or re-closes) the session at this position instead
    /// of clobbering it with `start_sec` or a stale heartbeat position, and a
    /// failed final write gets one retry at the intended position. Only
    /// authoritative final writes belong here; an open session without one
    /// falls back to its own `close_sec` during cleanup, and late requests use
    /// their own reported position.
    final_positions: HashMap<SessionKey, i64>,
    /// Episodes whose `mark_as_played` request already succeeded, keyed by
    /// `(item_id, play_session_id)`. A settled final position does not imply
    /// the played mark landed (it may have failed, or never been attempted
    /// because `write_progress` judged the stop incomplete), so only this
    /// set may suppress a later mark attempt.
    played_marks: HashSet<SessionKey>,
    /// Phase of `write_progress` settling the player exit.
    phase: FinalizationPhase,
    /// Settlements from requests that completed while `finalizing`;
    /// drained by `write_progress` after its final writes and dangling
    /// closes.
    pending_corrections: Vec<PendingCorrection>,
}

impl RealtimeSessionState {
    fn final_position(&self, ep: &PlaybackData) -> Option<i64> {
        self.final_positions.get(&session_key(ep)).copied()
    }

    /// Close position for a `Start` that completed after normal tracking
    /// stopped: the authoritative settled position when one exists, then
    /// the position the `Start` actually reported, then `start_sec` when
    /// no position was sampled yet.
    fn start_close_sec(&self, ep: &PlaybackData, pos_sec: Option<i64>) -> i64 {
        self.final_position(ep).unwrap_or_else(|| {
            pos_sec.map_or_else(|| ep.start_sec.max(0), |pos| pos.max(0))
        })
    }

    /// Whether `mark_as_played` already succeeded for `ep`.
    fn played_mark_done(&self, ep: &PlaybackData) -> bool {
        self.played_mark_done_key(&session_key(ep))
    }

    /// Whether `mark_as_played` already succeeded for the session `key`.
    fn played_mark_done_key(&self, key: &SessionKey) -> bool {
        self.played_marks.contains(key)
    }

    /// Record a successful `mark_as_played` for `ep`.
    fn record_played_mark(&mut self, ep: &PlaybackData) {
        self.played_marks.insert(session_key(ep));
    }

    /// Whether the realtime loop may still send new reports (once
    /// `write_progress` starts finalizing, the exit is authoritatively
    /// handled by the final writes and corrections).
    fn accepts_new_report(&self) -> bool {
        self.phase == FinalizationPhase::Active
    }

    /// Track a session a `Start` opened, or may have opened when the
    /// request failed with an unknown server-side outcome.
    fn open_session(&mut self, key: String, ep: &PlaybackData) {
        self.open_sessions.insert(
            session_key(ep),
            OpenSession {
                key,
                ep: ep.clone(),
                close_sec: ep.start_sec.max(0),
            },
        );
    }

    /// Advance the fallback close position of `ep`'s open session.
    fn observe_position(&mut self, ep: &PlaybackData, pos_sec: i64) {
        if let Some(session) = self.open_sessions.get_mut(&session_key(ep)) {
            session.close_sec = pos_sec.max(0);
        }
    }

    /// Record the outcome of a `Start` report.
    ///
    /// While active, the session is tracked for the dangling-session
    /// cleanup whether the `Start` succeeded or failed: a failure leaves
    /// the server-side outcome unknown, and a session the server did open
    /// must still be closable when the final write is missing or fails.
    /// Tracking an unconfirmed session is safe because its fallback close
    /// position starts at `start_sec` (or the sampled start position),
    /// about the resume point playback began from, and a successful final
    /// write suppresses the dangling close. Once finalization has begun,
    /// success and failure are reconciled the
    /// same way: an error or timeout leaves the server-side outcome
    /// unknown, and a `Start` the server did process after the final
    /// `Stopped` could reopen the session at the start position. If
    /// `write_progress` is finalizing, the close is queued after the
    /// final writes instead of racing them. Once finalization fully
    /// finished, returns the position at which to close it immediately:
    /// the settled final position when one exists, otherwise the
    /// position the `Start` reported, then `start_sec` when no position
    /// was sampled.
    fn settle_start_report(
        &mut self,
        key: String,
        ep: &PlaybackData,
        pos_sec: Option<i64>,
        success: bool,
    ) -> StartReport {
        match self.phase {
            FinalizationPhase::Active => {
                self.open_session(key, ep);
                if let Some(pos_sec) = pos_sec {
                    self.observe_position(ep, pos_sec);
                }
                if success {
                    StartReport::Tracked
                } else {
                    StartReport::Unconfirmed
                }
            }
            FinalizationPhase::Finalizing => {
                self.pending_corrections
                    .push(PendingCorrection::StartOpened {
                        ep: ep.clone(),
                        pos_sec,
                    });
                StartReport::Finalized(None)
            }
            FinalizationPhase::Finalized => {
                StartReport::Finalized(Some(self.start_close_sec(ep, pos_sec)))
            }
        }
    }

    /// Record the outcome of a `Playing` report sent at `pos_sec`.
    ///
    /// A successful report advances the open session's fallback close
    /// position; a failed one does not, since it is not confirmed to have
    /// landed. Once finalization has begun, however, success and failure
    /// are reconciled the same way: an error or timeout leaves the
    /// server-side outcome unknown, and a report the server did process
    /// after the final `Stopped` could move the resume point back to the
    /// heartbeat position or reopen the session. If `write_progress` is
    /// finalizing while the request was in flight, the correction is
    /// queued so it is sent only after the final writes and dangling
    /// closes finish (never racing the final `Stopped`). Once
    /// finalization fully finished, returns the position at which to
    /// re-send `End` immediately: the settled final write position when
    /// one exists, otherwise the late report's own position (never a
    /// stale fallback close position, which could move the resume point
    /// backwards).
    fn settle_playing_report(
        &mut self,
        ep: &PlaybackData,
        pos_sec: i64,
        success: bool,
    ) -> Option<i64> {
        let pos_sec = pos_sec.max(0);
        match self.phase {
            FinalizationPhase::Active => {
                if success
                    && let Some(session) =
                        self.open_sessions.get_mut(&session_key(ep))
                {
                    session.close_sec = pos_sec;
                }
                None
            }
            FinalizationPhase::Finalizing => {
                self.pending_corrections.push(PendingCorrection::Playing {
                    ep: ep.clone(),
                    pos_sec,
                });
                None
            }
            FinalizationPhase::Finalized => {
                Some(self.final_position(ep).unwrap_or(pos_sec))
            }
        }
    }

    /// Begin sending the realtime `End` for `ep` on an episode switch.
    ///
    /// Returns `None` when the `End` must be skipped: during finalization
    /// the final writes and dangling-session cleanup settle every session,
    /// and once finalized a settled position means a late `End` at the
    /// switch-time position would only overwrite it. Otherwise returns the
    /// session claimed for this `End` (removed from `open_sessions` when it
    /// is exactly `ep`, so the dangling-session cleanup cannot double-close
    /// it while the request is in flight); pass it to
    /// [`Self::settle_realtime_end`] once the request returns.
    fn begin_realtime_end(
        &mut self,
        ep: &PlaybackData,
    ) -> Option<Option<OpenSession>> {
        match self.phase {
            FinalizationPhase::Finalizing => None,
            FinalizationPhase::Finalized
                if self.final_position(ep).is_some() =>
            {
                None
            }
            FinalizationPhase::Active | FinalizationPhase::Finalized => {
                Some(self.open_sessions.remove(&session_key(ep)))
            }
        }
    }

    /// Settle a realtime `End` for `ep` sent at `end_sec`.
    ///
    /// While `write_progress` is finalizing, a successful `End` is queued
    /// for a possible correction at the settled final position, and a
    /// failed `End` is queued for one retry at the settled (or switch-time)
    /// position; both run after the final writes and dangling closes
    /// instead of racing them. Once finalization fully finished, returns a
    /// corrective position to re-send `End` at:
    /// - the settled position when one exists (correcting a late/stale
    ///   `End`, or retrying a failed one);
    /// - `end_sec` when finalization had no entry for this episode and the
    ///   `End` failed, so the opened server session is retried once at the
    ///   switch-time position.
    ///
    /// On failure while active, the claimed session is restored with
    /// `end_sec` as its fallback close position so the exit cleanup closes
    /// it there instead of at `start_sec`. Returns `None` otherwise.
    fn settle_realtime_end(
        &mut self,
        ep: &PlaybackData,
        claimed: Option<OpenSession>,
        end_sec: i64,
        success: bool,
    ) -> Option<i64> {
        match self.phase {
            FinalizationPhase::Active => {
                if !success && let Some(mut session) = claimed {
                    session.close_sec = end_sec;
                    let key = session_key(&session.ep);
                    self.open_sessions.insert(key, session);
                }
                None
            }
            FinalizationPhase::Finalizing => {
                self.pending_corrections.push(if success {
                    PendingCorrection::EndSucceeded {
                        ep: ep.clone(),
                        end_sec,
                    }
                } else {
                    PendingCorrection::EndFailed {
                        ep: ep.clone(),
                        end_sec,
                    }
                });
                None
            }
            FinalizationPhase::Finalized => {
                if success {
                    self.final_position(ep).filter(|&pos| pos != end_sec)
                } else {
                    Some(self.final_position(ep).unwrap_or(end_sec))
                }
            }
        }
    }

    /// Resolve and drain queued late-request corrections into `End`
    /// requests to send after the final writes and dangling closes.
    fn take_pending_corrections(&mut self) -> Vec<(PlaybackData, i64)> {
        let pending = std::mem::take(&mut self.pending_corrections);
        pending
            .into_iter()
            .filter_map(|pending| match pending {
                PendingCorrection::Playing { ep, pos_sec } => {
                    let sec = self.final_position(&ep).unwrap_or(pos_sec);
                    Some((ep, sec))
                }
                PendingCorrection::EndSucceeded { ep, end_sec } => self
                    .final_position(&ep)
                    .filter(|&pos| pos != end_sec)
                    .map(|pos| (ep, pos)),
                PendingCorrection::EndFailed { ep, end_sec } => {
                    let sec = self.final_position(&ep).unwrap_or(end_sec);
                    Some((ep, sec))
                }
                PendingCorrection::StartOpened { ep, pos_sec } => {
                    let sec = self.start_close_sec(&ep, pos_sec);
                    Some((ep, sec))
                }
            })
            .collect()
    }
}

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
    /// Tracks the currently open realtime `Sessions/Playing` episode so
    /// `write_progress` can always close it with `Sessions/Playing/Stopped`
    /// even when the final progress write is skipped or fails.
    realtime_session: Arc<Mutex<RealtimeSessionState>>,
    /// When `true`, suppress realtime progress heartbeats for Emby/Jellyfin.
    /// On exit, `write_progress` still reports the final position below the
    /// completion threshold, or marks the item as played once it reaches the
    /// threshold. Plex is unaffected.
    pub disable_progress_report: bool,
    /// Strategy for injecting Emby/Jellyfin chapters into mpv on `file-loaded`.
    pub chapters_priority: ChaptersPriority,
}

/// Whether the privacy toggle suppresses realtime progress reporting for
/// `server`.
///
/// Only Emby/Jellyfin are affected; Plex keeps its normal timeline lifecycle
/// reporting.
fn progress_report_suppressed(disable: bool, server: Server) -> bool {
    disable && matches!(server, Server::Emby | Server::Jellyfin)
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
            realtime_session: Arc::new(Mutex::new(
                RealtimeSessionState::default(),
            )),
            disable_progress_report: false,
            chapters_priority: ChaptersPriority::Fallback,
        }
    }

    /// Set the ordered playlist items (mirroring the order passed to the player).
    pub fn set_ordered_playlist(&mut self, list: Vec<PlaybackData>) {
        self.ordered_playlist = list;
    }

    /// Shared handle to the live active-episode title,
    /// updated by the playlist completion loop. Lets the
    /// caller watch for playback reaching a given entry
    /// (e.g. the playlist tail) without IPC polling.
    #[must_use]
    pub fn active_episode_handle(&self) -> Arc<Mutex<Option<String>>> {
        self.active_episode.clone()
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
        // Blocks until the player exits. The mpv sample carries the
        // identity of the entry it was sampled from; other backends
        // cannot identify it and fall back to the primary episode.
        let sample = match &self.handle {
            PlayerHandle::Mpv(h) => {
                mpv_final_sample(
                    &h.client,
                    &self.playlist,
                    &self.data,
                    &self.resolved_urls,
                )
                .await
            }
            _ => FinalPlaybackSample {
                title: None,
                stop_sec: self.handle.stop_sec().await,
                duration_sec: None,
                exit_entry: ExitEntry::Unknown,
            },
        };

        let active_title =
            self.active_episode.lock().ok().and_then(|m| m.clone());

        self.merge_stop_times(active_title.as_deref(), sample);
    }

    /// Merge live-captured playlist positions and the player's final
    /// sample into `stop_times`. Split from [`Self::collect_stop_times`]
    /// so the merge is testable without a real player. `active_title`
    /// (from the completion loop) only gates inclusion of captured
    /// entries; the final position is attributed by the sample's own
    /// identity, never by pairing it with `active_title`.
    fn merge_stop_times(
        &mut self,
        active_title: Option<&str>,
        sample: FinalPlaybackSample,
    ) {
        // Merge per-episode positions captured while the playlist advanced.
        let mut captured: HashMap<String, i64> = self
            .playlist_stops
            .lock()
            .map(|m| m.clone())
            .unwrap_or_default();

        let have_playlist_data = !captured.is_empty();

        if let Ok(durs) = self.playlist_durations.lock() {
            for (k, &v) in durs.iter() {
                self.total_secs.insert(k.clone(), v);
            }
        }
        // A sample belongs only to an episode this session knows. An
        // unknown title must not pollute `total_secs` / `playlist_stops`
        // or land in `stop_times` as a duplicate of the primary.
        let sample_title = sample.title.as_deref().filter(|title| {
            *title == self.data.media_title.as_str()
                || self.playlist.contains_key(*title)
        });

        if let (Some(title), Some(dur)) = (sample_title, sample.duration_sec)
            && dur > 0
        {
            // The sampled duration belongs to the sampled entry;
            // recording it under that title keeps a runtime-missing
            // (strm) episode from needing an extra PlaybackInfo fetch
            // in `write_progress`. It never overwrites the completion
            // loop's per-episode durations: those are the more
            // specific record, and a wrong duration would shift the
            // completion threshold.
            self.total_secs.entry(title.to_owned()).or_insert(dur);
        }

        // Update the sampled episode's position with the final sample
        // so seeks right before player exit are never lost to loop
        // polling latency. The merge into `captured` is what makes
        // that true: writing only `playlist_stops` after the snapshot
        // left the final position out of `stop_times` whenever
        // playlist data existed — the episode was dropped entirely
        // when the completion loop had not sampled it yet, or written
        // back at its stale sampled position.
        let mut merged_final = false;
        if let (Some(title), Some(sec)) = (sample_title, sample.stop_sec) {
            if let Ok(mut stops) = self.playlist_stops.lock() {
                stops.insert(title.to_owned(), sec);
            }
            captured.insert(title.to_owned(), sec);
            merged_final = true;
            let dur = self.total_secs.get(title).copied().filter(|&d| d > 0);
            if let Some(ep) = self.playlist.get(title)
                && ep.is_complete_at_duration(sec, dur.unwrap_or(ep.total_sec))
                && let Ok(mut comp) = self.completed_episodes.lock()
            {
                let entry = comp.entry(title.to_owned()).or_insert(sec);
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
            // The final sample's exit observation wins over the
            // completion loop's `active_title` (which can lag behind a
            // switch): only the entry observed current at exit counts as
            // active. A stale sample left behind after moving to an
            // external video or before a new entry loaded must not make
            // its episode look like the one the user quit on. Only when
            // the backend cannot observe identity (non-mpv or no poll)
            // does `active_title` decide.
            let is_active_at_exit = match &sample.exit_entry {
                ExitEntry::Matched(active) => active == &title,
                ExitEntry::OutsidePlaylist | ExitEntry::Loading => false,
                ExitEntry::Unknown => active_title == Some(title.as_str()),
            };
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
        // any episode position was captured), and when the final position
        // already merged under the active title above (which may differ
        // from the primary title for `.strm` versions; writing both would
        // double-report the same episode).
        if !have_playlist_data
            && !merged_final
            && active_title.is_some()
            && let Some(sec) = sample.stop_sec
        {
            self.stop_times.insert(self.data.media_title.clone(), sec);
        }
    }

    /// Write stop progress back to the originating media server for all
    /// episodes whose stop time was collected.
    ///
    /// Realtime reports are blocked from the moment this starts finalizing,
    /// so an in-flight report can never land after the final `Stopped`
    /// uncorrected.
    pub async fn write_progress(&self, http: &HttpClient) {
        // Sessions a successful final write already closed, by exact
        // `(item_id, play_session_id)` and by `(title, play_session_id)`.
        // The title form bridges a runtime probe rewriting `item_id`
        // (the play session id survives it); title alone must not count,
        // or a different session under the same title would be mistaken
        // for closed and left dangling on the server.
        let mut stopped_sessions: HashSet<(String, String)> = HashSet::new();
        let mut stopped_items: HashSet<SessionKey> = HashSet::new();
        let mut final_positions: HashMap<SessionKey, i64> = HashMap::new();
        let mut played_marks: HashSet<SessionKey> = HashSet::new();

        // Enter the finalizing phase before any network write: new
        // `Start`/`Playing` reports are suppressed and any request already
        // in flight is queued for correction after the final writes and
        // dangling closes complete.
        {
            let mut state = match self.realtime_session.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            state.phase = FinalizationPhase::Finalizing;
        }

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

            // Session identity is captured before the runtime probe may
            // rewrite `item_id`: the realtime session was opened with the
            // playlist entry's original id, so all bookkeeping (final
            // positions, stopped-item checks, played marks) must use it.
            let session = session_key(ep);
            let mut ep_to_write = ep.clone();
            let emby_strm_miss_runtime =
                ep.runtime_missing() || ep.total_sec <= 0;
            let mpv_total_sec = self.total_secs.get(key).copied().unwrap_or(0);
            if emby_strm_miss_runtime && mpv_total_sec > 0 {
                ep_to_write.total_sec = mpv_total_sec;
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
                            // Even without a server runtime the player's
                            // stop position is known; record it so the
                            // dangling-session close does not fall back to
                            // `start_sec`.
                            if let Some(pos) = effective_written_stop_sec(
                                &ep_to_write,
                                stop_sec,
                            ) {
                                final_positions.insert(session.clone(), pos);
                            }
                            continue;
                        }
                    }
                }
            }

            let ep = &ep_to_write;

            if progress_report_suppressed(
                self.disable_progress_report,
                ep.server,
            ) {
                if ep.is_complete_at(stop_sec) {
                    // Watched past the completion threshold: mark as played.
                    self.mark_played_if_needed(
                        http,
                        ep,
                        stop_sec,
                        &session,
                        &mut played_marks,
                    )
                    .await;
                } else {
                    // Below the completion threshold: report final position.
                    let effective_written =
                        effective_written_stop_sec(ep, stop_sec);
                    if let Some(pos) = effective_written {
                        final_positions.insert(session.clone(), pos);
                    }
                    match update_progress(http, ep, stop_sec, false).await {
                        Ok(()) => {
                            // Only a successful write counts as stopped; on
                            // failure the dangling-session cleanup below
                            // retries the close at the intended position.
                            if effective_written.is_some() {
                                stopped_sessions.insert((
                                    key.clone(),
                                    ep.play_session_id.clone(),
                                ));
                                stopped_items.insert(session.clone());
                            }
                            info!(
                                "progress written (dpr): {:?} @ {stop_sec}s",
                                ep.basename
                            );
                        }
                        Err(e) => warn!(
                            "progress write failed for {:?}: {e}",
                            ep.basename
                        ),
                    }
                }
                continue;
            }

            let update_success = self.realtime_started.load(Ordering::Acquire);
            let effective_written = effective_written_stop_sec(ep, stop_sec);
            if let Some(pos) = effective_written {
                final_positions.insert(session.clone(), pos);
            }
            match update_progress(http, ep, stop_sec, update_success).await {
                Ok(()) => {
                    // Only a successful write counts as stopped; on failure
                    // the dangling-session cleanup below retries the close
                    // at the intended position instead of leaving the
                    // session hanging (or closing it at `start_sec`).
                    if effective_written.is_some() {
                        stopped_sessions
                            .insert((key.clone(), ep.play_session_id.clone()));
                        stopped_items.insert(session.clone());
                    }
                    info!("progress written: {:?} @ {stop_sec}s", ep.basename);
                }
                Err(e) => {
                    warn!("progress write failed for {:?}: {e}", ep.basename)
                }
            }

            if ep.is_complete_at(stop_sec) {
                self.mark_played_if_needed(
                    http,
                    ep,
                    stop_sec,
                    &session,
                    &mut played_marks,
                )
                .await;
            }
        }

        // If the realtime loop opened `Sessions/Playing` sessions on
        // Emby/Jellyfin and no successful `Stopped` settled them above
        // (the write was skipped, e.g. missing `stop_times`, or it failed),
        // close every remaining session so the server does not leave a
        // dangling session that auto-times out (~59s) and corrupts the
        // user's resume point. A settled final write position wins over the
        // session's fallback (latest heartbeat or failed switch-time `End`),
        // which itself preserves progress instead of resetting to
        // `start_sec`.
        let dangling: Vec<(String, PlaybackData, i64)> = {
            let mut state = match self.realtime_session.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            state.final_positions = final_positions;
            // Only successful marks are recorded; a failed or unattempted
            // mark stays eligible for the realtime loop's retry.
            state.played_marks.extend(played_marks);
            // Stay `Finalizing` through the dangling closes and the
            // pending-correction drain below so late reports keep queueing
            // instead of racing them.
            std::mem::take(&mut state.open_sessions)
                .into_values()
                .map(|session| {
                    let close_sec = state
                        .final_positions
                        .get(&session_key(&session.ep))
                        .copied()
                        .unwrap_or(session.close_sec);
                    (session.key, session.ep, close_sec)
                })
                .collect()
        };
        for (open_key, open_ep, close_sec) in dangling {
            let already_stopped = stopped_items
                .contains(&session_key(&open_ep))
                || stopped_sessions.contains(&(
                    open_key.clone(),
                    open_ep.play_session_id.clone(),
                ));
            if already_stopped {
                continue;
            }
            match realtime_progress(
                http,
                &open_ep,
                close_sec,
                PlaybackEvent::End,
                false,
            )
            .await
            {
                Ok(()) => info!(
                    "closed open realtime session: {:?} @ {close_sec}s",
                    open_ep.basename
                ),
                Err(e) => warn!(
                    "failed to close open realtime session for {:?}: {e}",
                    open_ep.basename
                ),
            }
        }

        // Reconcile requests that settled during finalization only after
        // the final writes and dangling closes above: each closes again at
        // the settled final position when one exists, so a late `Playing`
        // or `End` can never move the server's resume point backwards.
        // Repeat until none remain, then finish finalization.
        loop {
            let corrections = {
                let mut state = match self.realtime_session.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                if state.pending_corrections.is_empty() {
                    state.phase = FinalizationPhase::Finalized;
                    break;
                }
                state.take_pending_corrections()
            };
            for (ep, sec) in corrections {
                if let Err(e) =
                    realtime_progress(http, &ep, sec, PlaybackEvent::End, false)
                        .await
                {
                    warn!(
                        "failed to reconcile late realtime report for {:?}: {e}",
                        ep.basename
                    );
                }
            }
        }
    }

    /// Mark `ep` as played unless a mark already succeeded for it (in this
    /// `write_progress` pass or earlier in the realtime loop). Successes
    /// are collected into `played_marks` for the finalization merge;
    /// failures record nothing, so a later attempt may still retry.
    async fn mark_played_if_needed(
        &self,
        http: &HttpClient,
        ep: &PlaybackData,
        stop_sec: i64,
        session: &SessionKey,
        played_marks: &mut HashSet<SessionKey>,
    ) {
        if played_marks.contains(session) {
            return;
        }
        {
            let state = match self.realtime_session.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if state.played_mark_done_key(session) {
                return;
            }
        }
        match mark_as_played(http, ep).await {
            Ok(()) => {
                played_marks.insert(session.clone());
                info!("marked as played: {:?} @ {stop_sec}s", ep.basename);
            }
            Err(e) => {
                warn!("mark_as_played failed for {:?}: {e}", ep.basename)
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
        // Snapshot the confirmed played marks once: realtime-loop
        // marks land in the session state directly, and
        // write_progress merges its own marks there before
        // returning, so by the time callers ask (after
        // write_progress) this set holds every mark the server
        // acknowledged. A mark still retrying in the realtime
        // loop is absent here, which reads as unmarked — the
        // safe direction for consumers patching local state.
        let played_marks = match self.realtime_session.lock() {
            Ok(state) => state.played_marks.clone(),
            Err(poisoned) => poisoned.into_inner().played_marks.clone(),
        };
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
                    played_marked: played_marks.contains(&session_key(ep)),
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
    /// Whether a `mark_as_played` request for this item
    /// actually succeeded on the server. Stricter than
    /// `completed`: reaching the threshold only means a mark
    /// was attempted (or will be retried), and the server's
    /// own auto-mark threshold is unknown, so consumers that
    /// mirror played state locally must key on this, never
    /// on `completed` alone.
    pub played_marked: bool,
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
        let suppress_realtime = progress_report_suppressed(
            self.disable_progress_report,
            self.data.server,
        );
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
        // Swap the subtitle track on episode switches. Plain mpv loads
        // the primary external subtitle via the global
        // `--sub-files-toggle` startup option, which mpv re-injects into
        // every later playlist entry until cleared; IINA/mpvnet never
        // receive that option, so their primary external subtitle is
        // applied by the loop via IPC instead. (Local deviation from
        // upstream's subtitle_injection_loop.)
        let startup_external_applied = !handle.is_iina && !handle.is_mpvnet;
        tokio::spawn(subtitle_swap_loop(
            client.clone(),
            client.subscribe_events(),
            playlist.clone(),
            data.clone(),
            resolved_urls.clone(),
            startup_external_applied,
        ));
        if !suppress_realtime {
            tokio::spawn(realtime_playing_feedback_loop_inner(
                data,
                client.clone(),
                http2,
                playlist.clone(),
                ordered_playlist.clone(),
                cancel_tx,
                realtime_started,
                self.realtime_session.clone(),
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

/// Timeout for ordinary subtitle-swap IPC commands (property reads,
/// `sub-remove`, `sid` writes, `change-list`). These are local and fast; a
/// stalled player must never block the swap loop for long.
const SUBTITLE_IPC_TIMEOUT: Duration = Duration::from_secs(5);

/// Timeout for resolving the currently loaded episode (2-4 serial local IPC
/// reads). Wider than a single command so a busy mpv (still opening the
/// stream / external subtitle) does not spuriously skip a swap.
const EPISODE_QUERY_TIMEOUT: Duration = Duration::from_secs(10);

/// Timeout for one `sub-add` attempt. `sub-add` is a spawn-thread command:
/// mpv opens the subtitle URL over the network before replying, so on a slow
/// server this legitimately takes far longer than a local property write.
const SUB_ADD_TIMEOUT: Duration = Duration::from_secs(30);

/// Bounded `sub-add` attempts per episode switch. Before every attempt the
/// current `track-list` is checked for the exact URL, so a timed-out attempt
/// that mpv actually applied is confirmed instead of duplicated.
const SUB_ADD_ATTEMPTS: usize = 3;

/// How long to poll `track-list` after a `sub-add` timeout, waiting for
/// mpv's loading thread to finish and reveal the track.
const SUB_ADD_CONFIRM_POLL: Duration = Duration::from_secs(5);

/// Pause between failed apply attempts.
const SUBTITLE_RETRY_DELAY: Duration = Duration::from_millis(500);

/// Delay before re-checking an uncommitted swap (failed apply, incomplete
/// removal) when no further `file-loaded` will fire for the same episode.
const SUBTITLE_RECHECK_DELAY: Duration = Duration::from_secs(5);

/// Cap on consecutive delayed re-checks without an intervening
/// `file-loaded` or successful check. Without it a persistently
/// failing swap would retry for the whole episode — repeated local
/// IPC, repeated subtitle downloads, and `sid=no` re-forced over a
/// manual track choice on every pass.
const SUBTITLE_MAX_DELAYED_RECHECKS: usize = 3;

/// Timing knobs for the subtitle swap loop, bundled so tests can shrink the
/// network-scale timeouts instead of waiting them out.
#[derive(Debug, Clone, Copy)]
struct SubtitleSwapTiming {
    ipc: Duration,
    episode_query: Duration,
    sub_add: Duration,
    confirm_poll: Duration,
    retry_delay: Duration,
    recheck_delay: Duration,
}

impl Default for SubtitleSwapTiming {
    fn default() -> Self {
        Self {
            ipc: SUBTITLE_IPC_TIMEOUT,
            episode_query: EPISODE_QUERY_TIMEOUT,
            sub_add: SUB_ADD_TIMEOUT,
            confirm_poll: SUB_ADD_CONFIRM_POLL,
            retry_delay: SUBTITLE_RETRY_DELAY,
            recheck_delay: SUBTITLE_RECHECK_DELAY,
        }
    }
}

/// What prompted one subtitle check. The distinction matters for the
/// primary episode's startup external subtitle: before its `file-loaded`
/// mpv's own external-file loader may still be loading it, so its absence
/// proves nothing; `file-loaded` fires only after that loader finished,
/// so absence then means the startup load really failed and a `sub-add`
/// rescue cannot race the loader. Elapsed time alone never proves the
/// loader finished — a slow startup subtitle can outlast any fixed
/// delay — so only a real `file-loaded` (or, when that event was missed
/// before subscribing, an advancing playback position, which cannot
/// happen until loading completed) settles the primary load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubtitleCheckTrigger {
    /// Immediate check when the loop starts.
    Initial,
    /// mpv reported a file finished loading (external files included).
    FileLoaded,
    /// Event stream lagged; re-checking whatever is current.
    Lagged,
    /// Delayed re-check scheduled by an earlier uncommitted check.
    Delayed,
}

/// Outcome of one subtitle check, telling the loop whether to keep
/// waiting for events, stop, or re-check after a delay. The delayed
/// re-check exists because an uncommitted failure on the current
/// episode otherwise waits for a `file-loaded` that will not fire
/// again for the same episode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwapOutcome {
    Continue,
    Disconnected,
    RetryIn {
        delay: Duration,
        /// Whether this re-check counts against the delayed-recheck
        /// cap. Waiting for the primary startup load to settle does
        /// not: it is not a failure retry, and capping it would
        /// abandon a slow-but-healthy load (or a missed
        /// `file-loaded`) with the global option still pending.
        budgeted: bool,
    },
}

/// The subtitle form precomputed for one episode, unified across the four
/// shapes [`Subtitle`] can carry. Selection itself happened when the
/// episode data was built; the swap loop only applies this form verbatim.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SubtitleForm {
    /// External subtitle URL/path to load with `sub-add ... select`.
    External(String),
    /// Embedded subtitle track index (mpv `sid`, 1-based).
    Inner(i64),
    /// Explicit no-subtitle choice (`sid=no`).
    None,
    /// Nothing precomputed; restore mpv's own track selection (`sid=auto`).
    Auto,
}

impl SubtitleForm {
    fn of(sub: &Subtitle) -> Self {
        if sub.none {
            Self::None
        } else if let Some(url) =
            sub.external.as_ref().filter(|s| !s.is_empty())
        {
            Self::External(url.clone())
        } else if let Some(idx) = sub.inner_index {
            Self::Inner(idx)
        } else {
            Self::Auto
        }
    }

    fn external_url(&self) -> Option<&str> {
        match self {
            Self::External(url) => Some(url),
            _ => None,
        }
    }

    /// Log-safe description: external URLs carry the server token in their
    /// query string, so only the pre-query part is ever logged.
    fn describe(&self) -> String {
        match self {
            Self::External(url) => {
                format!("external({})", redact_url_for_log(url))
            }
            Self::Inner(idx) => format!("inner(sid={idx})"),
            Self::None => "none".to_owned(),
            Self::Auto => "auto".to_owned(),
        }
    }
}

/// Strip the query string (which carries `api_key`/token) for logging.
fn redact_url_for_log(url: &str) -> &str {
    url.split('?').next().unwrap_or(url)
}

/// What one episode switch must do to mpv's subtitle selection.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SubtitleSwapPlan {
    from_title: Option<String>,
    /// External subtitle URLs whose tracks must not survive into this
    /// episode: the startup `--sub-files-toggle` URL (mpv re-injects it
    /// into every file until the global option is cleared) and the
    /// previously applied external URL. Removal matches these URLs exactly
    /// against `external-filename`; track ids are never carried across
    /// files (mpv reassigns them per file) and unrelated external tracks
    /// (sidecars, manually added) are never guessed at.
    remove_urls: Vec<String>,
    form: SubtitleForm,
}

/// Tracks which episode's subtitle form is currently applied in mpv, plus
/// the startup external subtitle that mpv's global `sub-files` option would
/// otherwise re-inject into every later playlist entry.
///
/// Seeding depends on whether the startup arguments actually applied the
/// primary form: plain mpv gets `--sub-files-toggle` / `--sid`, but
/// IINA/mpvnet never receive the external startup option, so their primary
/// external subtitle starts unapplied and the loop applies it via IPC like
/// any other episode.
#[derive(Debug)]
struct SubtitleSwapState {
    primary_title: String,
    applied_title: Option<String>,
    applied_form: Option<SubtitleForm>,
    /// Primary external URL passed via `--sub-files-toggle`, when it was.
    /// Kept for the whole session: until the global option is cleared mpv
    /// re-adds this track to each new file, and exact-URL removal on every
    /// switch is the belt to the `change-list` braces.
    startup_external: Option<String>,
    startup_global_cleared: bool,
    /// The primary load is known settled for the current primary
    /// visit: a real `file-loaded` for the primary episode was
    /// observed, or (first visit only) a numeric `time-pos` was read
    /// — mpv reports it unavailable until playback is initialized,
    /// which happens after external files load, so it covers a
    /// `file-loaded` missed before subscribing even when paused at
    /// the start. Never set by elapsed time alone, and reset when
    /// leaving the primary episode: a later visit loads the file
    /// (and the still-pending global startup subtitle) afresh, so
    /// evidence from an earlier visit must not settle it.
    primary_load_settled: bool,
    /// Whether the primary episode has been left since the loop
    /// started. Numeric `time-pos` only settles the first visit:
    /// on a re-entry check it could still be the previous file's
    /// position while the primary reload has not initialized yet.
    primary_left: bool,
}

impl SubtitleSwapState {
    fn new(primary: &PlaybackData, startup_external_applied: bool) -> Self {
        let form = SubtitleForm::of(&primary.sub);
        let startup_external = match (&form, startup_external_applied) {
            (SubtitleForm::External(url), true) => Some(url.clone()),
            _ => None,
        };
        // Inner/none/auto forms reach mpv through `--sid` (or its absence)
        // on every mpv-family player; only an external form on
        // IINA/mpvnet was never applied at startup.
        let primary_applied =
            startup_external.is_some() || form.external_url().is_none();
        Self {
            primary_title: primary.media_title.clone(),
            applied_title: primary_applied.then(|| primary.media_title.clone()),
            applied_form: primary_applied.then_some(form),
            startup_external,
            startup_global_cleared: false,
            primary_load_settled: false,
            primary_left: false,
        }
    }

    /// Plan the swap for `title`, or `None` when its form is already
    /// applied (same episode re-reported, or a retry after commit).
    fn plan(
        &self,
        title: &str,
        form: SubtitleForm,
    ) -> Option<SubtitleSwapPlan> {
        if self.applied_title.as_deref() == Some(title) {
            return None;
        }
        let desired = form.external_url();
        let mut remove_urls: Vec<String> = Vec::new();
        let candidates = [
            self.startup_external.as_deref(),
            self.applied_form.as_ref().and_then(|f| f.external_url()),
        ];
        for url in candidates
            .into_iter()
            .flatten()
            .filter(|url| Some(*url) != desired)
        {
            if !remove_urls.iter().any(|u| u == url) {
                remove_urls.push(url.to_owned());
            }
        }
        Some(SubtitleSwapPlan {
            from_title: self.applied_title.clone(),
            remove_urls,
            form,
        })
    }

    /// Record a successfully applied swap.
    fn commit(&mut self, title: String, form: SubtitleForm) {
        self.applied_title = Some(title);
        self.applied_form = Some(form);
    }

    /// The global `sub-files` entry still needs clearing, if any.
    fn pending_startup_global(&self) -> Option<&str> {
        if self.startup_global_cleared {
            None
        } else {
            self.startup_external.as_deref()
        }
    }

    fn mark_startup_global_cleared(&mut self) {
        self.startup_global_cleared = true;
    }

    /// Record which episode a check observed, resetting the settled
    /// evidence whenever the primary episode is left. Re-entering it
    /// starts a fresh load (global startup subtitle included), so
    /// the pending guard must apply again until this visit settles.
    fn observe_title(&mut self, title: &str) {
        if title != self.primary_title {
            self.primary_left = true;
            self.primary_load_settled = false;
        }
    }
}

/// One external subtitle track as reported by mpv's `track-list`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ExternalSubTrack {
    id: i64,
    filename: Option<String>,
    selected: bool,
}

/// Extract the external subtitle tracks from a `track-list` property value.
/// Non-array / malformed values yield an empty list.
fn external_subtitle_tracks(
    track_list: &serde_json::Value,
) -> Vec<ExternalSubTrack> {
    let Some(tracks) = track_list.as_array() else {
        return Vec::new();
    };
    tracks
        .iter()
        .filter(|t| {
            t.get("type").and_then(|v| v.as_str()) == Some("sub")
                && t.get("external").and_then(|v| v.as_bool()) == Some(true)
        })
        .filter_map(|t| {
            Some(ExternalSubTrack {
                id: t.get("id")?.as_i64()?,
                filename: t
                    .get("external-filename")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned),
                selected: t
                    .get("selected")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            })
        })
        .collect()
}

/// The external track loaded from exactly `url`, if present in this file.
/// Identity is the URL alone: ids are per-file, and a lone unmatched
/// external track (sidecar, manually added) is never assumed to be ours.
fn exact_external_track<'a>(
    tracks: &'a [ExternalSubTrack],
    url: &str,
) -> Option<&'a ExternalSubTrack> {
    tracks.iter().find(|t| t.filename.as_deref() == Some(url))
}

/// Track ids to `sub-remove` for `url`: every exact `external-filename`
/// match (duplicates included), nothing else.
fn exact_removal_ids(tracks: &[ExternalSubTrack], url: &str) -> Vec<i64> {
    tracks
        .iter()
        .filter(|t| t.filename.as_deref() == Some(url))
        .map(|t| t.id)
        .collect()
}

/// One subtitle-swap IPC failure, split so the loop can stop on disconnect,
/// confirm-after-timeout on `sub-add`, and merely log everything else.
#[derive(Debug)]
enum SubtitleIpcError {
    Disconnected,
    TimedOut(Duration),
    Failed(String),
    /// The episode this check planned for is no longer current, so its
    /// remaining writes must not land on the episode now showing. The
    /// queued `file-loaded` for that episode plans its own swap.
    StaleEpisode,
    /// The current episode could not be resolved (loading, unmatched,
    /// or the episode query timed out). Unlike `StaleEpisode` this
    /// does not prove a switch happened, so it is a retryable
    /// failure: abandoning as stale would stall the swap until an
    /// event that may never fire for the same episode.
    UnresolvedEpisode,
}

impl std::fmt::Display for SubtitleIpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disconnected => write!(f, "mpv IPC disconnected"),
            Self::TimedOut(d) => write!(f, "timed out after {d:?}"),
            Self::Failed(e) => write!(f, "{e}"),
            Self::StaleEpisode => {
                write!(f, "episode changed before subtitle write")
            }
            Self::UnresolvedEpisode => {
                write!(f, "current episode unresolved before subtitle write")
            }
        }
    }
}

async fn subtitle_ipc(
    client: &MpvClient,
    cmd: &str,
    args: &[serde_json::Value],
    timeout: Duration,
) -> Result<Option<serde_json::Value>, SubtitleIpcError> {
    match tokio::time::timeout(timeout, client.command(cmd, args)).await {
        Ok(Ok(data)) => Ok(data),
        Ok(Err(ClientError::Disconnected)) => {
            Err(SubtitleIpcError::Disconnected)
        }
        Ok(Err(e)) => Err(SubtitleIpcError::Failed(e.to_string())),
        Err(_) => Err(SubtitleIpcError::TimedOut(timeout)),
    }
}

/// Query mpv's raw `track-list`. `Ok(None)` when the property is
/// unavailable. Note mpv returns an empty array (not unavailable) while
/// a file is still opening, before any track exists.
async fn query_track_list(
    client: &MpvClient,
    timing: SubtitleSwapTiming,
) -> Result<Option<serde_json::Value>, SubtitleIpcError> {
    use serde_json::json;
    subtitle_ipc(client, "get_property", &[json!("track-list")], timing.ipc)
        .await
}

/// Whether a raw `track-list` proves the file's tracks exist. An empty
/// array means the file is still opening: an external subtitle absent
/// from it is not missing, it simply has not been loaded yet, and
/// `sub-add`-ing it then would race mpv's own external-file loader into
/// a duplicate track and a second download.
fn track_list_loaded(track_list: &serde_json::Value) -> bool {
    track_list
        .as_array()
        .is_some_and(|tracks| !tracks.is_empty())
}

/// Query mpv's external subtitle tracks. `Ok(None)` when `track-list` is
/// unavailable (file still loading).
async fn query_external_sub_tracks(
    client: &MpvClient,
    timing: SubtitleSwapTiming,
) -> Result<Option<Vec<ExternalSubTrack>>, SubtitleIpcError> {
    Ok(query_track_list(client, timing)
        .await?
        .map(|v| external_subtitle_tracks(&v)))
}

/// Outcome of waiting for the current file's tracks to exist, split
/// the same way as [`EpisodePresence`]: only `Changed` proves the
/// episode switched while waiting (the queued `file-loaded` plans
/// the new swap, so the caller continues without consuming the
/// delayed-recheck budget); `Deferred` — tracks never appeared, the
/// episode is temporarily unresolvable, or the track query failed —
/// proves nothing and stays a budgeted re-check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitForTracks {
    Ready,
    Changed,
    Deferred,
}

/// Wait briefly for the current file's tracks to exist before applying
/// an external subtitle. The loop's immediate startup check can run
/// while mpv is still opening the primary file (`playlist-pos`/title
/// already resolve, `track-list` still empty); applying then races the
/// file load.
#[allow(clippy::too_many_arguments)]
async fn wait_for_tracks(
    client: &MpvClient,
    playlist: &HashMap<String, PlaybackData>,
    primary: &PlaybackData,
    resolved_urls: &Mutex<HashMap<String, String>>,
    title: &str,
    timing: SubtitleSwapTiming,
) -> Result<WaitForTracks, SubtitleIpcError> {
    let deadline = tokio::time::Instant::now() + timing.confirm_poll;
    let mut last_episode_check = tokio::time::Instant::now();
    loop {
        match query_track_list(client, timing).await {
            Ok(Some(track_list)) if track_list_loaded(&track_list) => {
                return Ok(WaitForTracks::Ready);
            }
            Ok(_) => {}
            Err(SubtitleIpcError::Disconnected) => {
                return Err(SubtitleIpcError::Disconnected);
            }
            Err(e) => {
                debug!(
                    episode = %title,
                    "subtitle-swap: track-list query failed while waiting for tracks: {e}"
                );
                return Ok(WaitForTracks::Deferred);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            debug!(
                episode = %title,
                "subtitle-swap: tracks not loaded yet, deferring external subtitle apply"
            );
            return Ok(WaitForTracks::Deferred);
        }
        // Abandon promptly on an episode switch instead of waiting
        // out the window; the queued file-loaded plans the new swap.
        // An unresolved episode also defers: the caller re-checks
        // after a delay instead of applying blind. The two stay
        // distinct so a confirmed switch does not consume the
        // delayed-recheck budget.
        if last_episode_check.elapsed() >= Duration::from_secs(1) {
            last_episode_check = tokio::time::Instant::now();
            match still_on_episode(
                client,
                playlist,
                primary,
                resolved_urls,
                title,
                timing,
            )
            .await?
            {
                EpisodePresence::Current => {}
                EpisodePresence::Changed => {
                    debug!(
                        episode = %title,
                        "subtitle-swap: episode changed while waiting \
                         for tracks, abandoning stale apply"
                    );
                    return Ok(WaitForTracks::Changed);
                }
                EpisodePresence::Unknown => {
                    return Ok(WaitForTracks::Deferred);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Clear the startup external subtitle from mpv's global `sub-files`
/// option so later playlist entries stop re-inheriting it.
///
/// Timing matters: clearing before mpv's external-file loader has read the
/// option for the primary file could drop the primary subtitle itself, so
/// while the primary episode is on screen this only clears once its exact
/// track is visible in `track-list` (proof the loader already ran). On any
/// later episode it clears unconditionally. `force` is set once the
/// primary load is known settled on evidence (`file-loaded` received,
/// or playback position advancing): the loader has finished either way, so
/// clearing even when the exact track never appeared is safe and lets
/// the missing-track rescue below `sub-add` it without the global
/// option re-injecting it into later episodes. A failed clear stays
/// pending and is retried on the next check; exact-URL track removal on
/// every switch covers the interim. Returns `false` only on disconnect.
async fn ensure_startup_global_cleared(
    client: &MpvClient,
    state: &mut SubtitleSwapState,
    title: &str,
    force: bool,
    timing: SubtitleSwapTiming,
) -> bool {
    use serde_json::json;
    let Some(url) = state.pending_startup_global().map(str::to_owned) else {
        return true;
    };
    if title == state.primary_title && !force {
        match query_external_sub_tracks(client, timing).await {
            Ok(Some(tracks))
                if exact_external_track(&tracks, &url).is_some() => {}
            Ok(_) => {
                debug!(
                    episode = %title,
                    "subtitle-swap: startup external track not loaded yet, \
                     deferring global sub-files clear"
                );
                return true;
            }
            Err(SubtitleIpcError::Disconnected) => return false,
            Err(e) => {
                debug!(
                    episode = %title,
                    "subtitle-swap: track-list query failed, \
                     deferring global sub-files clear: {e}"
                );
                return true;
            }
        }
    }
    match subtitle_ipc(
        client,
        "change-list",
        &[json!("sub-files"), json!("remove"), json!(url)],
        timing.ipc,
    )
    .await
    {
        Ok(_) => {
            state.mark_startup_global_cleared();
            info!(
                episode = %title,
                startup_subtitle = %redact_url_for_log(&url),
                "subtitle-swap: cleared startup subtitle from global \
                 sub-files option"
            );
            true
        }
        Err(SubtitleIpcError::Disconnected) => false,
        Err(e) => {
            warn!(
                episode = %title,
                startup_subtitle = %redact_url_for_log(&url),
                "subtitle-swap: clearing global sub-files failed, \
                 will retry: {e}"
            );
            true
        }
    }
}

/// Remove this file's external tracks loaded from exactly `urls`.
/// Returns `Ok(true)` when every such track is gone (or was absent),
/// `Ok(false)` when removal could not be completed,
/// `Err(Disconnected)` when the IPC connection closed,
/// `Err(StaleEpisode)` when the episode changed after the track query
/// but before a `sub-remove` write — the ids came from the previous
/// file's track-list and could name a different track in the new one —
/// and `Err(UnresolvedEpisode)` when the current episode could not
/// be resolved before a write, which proves no switch and stays a
/// retryable deferral instead of an abandonment.
#[allow(clippy::too_many_arguments)]
async fn remove_exact_external_tracks(
    client: &MpvClient,
    playlist: &HashMap<String, PlaybackData>,
    primary: &PlaybackData,
    resolved_urls: &Mutex<HashMap<String, String>>,
    urls: &[String],
    title: &str,
    timing: SubtitleSwapTiming,
) -> Result<bool, SubtitleIpcError> {
    use serde_json::json;
    if urls.is_empty() {
        return Ok(true);
    }
    let tracks = match query_external_sub_tracks(client, timing).await {
        Ok(Some(tracks)) => tracks,
        Ok(None) => {
            warn!(
                episode = %title,
                "subtitle-swap: track-list unavailable, cannot remove \
                 previous external track"
            );
            return Ok(false);
        }
        Err(SubtitleIpcError::Disconnected) => {
            return Err(SubtitleIpcError::Disconnected);
        }
        Err(e) => {
            warn!(
                episode = %title,
                "subtitle-swap: track-list query failed: {e}"
            );
            return Ok(false);
        }
    };
    let mut complete = true;
    for url in urls {
        for id in exact_removal_ids(&tracks, url) {
            ensure_still_on_episode(
                client,
                playlist,
                primary,
                resolved_urls,
                title,
                timing,
            )
            .await?;
            match subtitle_ipc(client, "sub-remove", &[json!(id)], timing.ipc)
                .await
            {
                Ok(_) => debug!(
                    episode = %title,
                    track_id = id,
                    removed_subtitle = %redact_url_for_log(url),
                    "subtitle-swap: removed previous external track"
                ),
                Err(SubtitleIpcError::Disconnected) => {
                    return Err(SubtitleIpcError::Disconnected);
                }
                Err(e) => {
                    complete = false;
                    warn!(
                        episode = %title,
                        track_id = id,
                        removed_subtitle = %redact_url_for_log(url),
                        "subtitle-swap: sub-remove failed: {e}"
                    );
                }
            }
        }
    }
    Ok(complete)
}

/// Select the exact external track for `url` if this file already has it
/// (startup re-injection, a timed-out `sub-add` mpv actually applied, or a
/// manually added copy). `Ok(true)` when it is now selected, `Ok(false)`
/// only when a loaded `track-list` proves it absent. Anything that
/// leaves absence unproven — unavailable or empty `track-list` (file
/// still opening or reloading), a failed query, or the exact track
/// present but `sid` selection failing — is an error, not absence:
/// reporting absence would let the caller `sub-add` a duplicate of a
/// track it merely failed to see or select.
#[allow(clippy::too_many_arguments)]
async fn select_exact_external_track(
    client: &MpvClient,
    playlist: &HashMap<String, PlaybackData>,
    primary: &PlaybackData,
    resolved_urls: &Mutex<HashMap<String, String>>,
    url: &str,
    title: &str,
    timing: SubtitleSwapTiming,
) -> Result<bool, SubtitleIpcError> {
    use serde_json::json;
    let tracks = match query_track_list(client, timing).await {
        Ok(Some(track_list)) if track_list_loaded(&track_list) => {
            external_subtitle_tracks(&track_list)
        }
        Ok(_) => {
            return Err(SubtitleIpcError::Failed(
                "track-list unavailable or empty; external track \
                 absence unproven"
                    .to_owned(),
            ));
        }
        Err(e) => return Err(e),
    };
    let Some(track) = exact_external_track(&tracks, url) else {
        return Ok(false);
    };
    if track.selected {
        return Ok(true);
    }
    ensure_still_on_episode(
        client,
        playlist,
        primary,
        resolved_urls,
        title,
        timing,
    )
    .await?;
    // The id comes from this file's fresh track-list, so it cannot name a
    // different file's track.
    match subtitle_ipc(
        client,
        "set_property",
        &[json!("sid"), json!(track.id)],
        timing.ipc,
    )
    .await
    {
        Ok(_) => Ok(true),
        Err(e) => {
            warn!(
                episode = %title,
                track_id = track.id,
                "subtitle-swap: selecting existing external track failed: {e}"
            );
            Err(e)
        }
    }
}

/// Where the episode a check planned for stands now. Only `Changed`
/// (a different matched title) proves a switch; `Unknown` (loading,
/// unmatched, query timeout) proves nothing and must stay retryable
/// rather than abandoning the check as stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EpisodePresence {
    Current,
    Changed,
    Unknown,
}

/// Whether the episode mpv currently shows is still `title`. Used before
/// retrying an apply so a slow `sub-add` never lands the previous
/// episode's subtitle on the episode the user already switched to; the
/// queued `file-loaded` for that episode then plans its own swap.
async fn still_on_episode(
    client: &MpvClient,
    playlist: &HashMap<String, PlaybackData>,
    primary: &PlaybackData,
    resolved_urls: &Mutex<HashMap<String, String>>,
    title: &str,
    timing: SubtitleSwapTiming,
) -> Result<EpisodePresence, SubtitleIpcError> {
    match tokio::time::timeout(
        timing.episode_query,
        query_current_episode(client, playlist, Some(primary), resolved_urls),
    )
    .await
    {
        Ok(PollEpisode::Matched { title: current, .. }) => {
            Ok(if current == title {
                EpisodePresence::Current
            } else {
                EpisodePresence::Changed
            })
        }
        Ok(PollEpisode::Disconnected) => Err(SubtitleIpcError::Disconnected),
        Ok(PollEpisode::Loading | PollEpisode::Unmatched) => {
            Ok(EpisodePresence::Unknown)
        }
        Err(_) => Ok(EpisodePresence::Unknown),
    }
}

/// Write guard for every subtitle mutation (`sub-remove`, `set sid`,
/// `sub-add`): re-check the current episode immediately before the
/// write, for every form. A check planned for one episode must never
/// land its writes on the episode the user switched to meanwhile —
/// track ids and `sid` indices are per-file, so a stale write can
/// remove or select the wrong track there. `Err(StaleEpisode)`
/// abandons the check uncommitted; the queued `file-loaded` for the
/// new episode plans its own swap. `Err(UnresolvedEpisode)` (the
/// episode is loading, unmatched, or the query timed out) proves
/// no switch, so the caller defers to a budgeted re-check instead
/// of abandoning. Only local IPC is queried, never the media
/// server.
#[allow(clippy::too_many_arguments)]
async fn ensure_still_on_episode(
    client: &MpvClient,
    playlist: &HashMap<String, PlaybackData>,
    primary: &PlaybackData,
    resolved_urls: &Mutex<HashMap<String, String>>,
    title: &str,
    timing: SubtitleSwapTiming,
) -> Result<(), SubtitleIpcError> {
    match still_on_episode(
        client,
        playlist,
        primary,
        resolved_urls,
        title,
        timing,
    )
    .await?
    {
        EpisodePresence::Current => Ok(()),
        EpisodePresence::Changed => {
            debug!(
                episode = %title,
                "subtitle-swap: episode changed before subtitle write, \
                 abandoning stale check"
            );
            Err(SubtitleIpcError::StaleEpisode)
        }
        EpisodePresence::Unknown => {
            debug!(
                episode = %title,
                "subtitle-swap: current episode unresolved before \
                 subtitle write, deferring to re-check"
            );
            Err(SubtitleIpcError::UnresolvedEpisode)
        }
    }
}

/// Poll `track-list` for the external track a `sub-add` should have
/// produced, selecting the exact URL when present. Only the exact URL
/// counts: mpv does not normalize URLs in `external-filename`, and any
/// other selected external track is a previous episode's residue or a
/// sidecar/manual track — treating it as success would commit a
/// subtitle that is not showing and swallow the real load failure.
/// Returns `Ok(false)` when the exact track does not appear within
/// the confirm window. `Err(StaleEpisode)` means the episode changed
/// while polling, so the caller abandons this check;
/// `Err(UnresolvedEpisode)` means the current episode could not be
/// resolved, so the caller defers to a budgeted re-check instead of
/// treating the subtitle as unconfirmed.
#[allow(clippy::too_many_arguments)]
async fn confirm_external_applied(
    client: &MpvClient,
    playlist: &HashMap<String, PlaybackData>,
    primary: &PlaybackData,
    resolved_urls: &Mutex<HashMap<String, String>>,
    url: &str,
    title: &str,
    timing: SubtitleSwapTiming,
) -> Result<bool, SubtitleIpcError> {
    use serde_json::json;
    let deadline = tokio::time::Instant::now() + timing.confirm_poll;
    let mut last_episode_check = tokio::time::Instant::now();
    loop {
        match query_external_sub_tracks(client, timing).await {
            Ok(Some(tracks)) => {
                if let Some(track) = exact_external_track(&tracks, url) {
                    if track.selected {
                        return Ok(true);
                    }
                    ensure_still_on_episode(
                        client,
                        playlist,
                        primary,
                        resolved_urls,
                        title,
                        timing,
                    )
                    .await?;
                    // Fresh id from this file's track-list.
                    match subtitle_ipc(
                        client,
                        "set_property",
                        &[json!("sid"), json!(track.id)],
                        timing.ipc,
                    )
                    .await
                    {
                        Ok(_) => return Ok(true),
                        Err(SubtitleIpcError::Disconnected) => {
                            return Err(SubtitleIpcError::Disconnected);
                        }
                        Err(e) => {
                            warn!(
                                episode = %title,
                                track_id = track.id,
                                "subtitle-swap: selecting confirmed \
                                 external track failed: {e}"
                            );
                        }
                    }
                }
            }
            Ok(None) => {}
            Err(SubtitleIpcError::Disconnected) => {
                return Err(SubtitleIpcError::Disconnected);
            }
            Err(e) => {
                debug!(
                    episode = %title,
                    "subtitle-swap: track-list query failed while \
                     confirming sub-add: {e}"
                );
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(false);
        }
        if last_episode_check.elapsed() >= Duration::from_secs(1) {
            last_episode_check = tokio::time::Instant::now();
            match still_on_episode(
                client,
                playlist,
                primary,
                resolved_urls,
                title,
                timing,
            )
            .await?
            {
                EpisodePresence::Current => {}
                EpisodePresence::Changed => {
                    return Err(SubtitleIpcError::StaleEpisode);
                }
                EpisodePresence::Unknown => {
                    return Err(SubtitleIpcError::UnresolvedEpisode);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Apply an external subtitle with bounded retries.
///
/// `sub-add` loads over the network inside mpv before replying, so it gets
/// a wide timeout; a timeout is not assumed to be a failure — `track-list`
/// is polled for the exact URL and the track selected if mpv's loading
/// thread finished anyway. Every attempt first re-checks for the exact
/// track, so retries never duplicate it, and re-checks the current episode
/// so retries never apply onto a newer episode.
#[allow(clippy::too_many_arguments)]
async fn apply_external_subtitle(
    client: &MpvClient,
    playlist: &HashMap<String, PlaybackData>,
    primary: &PlaybackData,
    resolved_urls: &Mutex<HashMap<String, String>>,
    url: &str,
    title: &str,
    timing: SubtitleSwapTiming,
) -> Result<bool, SubtitleIpcError> {
    use serde_json::json;
    for attempt in 1..=SUB_ADD_ATTEMPTS {
        match select_exact_external_track(
            client,
            playlist,
            primary,
            resolved_urls,
            url,
            title,
            timing,
        )
        .await
        {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err(SubtitleIpcError::Disconnected) => {
                return Err(SubtitleIpcError::Disconnected);
            }
            Err(
                e @ (SubtitleIpcError::StaleEpisode
                | SubtitleIpcError::UnresolvedEpisode),
            ) => return Err(e),
            Err(e) => {
                // Could not see the track-list, so absence is unproven;
                // sub-adding now could duplicate an existing track.
                // Count it as a failed attempt and re-check instead.
                warn!(
                    episode = %title,
                    attempt,
                    form = %SubtitleForm::External(url.to_owned()).describe(),
                    "subtitle-swap: exact-track check failed, \
                     not sub-adding blind: {e}"
                );
                if attempt == SUB_ADD_ATTEMPTS {
                    break;
                }
                tokio::time::sleep(timing.retry_delay).await;
                match still_on_episode(
                    client,
                    playlist,
                    primary,
                    resolved_urls,
                    title,
                    timing,
                )
                .await?
                {
                    EpisodePresence::Current => {}
                    EpisodePresence::Changed => {
                        return Err(SubtitleIpcError::StaleEpisode);
                    }
                    EpisodePresence::Unknown => {
                        return Err(SubtitleIpcError::UnresolvedEpisode);
                    }
                }
                continue;
            }
        }
        ensure_still_on_episode(
            client,
            playlist,
            primary,
            resolved_urls,
            title,
            timing,
        )
        .await?;
        match subtitle_ipc(
            client,
            "sub-add",
            &[json!(url), json!("select")],
            timing.sub_add,
        )
        .await
        {
            Ok(_) => {
                // A success reply should mean the track exists; confirm
                // the exact URL is present before the caller
                // commits. If confirmation misses, fall through to the
                // bounded retry below instead of abandoning the episode:
                // the next attempt re-checks for the exact track first,
                // so a late-appearing track is selected, not duplicated.
                if confirm_external_applied(
                    client,
                    playlist,
                    primary,
                    resolved_urls,
                    url,
                    title,
                    timing,
                )
                .await?
                {
                    return Ok(true);
                }
                warn!(
                    episode = %title,
                    attempt,
                    form = %SubtitleForm::External(url.to_owned()).describe(),
                    "subtitle-swap: sub-add reported success but no \
                     selected external track confirmed; retrying"
                );
            }
            Err(SubtitleIpcError::Disconnected) => {
                return Err(SubtitleIpcError::Disconnected);
            }
            Err(e @ SubtitleIpcError::TimedOut(_)) => {
                warn!(
                    episode = %title,
                    attempt,
                    form = %SubtitleForm::External(url.to_owned()).describe(),
                    "subtitle-swap: sub-add {e}, confirming via track-list"
                );
                // mpv's loading thread may still finish; poll for the
                // track instead of blindly re-adding.
                if confirm_external_applied(
                    client,
                    playlist,
                    primary,
                    resolved_urls,
                    url,
                    title,
                    timing,
                )
                .await?
                {
                    return Ok(true);
                }
            }
            Err(e) => {
                warn!(
                    episode = %title,
                    attempt,
                    form = %SubtitleForm::External(url.to_owned()).describe(),
                    "subtitle-swap: sub-add failed: {e}"
                );
            }
        }
        if attempt == SUB_ADD_ATTEMPTS {
            break;
        }
        tokio::time::sleep(timing.retry_delay).await;
        match still_on_episode(
            client,
            playlist,
            primary,
            resolved_urls,
            title,
            timing,
        )
        .await?
        {
            EpisodePresence::Current => {}
            EpisodePresence::Changed => {
                debug!(
                    episode = %title,
                    "subtitle-swap: episode changed during sub-add \
                     retry, abandoning stale apply"
                );
                return Err(SubtitleIpcError::StaleEpisode);
            }
            EpisodePresence::Unknown => {
                return Err(SubtitleIpcError::UnresolvedEpisode);
            }
        }
    }
    Ok(false)
}

/// Apply one episode's precomputed subtitle form. `removal_complete` is
/// false when a previous external track could not be removed; for the
/// `Auto` form that degrades to `sid=no` rather than letting mpv's
/// external-track fallback reselect the previous episode's subtitle.
#[allow(clippy::too_many_arguments)]
async fn apply_subtitle_form(
    client: &MpvClient,
    playlist: &HashMap<String, PlaybackData>,
    primary: &PlaybackData,
    resolved_urls: &Mutex<HashMap<String, String>>,
    form: &SubtitleForm,
    removal_complete: bool,
    title: &str,
    timing: SubtitleSwapTiming,
) -> Result<bool, SubtitleIpcError> {
    use serde_json::json;
    if let SubtitleForm::External(url) = form {
        return apply_external_subtitle(
            client,
            playlist,
            primary,
            resolved_urls,
            url,
            title,
            timing,
        )
        .await;
    }
    let sid = match form {
        SubtitleForm::Inner(idx) => json!(idx),
        SubtitleForm::Auto if removal_complete => json!("auto"),
        // None, Auto with a surviving previous external track, and the
        // External form handled above all land here; sid=no is the safe
        // degradation for Auto so mpv cannot reselect the old track.
        _ => {
            if matches!(form, SubtitleForm::Auto) {
                warn!(
                    episode = %title,
                    "subtitle-swap: previous external track could not be \
                     removed; using sid=no instead of sid=auto so mpv does \
                     not reselect it"
                );
            }
            json!("no")
        }
    };
    for attempt in 1..=SUB_ADD_ATTEMPTS {
        // Inner/None/Auto reach this write without the external
        // form's wait; guard it the same way so a switch since the
        // initial episode query cannot receive this episode's sid.
        ensure_still_on_episode(
            client,
            playlist,
            primary,
            resolved_urls,
            title,
            timing,
        )
        .await?;
        match subtitle_ipc(
            client,
            "set_property",
            &[json!("sid"), sid.clone()],
            timing.ipc,
        )
        .await
        {
            Ok(_) => return Ok(true),
            Err(SubtitleIpcError::Disconnected) => {
                return Err(SubtitleIpcError::Disconnected);
            }
            Err(e) => {
                warn!(
                    episode = %title,
                    attempt,
                    form = %form.describe(),
                    "subtitle-swap: setting sid failed: {e}"
                );
            }
        }
        if attempt == SUB_ADD_ATTEMPTS {
            break;
        }
        tokio::time::sleep(timing.retry_delay).await;
        match still_on_episode(
            client,
            playlist,
            primary,
            resolved_urls,
            title,
            timing,
        )
        .await?
        {
            EpisodePresence::Current => {}
            EpisodePresence::Changed => {
                return Err(SubtitleIpcError::StaleEpisode);
            }
            EpisodePresence::Unknown => {
                return Err(SubtitleIpcError::UnresolvedEpisode);
            }
        }
    }
    Ok(false)
}

/// Whether the primary episode's load is known settled for this
/// visit, updating the state. Settled only on evidence: a real
/// `file-loaded` for the primary episode, or — first visit only —
/// a numeric `time-pos`. mpv reports `time-pos` unavailable until
/// playback is initialized, which is after external files load, so
/// a numeric reading covers a `file-loaded` missed before
/// subscribing even when paused at the start. On a re-entry the
/// numeric reading could still belong to the previous file, so
/// only `file-loaded` settles later visits. `Err(())` on
/// disconnect.
async fn primary_load_settled_now(
    client: &MpvClient,
    state: &mut SubtitleSwapState,
    title: &str,
    trigger: SubtitleCheckTrigger,
    timing: SubtitleSwapTiming,
) -> Result<bool, ()> {
    use serde_json::json;
    if title != state.primary_title {
        return Ok(false);
    }
    if trigger == SubtitleCheckTrigger::FileLoaded {
        state.primary_load_settled = true;
    }
    if state.primary_load_settled {
        return Ok(true);
    }
    if state.pending_startup_global().is_none() {
        return Ok(false);
    }
    if state.primary_left {
        return Ok(false);
    }
    match subtitle_ipc(client, "get_property", &[json!("time-pos")], timing.ipc)
        .await
    {
        Ok(value) => {
            if mpv_time_pos(value.as_ref()).is_some() {
                state.primary_load_settled = true;
                return Ok(true);
            }
            Ok(false)
        }
        Err(SubtitleIpcError::Disconnected) => Err(()),
        Err(e) => {
            debug!(
                episode = %title,
                "subtitle-swap: time-pos query failed while waiting \
                 for primary load to settle: {e}"
            );
            Ok(false)
        }
    }
}

/// Inspect the currently loaded mpv episode and swap its subtitle track to
/// the precomputed form when the episode changed.
///
/// Failures are logged and leave the state uncommitted; the returned
/// [`SwapOutcome`] tells the loop to re-check after a delay (no further
/// `file-loaded` fires for the same episode) or stop on disconnect.
/// Playback and progress reporting are never affected, and no server
/// request is ever made — sibling subtitles were precomputed when
/// playback started.
#[allow(clippy::too_many_arguments)]
async fn swap_subtitle_for_current_episode(
    client: &MpvClient,
    playlist: &HashMap<String, PlaybackData>,
    primary: &PlaybackData,
    resolved_urls: &Mutex<HashMap<String, String>>,
    state: &mut SubtitleSwapState,
    trigger: SubtitleCheckTrigger,
    timing: SubtitleSwapTiming,
) -> SwapOutcome {
    // Short failure re-check, counted against the delayed-recheck cap.
    let retry = SwapOutcome::RetryIn {
        delay: timing.recheck_delay,
        budgeted: true,
    };
    let episode = match tokio::time::timeout(
        timing.episode_query,
        query_current_episode(client, playlist, Some(primary), resolved_urls),
    )
    .await
    {
        Ok(ep) => ep,
        Err(_) => {
            warn!("subtitle-swap: timed out resolving current episode");
            return retry;
        }
    };

    let (title, ep) = match episode {
        PollEpisode::Matched { title, ep } => (title, ep),
        PollEpisode::Disconnected => return SwapOutcome::Disconnected,
        PollEpisode::Loading | PollEpisode::Unmatched => {
            debug!("subtitle-swap: no matched episode loaded, skipping");
            return SwapOutcome::Continue;
        }
    };

    // Leaving the primary episode resets its settled evidence: a
    // later visit reloads the file and the pending global startup
    // subtitle with it.
    state.observe_title(&title);

    // Settle the primary load only on evidence, never on elapsed time:
    // a real `file-loaded`, or a numeric `time-pos` on the first
    // visit when that event was missed before subscribing.
    let primary_settled =
        match primary_load_settled_now(client, state, &title, trigger, timing)
            .await
        {
            Ok(settled) => settled,
            Err(()) => return SwapOutcome::Disconnected,
        };

    if !ensure_startup_global_cleared(
        client,
        state,
        &title,
        primary_settled,
        timing,
    )
    .await
    {
        return SwapOutcome::Disconnected;
    }

    let form = SubtitleForm::of(&ep.sub);
    let plan = match state.plan(&title, form.clone()) {
        Some(plan) => plan,
        None => {
            // Already applied. One exception: an external form whose exact
            // track vanished (manual reload after the global option was
            // cleared, startup load failure) is re-applied; a merely
            // deselected track still exists and manual choices stand.
            let Some(url) = form.external_url() else {
                return SwapOutcome::Continue;
            };
            // While the startup global option is still pending on the
            // primary episode and its load is not known settled, mpv's
            // own external-file loader owns this track: its absence may
            // only mean the load has not finished, and replaying via
            // `sub-add` would race that loader into a duplicate track
            // and a second download. Wait for evidence of settling
            // (`file-loaded`, or advancing playback position) however
            // long the load takes; this wait is not a failure retry
            // and does not consume the delayed-recheck budget. Once
            // settled, the force-clear above has run; if it failed,
            // the short budgeted re-check retries it instead of
            // waiting out a network-scale delay. Once the global
            // option is cleared, a later disappearance is a real
            // missing track and falls through to the rescue below.
            if title == state.primary_title
                && state.pending_startup_global().is_some()
            {
                return if primary_settled {
                    retry
                } else {
                    SwapOutcome::RetryIn {
                        delay: timing.recheck_delay,
                        budgeted: false,
                    }
                };
            }
            match query_track_list(client, timing).await {
                // Empty track-list: the file is still opening and no
                // track exists yet. Absence here is not "missing";
                // defer to `file-loaded` instead of racing the load.
                Ok(Some(track_list))
                    if track_list_loaded(&track_list)
                        && exact_external_track(
                            &external_subtitle_tracks(&track_list),
                            url,
                        )
                        .is_none() =>
                {
                    debug!(
                        episode = %title,
                        form = %form.describe(),
                        "subtitle-swap: applied external track missing, \
                         re-applying"
                    );
                    // Force a fresh plan for the same title.
                    state.applied_title = None;
                    match state.plan(&title, form.clone()) {
                        Some(plan) => plan,
                        None => return SwapOutcome::Continue,
                    }
                }
                Ok(Some(track_list)) if track_list_loaded(&track_list) => {
                    return SwapOutcome::Continue;
                }
                // Empty or unavailable track-list: still opening, or a
                // transient query shape. Re-check after a delay rather
                // than waiting for an event that may already have fired.
                Ok(_) => return retry,
                Err(SubtitleIpcError::Disconnected) => {
                    return SwapOutcome::Disconnected;
                }
                Err(e) => {
                    debug!(
                        episode = %title,
                        "subtitle-swap: track-list query failed: {e}"
                    );
                    return retry;
                }
            }
        }
    };

    // Re-entering the primary episode while the startup global
    // option is still pending: this visit's external-file loader is
    // loading the startup subtitle again, and applying now (the
    // plan is `Some` because another episode was applied meanwhile)
    // would race it into a duplicate track — or be overridden when
    // it lands. Wait for this visit to settle, unless the exact
    // startup track is already visible (loader finished; only the
    // `change-list` clear keeps failing, and exact select/removal
    // handles the track itself).
    if title == state.primary_title
        && !primary_settled
        && let Some(startup_url) =
            state.pending_startup_global().map(str::to_owned)
    {
        match query_external_sub_tracks(client, timing).await {
            Ok(Some(tracks))
                if exact_external_track(&tracks, &startup_url).is_some() => {}
            Ok(_) => {
                return SwapOutcome::RetryIn {
                    delay: timing.recheck_delay,
                    budgeted: false,
                };
            }
            Err(SubtitleIpcError::Disconnected) => {
                return SwapOutcome::Disconnected;
            }
            Err(e) => {
                debug!(
                    episode = %title,
                    "subtitle-swap: track-list query failed while \
                     waiting for primary re-entry load to settle: {e}"
                );
                return retry;
            }
        }
    }

    info!(
        from = plan.from_title.as_deref().unwrap_or("<none>"),
        to = %title,
        form = %plan.form.describe(),
        remove = ?plan
            .remove_urls
            .iter()
            .map(|u| redact_url_for_log(u))
            .collect::<Vec<_>>(),
        "subtitle-swap: episode changed, swapping subtitle"
    );

    // An external apply must not race the file load: on the immediate
    // startup check (IINA/mpvnet primary) or a fast switch the tracks
    // may not exist yet. Wait briefly for them; if they never appear,
    // defer uncommitted to the next `file-loaded`.
    if plan.form.external_url().is_some() {
        match wait_for_tracks(
            client,
            playlist,
            primary,
            resolved_urls,
            &title,
            timing,
        )
        .await
        {
            Ok(WaitForTracks::Ready) => {}
            // Confirmed switch while waiting: the queued
            // `file-loaded` plans the new episode, so continue
            // without consuming the delayed-recheck budget.
            Ok(WaitForTracks::Changed) => return SwapOutcome::Continue,
            Ok(WaitForTracks::Deferred) => return retry,
            Err(SubtitleIpcError::Disconnected) => {
                return SwapOutcome::Disconnected;
            }
            Err(e) => {
                warn!(
                    episode = %title,
                    "subtitle-swap: waiting for tracks failed: {e}"
                );
                return retry;
            }
        }
        // The wait may have spanned a switch; never apply the previous
        // episode's subtitle onto the current one.
        match still_on_episode(
            client,
            playlist,
            primary,
            resolved_urls,
            &title,
            timing,
        )
        .await
        {
            Ok(EpisodePresence::Current) => {}
            Ok(EpisodePresence::Changed) => {
                debug!(
                    episode = %title,
                    "subtitle-swap: episode changed while waiting for tracks, abandoning stale apply"
                );
                return SwapOutcome::Continue;
            }
            Ok(EpisodePresence::Unknown) => return retry,
            Err(SubtitleIpcError::Disconnected) => {
                return SwapOutcome::Disconnected;
            }
            Err(e) => {
                warn!(
                    episode = %title,
                    "subtitle-swap: episode re-check failed: {e}"
                );
                return retry;
            }
        }
    }

    // Remove exact previous/startup external tracks from this file first;
    // mpv may have re-injected the startup one on load, and it would
    // otherwise stay selected (or be reselected by `sid=auto`). Removal
    // gets the same bounded retries as applying: a transient IPC failure
    // must not permanently degrade Auto to `sid=no` for the whole
    // episode (no further `file-loaded` fires for the same episode).
    for attempt in 1..=SUB_ADD_ATTEMPTS {
        let removal_complete = match remove_exact_external_tracks(
            client,
            playlist,
            primary,
            resolved_urls,
            &plan.remove_urls,
            &title,
            timing,
        )
        .await
        {
            Ok(complete) => complete,
            Err(SubtitleIpcError::Disconnected) => {
                return SwapOutcome::Disconnected;
            }
            Err(SubtitleIpcError::StaleEpisode) => {
                return SwapOutcome::Continue;
            }
            Err(SubtitleIpcError::UnresolvedEpisode) => {
                // Not proof of a switch; re-check after a delay
                // instead of applying (or stalling until an event
                // that may never fire for this episode).
                return retry;
            }
            Err(e) => {
                warn!(episode = %title, "subtitle-swap: removal failed: {e}");
                false
            }
        };

        match apply_subtitle_form(
            client,
            playlist,
            primary,
            resolved_urls,
            &plan.form,
            removal_complete,
            &title,
            timing,
        )
        .await
        {
            Ok(true) => {}
            Ok(false) => {
                warn!(
                    episode = %title,
                    form = %plan.form.describe(),
                    "subtitle-swap: applying subtitle failed, will \
                     re-check after a delay"
                );
                return retry;
            }
            Err(SubtitleIpcError::Disconnected) => {
                return SwapOutcome::Disconnected;
            }
            Err(SubtitleIpcError::StaleEpisode) => {
                return SwapOutcome::Continue;
            }
            Err(SubtitleIpcError::UnresolvedEpisode) => {
                return retry;
            }
            Err(e) => {
                warn!(
                    episode = %title,
                    form = %plan.form.describe(),
                    "subtitle-swap: applying subtitle failed: {e}"
                );
                return retry;
            }
        }

        if removal_complete {
            break;
        }
        if !matches!(plan.form, SubtitleForm::Auto) {
            // The desired form is applied and selected; a surviving
            // previous track is unselected menu residue only. Break to
            // the pre-commit check rather than re-applying on every
            // later check, but say so.
            warn!(
                episode = %title,
                form = %plan.form.describe(),
                "subtitle-swap: previous external track removal \
                 incomplete; will commit applied form if still on this episode, old track may \
                 remain unselected in the subtitle menu"
            );
            break;
        }
        if attempt == SUB_ADD_ATTEMPTS {
            // Auto degraded to sid=no above; do not commit that as the
            // episode's form. The delayed re-check retries removal and
            // only then restores sid=auto, so the episode self-heals
            // without waiting for another file-loaded.
            warn!(
                episode = %title,
                "subtitle-swap: removal still incomplete after \
                 {SUB_ADD_ATTEMPTS} attempts; Auto left uncommitted \
                 at sid=no, will re-check after a delay"
            );
            return retry;
        }
        tokio::time::sleep(timing.retry_delay).await;
        match still_on_episode(
            client,
            playlist,
            primary,
            resolved_urls,
            &title,
            timing,
        )
        .await
        {
            Ok(EpisodePresence::Current) => {}
            Ok(EpisodePresence::Changed) => return SwapOutcome::Continue,
            Ok(EpisodePresence::Unknown) => return retry,
            Err(SubtitleIpcError::Disconnected) => {
                return SwapOutcome::Disconnected;
            }
            Err(e) => {
                warn!(
                    episode = %title,
                    "subtitle-swap: episode re-check failed: {e}"
                );
                return retry;
            }
        }
    }

    // Final presence check before committing: writes landing just
    // before a switch must not record the old title as applied, or
    // switching back to it would plan `None` and keep the new
    // load's default subtitle. Unknown defers uncommitted; the
    // delayed re-check re-applies idempotently.
    match still_on_episode(
        client,
        playlist,
        primary,
        resolved_urls,
        &title,
        timing,
    )
    .await
    {
        Ok(EpisodePresence::Current) => {}
        Ok(EpisodePresence::Changed) => return SwapOutcome::Continue,
        Ok(EpisodePresence::Unknown) => return retry,
        Err(SubtitleIpcError::Disconnected) => {
            return SwapOutcome::Disconnected;
        }
        Err(e) => {
            warn!(
                episode = %title,
                "subtitle-swap: episode re-check failed: {e}"
            );
            return retry;
        }
    }
    state.commit(title.clone(), plan.form.clone());
    info!(
        episode = %title,
        form = %plan.form.describe(),
        "subtitle-swap: subtitle applied"
    );
    SwapOutcome::Continue
}

/// Listen for mpv `file-loaded` events and swap the subtitle track whenever
/// the loaded episode changes, mirroring [`chapter_injection_loop`].
///
/// Runs one immediate check on startup in case the first episode finished
/// loading before `start_loops` subscribed to IPC events.
/// `startup_external_applied` records whether the launch arguments really
/// carried the primary external subtitle (`--sub-files-toggle` is plain
/// mpv only; IINA/mpvnet primaries are applied here via IPC instead).
pub async fn subtitle_swap_loop(
    client: MpvClient,
    events: broadcast::Receiver<Event>,
    playlist: HashMap<String, PlaybackData>,
    primary: PlaybackData,
    resolved_urls: Arc<Mutex<HashMap<String, String>>>,
    startup_external_applied: bool,
) {
    subtitle_swap_loop_with_timing(
        client,
        events,
        playlist,
        primary,
        resolved_urls,
        startup_external_applied,
        SubtitleSwapTiming::default(),
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn subtitle_swap_loop_with_timing(
    client: MpvClient,
    mut events: broadcast::Receiver<Event>,
    playlist: HashMap<String, PlaybackData>,
    primary: PlaybackData,
    resolved_urls: Arc<Mutex<HashMap<String, String>>>,
    startup_external_applied: bool,
    timing: SubtitleSwapTiming,
) {
    let mut state = SubtitleSwapState::new(&primary, startup_external_applied);
    let mut delayed_rechecks = 0usize;

    // One check plus bookkeeping for its outcome: `None` keeps waiting
    // for events, `Some(deadline, trigger)` schedules a delayed
    // re-check, and disconnect ends the loop. A macro because the
    // check borrows the loop's state mutably.
    macro_rules! check {
        ($trigger:expr) => {
            match swap_subtitle_for_current_episode(
                &client,
                &playlist,
                &primary,
                &resolved_urls,
                &mut state,
                $trigger,
                timing,
            )
            .await
            {
                SwapOutcome::Continue => {
                    delayed_rechecks = 0;
                    None
                }
                SwapOutcome::Disconnected => return,
                SwapOutcome::RetryIn { delay, budgeted }
                    if !budgeted
                        || delayed_rechecks < SUBTITLE_MAX_DELAYED_RECHECKS =>
                {
                    if budgeted {
                        delayed_rechecks += 1;
                    }
                    Some((
                        tokio::time::Instant::now() + delay,
                        SubtitleCheckTrigger::Delayed,
                    ))
                }
                SwapOutcome::RetryIn { .. } => {
                    warn!(
                        "subtitle-swap: delayed re-check budget \
                         exhausted; waiting for next file-loaded"
                    );
                    None
                }
            }
        };
    }

    let mut pending = check!(SubtitleCheckTrigger::Initial);
    loop {
        // Wait for the next event, or for the delayed re-check deadline
        // when one is scheduled. Events arriving during the wait are
        // handled first; a `file-loaded` supersedes the pending
        // re-check, other events leave its deadline untouched.
        let recv = match pending {
            Some((deadline, _)) => {
                tokio::time::timeout_at(deadline, events.recv()).await
            }
            None => Ok(events.recv().await),
        };
        match recv {
            Err(_elapsed) => {
                if let Some((_, trigger)) = pending.take() {
                    pending = check!(trigger);
                }
            }
            Ok(Ok(ev)) => {
                if ev.event == "file-loaded" {
                    delayed_rechecks = 0;
                    pending = check!(SubtitleCheckTrigger::FileLoaded);
                }
            }
            Ok(Err(broadcast::error::RecvError::Lagged(skipped))) => {
                debug!(
                    skipped,
                    "subtitle-swap: event stream lagged; re-checking \
                     current episode"
                );
                pending = check!(SubtitleCheckTrigger::Lagged);
            }
            Ok(Err(broadcast::error::RecvError::Closed)) => break,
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

/// Send a `Playing` report for `ep` at `pos_sec`.
///
/// Nothing is sent once `write_progress` has started finalizing. A report
/// that was already in flight when finalization began is queued and
/// followed by a corrective `End` at the settled position after the final
/// writes (or immediately once finalization finished), because a late
/// `Sessions/Playing/Progress` arriving after `Stopped` can overwrite the
/// settled resume point on Emby/Jellyfin. A failed in-flight report is
/// corrected the same way: an error or timeout does not prove the server
/// never processed it. Successful reports also advance the
/// open session's fallback close position so a later dangling-session close
/// never falls back to `start_sec`.
async fn send_playing_report(
    http: &HttpClient,
    ep: &PlaybackData,
    pos_sec: i64,
    paused: bool,
    realtime_session: &Mutex<RealtimeSessionState>,
) -> PlayingReport {
    let can_send = match realtime_session.lock() {
        Ok(g) => g.accepts_new_report(),
        Err(p) => p.into_inner().accepts_new_report(),
    };
    if !can_send {
        return PlayingReport::Finalized;
    }

    let reported =
        realtime_progress(http, ep, pos_sec, PlaybackEvent::Playing, paused)
            .await;
    let (corrective_sec, done) = {
        let mut state = match realtime_session.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let corrective =
            state.settle_playing_report(ep, pos_sec, reported.is_ok());
        (corrective, state.phase != FinalizationPhase::Active)
    };
    if let Some(corrective_sec) = corrective_sec {
        let _ = realtime_progress(
            http,
            ep,
            corrective_sec,
            PlaybackEvent::End,
            false,
        )
        .await;
    }
    if done {
        return PlayingReport::Finalized;
    }
    PlayingReport::Sent(reported.is_ok())
}

/// Send a `Start` report for `ep` when the playing episode changes.
///
/// Nothing is sent once `write_progress` has started finalizing. The
/// outcome is settled whether the request succeeded or failed: a failed
/// `Start` may still have opened a session on the server, so while active
/// it is tracked for the dangling-session cleanup (without setting
/// `realtime_started`, which only a confirmed `Start` may set), and once
/// finalization has begun it is reconciled with a corrective `End` like a
/// successful one. Returns `true` when the loop should stop because
/// finalization owns the exit.
#[allow(clippy::too_many_arguments)]
async fn send_start_report(
    http: &HttpClient,
    ep: &PlaybackData,
    title: &str,
    pos_sec_opt: Option<i64>,
    paused: bool,
    realtime_session: &Mutex<RealtimeSessionState>,
    realtime_started: &AtomicBool,
) -> bool {
    let accepting = match realtime_session.lock() {
        Ok(g) => g.accepts_new_report(),
        Err(p) => p.into_inner().accepts_new_report(),
    };
    if !accepting {
        return true;
    }
    let started = realtime_progress(
        http,
        ep,
        pos_sec_opt.unwrap_or(0),
        PlaybackEvent::Start,
        paused,
    )
    .await
    .is_ok();
    let outcome = {
        let mut state = match realtime_session.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        state.settle_start_report(title.to_owned(), ep, pos_sec_opt, started)
    };
    match outcome {
        StartReport::Tracked => {
            realtime_started.store(true, Ordering::Release);
            false
        }
        StartReport::Unconfirmed => false,
        StartReport::Finalized(Some(close_sec)) => {
            let _ = realtime_progress(
                http,
                ep,
                close_sec,
                PlaybackEvent::End,
                false,
            )
            .await;
            true
        }
        StartReport::Finalized(None) => true,
    }
}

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
    realtime_session: &Mutex<RealtimeSessionState>,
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
    // The server takes the `End` position as the resume point, so it gets
    // the same resume rewind as the final write-back; completion judging
    // below keeps using the position actually reached. For a middle
    // episode (not primary/active/completed) this `End` is the only
    // write-back it ever gets.
    let end_sec = apply_resume_rewind(prev_ep, final_req_sec);
    let claimed = {
        let mut state = match realtime_session.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        state.begin_realtime_end(prev_ep)
    };
    // `claimed` is `None` when `write_progress` is finalizing (its final
    // writes and dangling cleanup settle sessions) or when it already
    // finalized this episode's position (a late `End` would only overwrite
    // that with the switch-time position). The played-mark check below
    // still runs, because a settled position does not prove `write_progress`'s
    // mark succeeded (or was even attempted).
    if let Some(claimed) = claimed {
        let success = realtime_progress(
            http,
            prev_ep,
            end_sec,
            PlaybackEvent::End,
            false,
        )
        .await
        .is_ok();
        let corrective_sec = {
            let mut state = match realtime_session.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            state.settle_realtime_end(prev_ep, claimed, end_sec, success)
        };
        if let Some(corrective_sec) = corrective_sec {
            // Finalization settled a different position while this `End`
            // was in flight, or the `End` failed: re-close at the settled
            // position, or at the switch-time position when finalization
            // had no entry for this episode, so a late/failed request
            // cannot clobber or leave a dangling session.
            let _ = realtime_progress(
                http,
                prev_ep,
                corrective_sec,
                PlaybackEvent::End,
                false,
            )
            .await;
        }
    }
    // Skip the mark only when one already succeeded; a duplicate request
    // buys nothing, but a failed or unattempted mark must not be
    // suppressed by finalization alone.
    let already_marked = {
        let state = match realtime_session.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        state.played_mark_done(prev_ep)
    };
    if !already_marked
        && prev_ep.is_complete_at(final_req_sec)
        && mark_as_played(http, prev_ep).await.is_ok()
    {
        let mut state = match realtime_session.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        state.record_played_mark(prev_ep);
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
        Arc::new(Mutex::new(RealtimeSessionState::default())),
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
    realtime_session: Arc<Mutex<RealtimeSessionState>>,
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
                        &realtime_session,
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
                    &realtime_session,
                )
                .await;
            }
            let start_pos = pos_sec_opt.unwrap_or(0);
            if send_start_report(
                &http,
                ep,
                &title,
                pos_sec_opt,
                paused,
                &realtime_session,
                &realtime_started,
            )
            .await
            {
                break;
            }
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
            let reported = match send_playing_report(
                &http,
                ep,
                pos_sec,
                paused,
                &realtime_session,
            )
            .await
            {
                PlayingReport::Finalized => break,
                PlayingReport::Sent(ok) => ok,
            };
            start_pos_correction.on_report(sampled_at, reported);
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
            let reported = match send_playing_report(
                &http,
                ep,
                pos_sec,
                paused,
                &realtime_session,
            )
            .await
            {
                PlayingReport::Finalized => break,
                PlayingReport::Sent(ok) => ok,
            };
            // A heartbeat/seek report carries the real position, so
            // its success also discharges a pending start correction;
            // its failure re-arms the correction retry from here.
            start_pos_correction.on_report(sampled_at, reported);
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
            resume_rewind_sec: 0,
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
            season_id: String::new(),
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

    #[test]
    fn active_episode_handle_shares_the_live_cell() {
        // Load-bearing for the tail new-episode watcher,
        // which polls this handle: returning a fresh Arc
        // would silently freeze it at the initial title.
        let mgr = make_mgr(PlaybackData::default());
        let handle = mgr.active_episode_handle();
        assert!(std::sync::Arc::ptr_eq(&handle, &mgr.active_episode));
        *mgr.active_episode.lock().unwrap() = Some("Ep 12".into());
        assert_eq!(handle.lock().unwrap().as_deref(), Some("Ep 12"));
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
    fn completed_entries_played_marked_only_on_confirmed_mark() {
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
        // Both episodes reached the completion threshold, but
        // only E01's mark_as_played request succeeded (E02's
        // failed or is still retrying): completed must not be
        // read as marked.
        mgr.stop_times.insert("Anime S01E01".into(), completion_sec);
        mgr.stop_times.insert("Anime S01E02".into(), completion_sec);
        mgr.realtime_session
            .lock()
            .unwrap()
            .record_played_mark(&dummy_data("Anime S01E01", 0));

        let entries = mgr.completed_entries();
        let by_title = |title: &str| {
            entries
                .iter()
                .find(|e| e.data.media_title == title)
                .copied()
                .unwrap()
        };
        let e1 = by_title("Anime S01E01");
        assert!(e1.completed && e1.played_marked);
        let e2 = by_title("Anime S01E02");
        assert!(e2.completed && !e2.played_marked);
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

    fn final_sample(
        title: &str,
        stop_sec: i64,
        duration_sec: Option<i64>,
    ) -> FinalPlaybackSample {
        FinalPlaybackSample {
            title: Some(title.to_owned()),
            stop_sec: Some(stop_sec),
            duration_sec,
            exit_entry: ExitEntry::Matched(title.to_owned()),
        }
    }

    /// The active episode's final position must reach `stop_times` even
    /// when the completion loop never sampled it (switched to EP2 and
    /// quit before its first poll): dropping it left the dangling-session
    /// cleanup to close EP2 at `start_sec`, resetting its resume point.
    #[test]
    fn merge_final_stop_for_unsampled_active_episode() {
        let mut mgr = playlist_mgr();
        mgr.playlist_stops.lock().unwrap().insert(EP1.into(), DONE);
        mgr.merge_stop_times(Some(EP2), final_sample(EP2, 500, Some(1420)));

        assert_eq!(mgr.stop_times.get(EP1), Some(&DONE));
        assert_eq!(mgr.stop_times.get(EP2), Some(&500));
        // The probed duration is recorded under the active title.
        assert_eq!(mgr.total_secs.get(EP2), Some(&1420));
    }

    /// A seek right before exit wins over the completion loop's last
    /// sampled position for the active episode, in both directions.
    #[test]
    fn merge_final_stop_overwrites_stale_sample() {
        let mut mgr = playlist_mgr();
        {
            let mut stops = mgr.playlist_stops.lock().unwrap();
            stops.insert(EP1.into(), DONE);
            stops.insert(EP2.into(), 100);
        }
        mgr.merge_stop_times(Some(EP2), final_sample(EP2, 500, None));
        assert_eq!(mgr.stop_times.get(EP2), Some(&500));

        let mut mgr = playlist_mgr();
        {
            let mut stops = mgr.playlist_stops.lock().unwrap();
            stops.insert(EP1.into(), DONE);
            stops.insert(EP2.into(), 500);
        }
        mgr.merge_stop_times(Some(EP2), final_sample(EP2, 0, None));
        assert_eq!(mgr.stop_times.get(EP2), Some(&0));
    }

    /// A sample without identity (non-mpv backend) falls back to the
    /// primary episode; an unknown sampled title is ignored completely so
    /// it neither pollutes the session maps nor reaches `stop_times`
    /// (where it would sync as a duplicate of the primary).
    #[test]
    fn merge_unidentified_sample_falls_back_to_primary() {
        let mut mgr = playlist_mgr();
        mgr.merge_stop_times(
            Some(EP1),
            FinalPlaybackSample {
                title: None,
                stop_sec: Some(500),
                duration_sec: None,
                exit_entry: ExitEntry::Unknown,
            },
        );
        assert_eq!(mgr.stop_times.len(), 1);
        assert_eq!(mgr.stop_times.get(EP1), Some(&500));

        let mut mgr = playlist_mgr();
        mgr.merge_stop_times(
            Some(EP1),
            final_sample("External Video", 500, Some(900)),
        );
        assert_eq!(mgr.stop_times.len(), 1);
        assert_eq!(mgr.stop_times.get(EP1), Some(&500));
        assert!(!mgr.total_secs.contains_key("External Video"));
        assert!(
            !mgr.playlist_stops
                .lock()
                .unwrap()
                .contains_key("External Video")
        );
    }

    /// The final position is attributed by the sample's own identity,
    /// not by the completion loop's `active_title`: when the loop lags
    /// behind a switch, EP2's position must not land on EP1.
    #[test]
    fn merge_sample_identity_wins_over_lagging_active_title() {
        let mut mgr = playlist_mgr();
        mgr.playlist_stops.lock().unwrap().insert(EP1.into(), DONE);
        // active_title still EP1; the confirmed sample is EP2 @ 500.
        mgr.merge_stop_times(Some(EP1), final_sample(EP2, 500, None));

        assert_eq!(mgr.stop_times.get(EP1), Some(&DONE));
        assert_eq!(mgr.stop_times.get(EP2), Some(&500));
    }

    /// A sample left behind when the player moved on to an external video,
    /// started loading another entry, or switched to a different episode
    /// must not make that later episode count as active at exit: a below-
    /// threshold episode is skipped even though the last confirmed sample
    /// had its title (the completion loop and the sampler both saw the
    /// exit state outside that episode).
    #[test]
    fn merge_stale_sample_after_external_exit_not_active() {
        for exit_entry in [
            ExitEntry::OutsidePlaylist,
            ExitEntry::Loading,
            ExitEntry::Matched(EP1.to_owned()),
        ] {
            for active_title in [None, Some(EP2)] {
                let mut mgr = playlist_mgr();
                {
                    let mut stops = mgr.playlist_stops.lock().unwrap();
                    stops.insert(EP1.into(), DONE);
                    stops.insert(EP2.into(), 500);
                }
                let sample = FinalPlaybackSample {
                    exit_entry: exit_entry.clone(),
                    ..final_sample(EP2, 500, None)
                };
                mgr.merge_stop_times(active_title, sample);

                assert_eq!(mgr.stop_times.get(EP1), Some(&DONE));
                assert!(
                    !mgr.stop_times.contains_key(EP2),
                    "exit_entry={exit_entry:?}, active_title={active_title:?}"
                );
            }
        }
    }

    /// The sampled duration never overwrites the completion loop's
    /// per-episode duration: a wrong (shorter) duration would pull a
    /// `.strm` episode's completion threshold forward and mark it
    /// played early.
    #[test]
    fn merge_sample_duration_does_not_overwrite_episode_duration() {
        let mut mgr = playlist_mgr();
        mgr.playlist_stops.lock().unwrap().insert(EP1.into(), DONE);
        mgr.playlist_durations
            .lock()
            .unwrap()
            .insert(EP2.into(), 1420);
        mgr.merge_stop_times(Some(EP2), final_sample(EP2, 500, Some(900)));

        assert_eq!(mgr.total_secs.get(EP2), Some(&1420));
        assert_eq!(mgr.stop_times.get(EP2), Some(&500));
    }

    /// The sampled duration is recorded only under the sampled title,
    /// never copied onto the primary title as an alias.
    #[test]
    fn merge_sample_duration_not_copied_to_primary() {
        let mut mgr = playlist_mgr();
        mgr.merge_stop_times(Some(EP2), final_sample(EP2, 500, Some(1420)));

        assert_eq!(mgr.total_secs.get(EP2), Some(&1420));
        assert!(!mgr.total_secs.contains_key(EP1));
    }

    /// With no captured playlist data, a final position merged under the
    /// active (playlist) title must not also be written under the
    /// primary title when the two differ (`.strm` versions).
    #[test]
    fn merge_final_stop_strm_title_not_double_written() {
        let mut data = dummy_data("Show S01E54.strm", 0);
        data.item_id = "item-Show S01E54.mp4".into();
        let mut mgr = make_mgr(data);
        mgr.register_playlist(
            "Show S01E54.mp4".into(),
            dummy_data("Show S01E54.mp4", 0),
        );
        mgr.merge_stop_times(
            Some("Show S01E54.mp4"),
            final_sample("Show S01E54.mp4", 1050, None),
        );

        assert_eq!(mgr.stop_times.len(), 1);
        assert_eq!(mgr.stop_times.get("Show S01E54.mp4"), Some(&1050));
    }

    #[tokio::test]
    async fn mpv_stop_sec_and_duration_captures_live_duration() {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let (r, w) = tokio::io::split(client_io);
        let client = MpvClient::from_halves(Box::new(r), Box::new(w), None);

        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let polls_srv = polls.clone();
        let dur_queries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let dur_queries_srv = dur_queries.clone();

        let server = spawn_mock_mpv(server_io, move |cmd| {
            let prop = cmd.get(1).and_then(|v| v.as_str()).unwrap_or("");
            match prop {
                "time-pos" => {
                    let n = polls_srv.fetch_add(1, Ordering::Relaxed);
                    match n {
                        0 => Some(serde_json::json!(12.4)),
                        1 => Some(serde_json::json!(15.8)),
                        // Returning None stops the mock server and closes IPC.
                        _ => None,
                    }
                }
                "duration" => {
                    dur_queries_srv.fetch_add(1, Ordering::Relaxed);
                    Some(serde_json::json!(1420.5))
                }
                _ => Some(serde_json::Value::Null),
            }
        });

        let (stop, dur) = mpv_stop_sec_and_duration(&client).await;
        let _ = server.await;

        assert_eq!(stop, Some(15));
        assert_eq!(dur, Some(1420));
        // Duration is probed once and cached while live.
        assert_eq!(dur_queries.load(Ordering::Relaxed), 1);
    }

    /// The final sample's identity is confirmed across the sample: a
    /// switch mid-sample discards it (the new episode's position is
    /// never attributed to the old one), the next confirmed sample
    /// carries the new entry's own duration, and disconnecting during
    /// the confirmation keeps the previous confirmed sample.
    #[tokio::test]
    async fn mpv_final_sample_discards_switch_mid_sample() {
        struct Case {
            positions: Vec<i64>,
            time_poss: Vec<f64>,
            durations: Vec<f64>,
            expected: FinalPlaybackSample,
        }
        let cases = vec![
            Case {
                // EP1 confirmed, switch during EP1 sample, EP2 confirmed.
                positions: vec![0, 0, 0, 1, 1, 1],
                time_poss: vec![100.0, 5.0, 7.0],
                durations: vec![900.0, 1420.0],
                expected: final_sample(EP2, 7, Some(1420)),
            },
            Case {
                // EP1 confirmed, then disconnect while confirming the
                // switched sample: EP2's 5s must not land on EP1.
                positions: vec![0, 0, 0],
                time_poss: vec![100.0, 5.0],
                durations: vec![900.0],
                expected: final_sample(EP1, 100, Some(900)),
            },
        ];

        for Case {
            positions,
            time_poss,
            durations,
            expected,
        } in cases
        {
            let (client_io, server_io) = tokio::io::duplex(4096);
            let (r, w) = tokio::io::split(client_io);
            let client = MpvClient::from_halves(Box::new(r), Box::new(w), None);

            let pos_i = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let time_i = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let dur_i = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let (pos_s, time_s, dur_s) =
                (pos_i.clone(), time_i.clone(), dur_i.clone());
            let server = spawn_mock_mpv(server_io, move |cmd| {
                let prop = cmd.get(1).and_then(|v| v.as_str()).unwrap_or("");
                match prop {
                    "playlist-pos" => {
                        let n = pos_s.fetch_add(1, Ordering::Relaxed);
                        // Exhausted script closes the IPC (disconnect).
                        positions.get(n).map(|p| serde_json::json!(p))
                    }
                    "playlist/0/title" => Some(serde_json::json!(EP1)),
                    "playlist/1/title" => Some(serde_json::json!(EP2)),
                    "time-pos" => {
                        let n = time_s.fetch_add(1, Ordering::Relaxed);
                        time_poss.get(n).map(|p| serde_json::json!(p))
                    }
                    "duration" => {
                        let n = dur_s.fetch_add(1, Ordering::Relaxed);
                        durations.get(n).map(|d| serde_json::json!(d))
                    }
                    _ => Some(serde_json::Value::Null),
                }
            });

            let mgr = playlist_mgr();
            let sample = mpv_final_sample(
                &client,
                &mgr.playlist,
                &mgr.data,
                &mgr.resolved_urls,
            )
            .await;
            let _ = server.await;
            assert_eq!(sample, expected);
        }
    }

    /// Single-episode playback has no identity fast path: switching mpv
    /// to a video outside the session must not attribute its position
    /// to the primary episode; the last confirmed primary sample
    /// stands.
    #[tokio::test]
    async fn mpv_final_sample_single_episode_external_video_not_attributed() {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let (r, w) = tokio::io::split(client_io);
        let client = MpvClient::from_halves(Box::new(r), Box::new(w), None);

        let pos_i = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let time_i = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (pos_s, time_s) = (pos_i.clone(), time_i.clone());
        // EP1 confirmed @100, then an external entry @3000, then exit.
        let positions = [0, 0, 1];
        let time_poss = [100.0, 3000.0];
        let server = spawn_mock_mpv(server_io, move |cmd| {
            let prop = cmd.get(1).and_then(|v| v.as_str()).unwrap_or("");
            match prop {
                "playlist-pos" => {
                    let n = pos_s.fetch_add(1, Ordering::Relaxed);
                    positions.get(n).map(|p| serde_json::json!(p))
                }
                "playlist/0/title" => Some(serde_json::json!(EP1)),
                "playlist/1/title" => Some(serde_json::json!("External")),
                "playlist/1/filename" => {
                    Some(serde_json::json!("external.mkv"))
                }
                "time-pos" => {
                    let n = time_s.fetch_add(1, Ordering::Relaxed);
                    time_poss.get(n).map(|p| serde_json::json!(p))
                }
                "duration" => Some(serde_json::json!(900.0)),
                _ => Some(serde_json::Value::Null),
            }
        });

        let mut mgr = make_mgr(dummy_data(EP1, 0));
        mgr.register_playlist(EP1.into(), dummy_data(EP1, 0));
        let sample = mpv_final_sample(
            &client,
            &mgr.playlist,
            &mgr.data,
            &mgr.resolved_urls,
        )
        .await;
        let _ = server.await;
        assert_eq!(
            sample,
            FinalPlaybackSample {
                exit_entry: ExitEntry::OutsidePlaylist,
                ..final_sample(EP1, 100, Some(900))
            }
        );
    }

    #[tokio::test]
    async fn write_progress_reports_short_delta_exact_position()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let http = HttpClient::new()?;

        // Case 1: started from 0s and closed after 1s -> sends exact 1s Stopped
        // without leaving a dangling realtime session or sending a second Start.
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .and(body_partial_json(serde_json::json!({
                "ItemId": "item-EP1",
                "PositionTicks": 10_000_000_i64,
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 0);
        data.netloc = host;

        let mut mgr = PlayerManager::new(PlayerHandle::Stub, data.clone());
        mgr.realtime_started.store(true, Ordering::Release);
        if let Ok(mut state) = mgr.realtime_session.lock() {
            state.open_session("EP1".into(), &data);
        }
        mgr.stop_times.insert("EP1".into(), 1);
        mgr.write_progress(&http).await;

        // Case 2: resumed from 258s and closed at 266s (+8s) -> reports exact
        // 266s (default resume_rewind_sec = 0) and does not discard < 20s delta.
        let mock_server2 = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&mock_server2)
            .await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .and(body_partial_json(serde_json::json!({
                "ItemId": "item-EP1",
                "PositionTicks": 2_660_000_000_i64,
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server2)
            .await;

        let host2 = mock_server2.uri().trim_start_matches("http://").to_owned();
        let mut data2 = dummy_data("EP1", 258);
        data2.netloc = host2;

        let mut mgr2 = PlayerManager::new(PlayerHandle::Stub, data2.clone());
        mgr2.realtime_started.store(true, Ordering::Release);
        if let Ok(mut state) = mgr2.realtime_session.lock() {
            state.open_session("EP1".into(), &data2);
        }
        mgr2.stop_times.insert("EP1".into(), 266);
        mgr2.write_progress(&http).await;

        Ok(())
    }

    #[tokio::test]
    async fn write_progress_closes_open_realtime_session_when_stop_times_empty()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .and(body_partial_json(serde_json::json!({
                "ItemId": "item-EP1",
                "PositionTicks": 0,
                "EventName": "stopped",
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 0);
        data.netloc = host;

        let mgr = PlayerManager::new(PlayerHandle::Stub, data.clone());
        mgr.realtime_started.store(true, Ordering::Release);
        if let Ok(mut state) = mgr.realtime_session.lock() {
            state.open_session("EP1".into(), &data);
        }

        let http = HttpClient::new()?;
        mgr.write_progress(&http).await;
        Ok(())
    }

    #[tokio::test]
    async fn write_progress_closes_dangling_at_latest_heartbeat_position()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .and(body_partial_json(serde_json::json!({
                "ItemId": "item-EP1",
                "PositionTicks": 2_500_000_000_i64,
                "EventName": "stopped",
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 100);
        data.netloc = host;

        let mgr = PlayerManager::new(PlayerHandle::Stub, data.clone());
        mgr.realtime_started.store(true, Ordering::Release);
        if let Ok(mut state) = mgr.realtime_session.lock() {
            state.open_session("EP1".into(), &data);
            // A successful heartbeat advances the fallback position.
            assert_eq!(state.settle_playing_report(&data, 250, true), None);
        }

        // No collected stop_times: the dangling close must use the latest
        // reported heartbeat position (250s), not start_sec (100s).
        let http = HttpClient::new()?;
        mgr.write_progress(&http).await;

        let mut state = mgr
            .realtime_session
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        assert_eq!(state.phase, FinalizationPhase::Finalized);
        assert!(state.open_sessions.is_empty());
        // The heartbeat close position is only a fallback, not an
        // authoritative settled write: a report already in flight that
        // finishes later is re-closed at its own (newer) position so the
        // stale fallback cannot move the resume point backwards.
        assert!(!state.final_positions.contains_key(&session_key(&data)));
        assert_eq!(state.settle_playing_report(&data, 400, true), Some(400));
        Ok(())
    }

    /// A `Playing` response that arrives while `write_progress` is
    /// finalizing (its final `Stopped` request is already out but not yet
    /// acknowledged) must be reconciled with a corrective `End` at the
    /// settled final position once the final writes complete.
    #[tokio::test]
    async fn write_progress_reconciles_inflight_playing_after_final_write()
    -> Result<(), Box<dyn std::error::Error>> {
        run_inflight_playing_scenario(204).await
    }

    /// Same scenario with the in-flight `Playing` failing: an error does
    /// not prove the server never processed it, so the corrective `End`
    /// must still be sent at the settled final position.
    #[tokio::test]
    async fn write_progress_reconciles_failed_inflight_playing()
    -> Result<(), Box<dyn std::error::Error>> {
        run_inflight_playing_scenario(500).await
    }

    async fn run_inflight_playing_scenario(
        progress_status: u16,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc};

        async fn read_request(
            stream: &mut tokio::net::TcpStream,
        ) -> Option<(String, String)> {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let n = stream.read(&mut chunk).await.ok()?;
                if n == 0 {
                    return None;
                }
                buf.extend_from_slice(chunk.get(..n).unwrap_or(&[]));
                let Some(head_end) =
                    buf.windows(4).position(|w| w == b"\r\n\r\n")
                else {
                    continue;
                };
                let head =
                    String::from_utf8_lossy(buf.get(..head_end).unwrap_or(&[]));
                let path = head
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_owned();
                let content_len = head
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                let body_start = head_end + 4;
                while buf.len() < body_start + content_len {
                    let n = stream.read(&mut chunk).await.ok()?;
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(chunk.get(..n).unwrap_or(&[]));
                }
                let body_end = (body_start + content_len).min(buf.len());
                let body = String::from_utf8_lossy(
                    buf.get(body_start..body_end).unwrap_or(&[]),
                )
                .into_owned();
                return Some((path, body));
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let (playing_seen_tx, mut playing_seen_rx) = mpsc::unbounded_channel();
        let (stopped_seen_tx, mut stopped_seen_rx) = mpsc::unbounded_channel();
        let release_playing = Arc::new(Notify::new());
        let release_stopped = Arc::new(Notify::new());
        let events = Arc::new(AsyncMutex::new(Vec::<(String, String)>::new()));
        let stopped_count = Arc::new(AtomicUsize::new(0));

        let server_events = events.clone();
        let server_release_playing = release_playing.clone();
        let server_release_stopped = release_stopped.clone();
        let server = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let playing_tx = playing_seen_tx.clone();
                let stopped_tx = stopped_seen_tx.clone();
                let release_playing = server_release_playing.clone();
                let release_stopped = server_release_stopped.clone();
                let events = server_events.clone();
                let stopped_count = stopped_count.clone();
                tokio::spawn(async move {
                    let Some((path, body)) = read_request(&mut socket).await
                    else {
                        return;
                    };
                    // Request targets carry the token query string;
                    // match on the path component only.
                    let path = path.split('?').next().unwrap_or("");
                    let mut status = 204;
                    if path.ends_with("/Sessions/Playing/Progress") {
                        status = progress_status;
                        events
                            .lock()
                            .await
                            .push(("progress-request".into(), body));
                        let _ = playing_tx.send(());
                        release_playing.notified().await;
                        events
                            .lock()
                            .await
                            .push(("progress-released".into(), String::new()));
                    } else if path.ends_with("/Sessions/Playing/Stopped") {
                        let first = stopped_count
                            .fetch_add(1, AtomicOrdering::SeqCst)
                            == 0;
                        if first {
                            events
                                .lock()
                                .await
                                .push(("stopped-request".into(), body));
                            let _ = stopped_tx.send(());
                            release_stopped.notified().await;
                            events.lock().await.push((
                                "stopped-released".into(),
                                String::new(),
                            ));
                        } else {
                            events
                                .lock()
                                .await
                                .push(("correction-request".into(), body));
                        }
                    }
                    let response = format!(
                        "HTTP/1.1 {status} X\r\n\
                         Content-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });

        let mut data = dummy_data("EP1", 0);
        data.netloc = addr.to_string();
        data.resume_rewind_sec = 5;
        let mut mgr = PlayerManager::new(PlayerHandle::Stub, data.clone());
        mgr.realtime_started.store(true, Ordering::Release);
        if let Ok(mut state) = mgr.realtime_session.lock() {
            state.open_session("EP1".into(), &data);
        }
        mgr.stop_times.insert("EP1".into(), 266);

        let http = HttpClient::new()?;
        let session = mgr.realtime_session.clone();
        let playing_http = http.clone();
        let playing_ep = data.clone();
        let playing_task = tokio::spawn(async move {
            send_playing_report(
                &playing_http,
                &playing_ep,
                400,
                false,
                &session,
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(5), playing_seen_rx.recv())
            .await?
            .expect("progress request reached the server");

        let writer_http = http.clone();
        let writer = tokio::spawn(async move {
            mgr.write_progress(&writer_http).await;
        });
        tokio::time::timeout(Duration::from_secs(5), stopped_seen_rx.recv())
            .await?
            .expect("final Stopped request reached the server");

        // The final write is still in flight (phase is Finalizing): let
        // the older Playing response settle and queue its correction.
        release_playing.notify_one();
        let outcome = playing_task.await?;
        assert!(matches!(outcome, PlayingReport::Finalized));

        release_stopped.notify_one();
        writer.await?;
        server.abort();

        let events = events.lock().await.clone();
        let labels: Vec<&str> =
            events.iter().map(|(label, _)| label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "progress-request",
                "stopped-request",
                "progress-released",
                "stopped-released",
                "correction-request",
            ]
        );
        let position_ticks = |body: &str| {
            serde_json::from_str::<serde_json::Value>(body)
                .ok()
                .and_then(|v| v.get("PositionTicks")?.as_i64())
        };
        let final_ticks = events
            .get(1)
            .and_then(|e| position_ticks(&e.1))
            .expect("final write position");
        let correction_ticks = events
            .get(4)
            .and_then(|e| position_ticks(&e.1))
            .expect("correction position");
        assert_eq!(final_ticks, 261_i64 * 10_000_000);
        assert_eq!(correction_ticks, 261_i64 * 10_000_000);
        Ok(())
    }

    #[tokio::test]
    async fn write_progress_strm_probe_failure_uses_known_stop_position()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/emby/Items/item-EP1/PlaybackInfo"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .and(body_partial_json(serde_json::json!({
                "ItemId": "item-EP1",
                "PositionTicks": 2_000_000_000_i64,
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 100);
        data.netloc = host;
        data.total_sec = 86_400; // missing runtime sentinel

        let mut mgr = PlayerManager::new(PlayerHandle::Stub, data.clone());
        mgr.realtime_started.store(true, Ordering::Release);
        if let Ok(mut state) = mgr.realtime_session.lock() {
            state.open_session("EP1".into(), &data);
        }
        mgr.stop_times.insert("EP1".into(), 200);

        let http = HttpClient::new()?;
        mgr.write_progress(&http).await;

        let state = mgr
            .realtime_session
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        assert_eq!(state.final_positions.get(&session_key(&data)), Some(&200));
        Ok(())
    }

    #[tokio::test]
    async fn write_progress_records_effective_stop_for_inflight_start_race()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .and(body_partial_json(serde_json::json!({
                "ItemId": "item-EP1",
                "PositionTicks": 2_610_000_000_i64,
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 0);
        data.netloc = host;
        data.resume_rewind_sec = 5;

        let mut mgr = PlayerManager::new(PlayerHandle::Stub, data.clone());
        mgr.stop_times.insert("EP1".into(), 266);

        let http = HttpClient::new()?;
        mgr.write_progress(&http).await;

        let state = mgr
            .realtime_session
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        assert_eq!(state.phase, FinalizationPhase::Finalized);
        assert_eq!(
            state
                .final_positions
                .get(&(data.item_id.clone(), data.play_session_id.clone())),
            Some(&261)
        );
        Ok(())
    }

    #[tokio::test]
    async fn write_progress_failed_write_retries_close_at_intended_position()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // Both the final write and the dangling-session retry fail; the
        // retry must still be attempted, at the intended (rewound)
        // position, not skipped and not at `start_sec`.
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .and(body_partial_json(serde_json::json!({
                "ItemId": "item-EP1",
                "PositionTicks": 2_610_000_000_i64,
            })))
            .respond_with(ResponseTemplate::new(500))
            .expect(2)
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 0);
        data.netloc = host;
        data.resume_rewind_sec = 5;

        let mut mgr = PlayerManager::new(PlayerHandle::Stub, data.clone());
        mgr.realtime_started.store(true, Ordering::Release);
        if let Ok(mut state) = mgr.realtime_session.lock() {
            state.open_session("EP1".into(), &data);
        }
        mgr.stop_times.insert("EP1".into(), 266);

        let http = HttpClient::new()?;
        mgr.write_progress(&http).await;
        Ok(())
    }

    #[tokio::test]
    async fn finish_realtime_episode_applies_resume_rewind()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .and(body_partial_json(serde_json::json!({
                "ItemId": "item-EP1",
                "PositionTicks": 2_610_000_000_i64,
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 0);
        data.netloc = host;
        data.resume_rewind_sec = 5;

        let mut initial = RealtimeSessionState::default();
        initial.open_session("EP1".into(), &data);
        let realtime_session = Mutex::new(initial);
        let stops = Mutex::new(HashMap::from([("EP1".to_owned(), 266)]));
        let completed_eps = Mutex::new(HashMap::new());
        let http = HttpClient::new()?;
        finish_realtime_episode(
            &http,
            &data,
            Some("EP1"),
            200,
            None,
            &stops,
            &completed_eps,
            &realtime_session,
        )
        .await;

        let state = realtime_session.lock().unwrap_or_else(|p| p.into_inner());
        assert!(state.open_sessions.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn finish_realtime_episode_skips_when_finalization_settled_it()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 0);
        data.netloc = host;
        data.resume_rewind_sec = 5;

        let realtime_session = Mutex::new(RealtimeSessionState {
            final_positions: HashMap::from([(
                (data.item_id.clone(), data.play_session_id.clone()),
                261,
            )]),
            phase: FinalizationPhase::Finalized,
            ..RealtimeSessionState::default()
        });
        let stops = Mutex::new(HashMap::from([("EP1".to_owned(), 266)]));
        let completed_eps = Mutex::new(HashMap::new());
        let http = HttpClient::new()?;
        finish_realtime_episode(
            &http,
            &data,
            Some("EP1"),
            266,
            None,
            &stops,
            &completed_eps,
            &realtime_session,
        )
        .await;
        Ok(())
    }

    /// Finalization settling the position must not suppress the played
    /// mark when `write_progress`'s own mark failed (or was never
    /// attempted): the `End` is skipped, the mark is retried once, and
    /// its success is recorded.
    #[tokio::test]
    async fn finish_realtime_episode_retries_mark_after_finalization()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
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

        let realtime_session = Mutex::new(RealtimeSessionState {
            final_positions: HashMap::from([(
                (data.item_id.clone(), data.play_session_id.clone()),
                3500,
            )]),
            phase: FinalizationPhase::Finalized,
            ..RealtimeSessionState::default()
        });
        let stops = Mutex::new(HashMap::from([("EP1".to_owned(), 3500)]));
        let completed_eps = Mutex::new(HashMap::new());
        let http = HttpClient::new()?;
        finish_realtime_episode(
            &http,
            &data,
            Some("EP1"),
            3500,
            None,
            &stops,
            &completed_eps,
            &realtime_session,
        )
        .await;

        let state = realtime_session.lock().unwrap();
        assert!(state.played_mark_done(&data));
        Ok(())
    }

    /// When the mark already succeeded, finalization does suppress the
    /// duplicate: neither `End` nor PlayedItems is sent again.
    #[tokio::test]
    async fn finish_realtime_episode_skips_mark_already_done()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/emby/Users/user/PlayedItems/item-EP1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 0);
        data.netloc = host;

        let mut initial = RealtimeSessionState {
            final_positions: HashMap::from([(
                (data.item_id.clone(), data.play_session_id.clone()),
                3500,
            )]),
            phase: FinalizationPhase::Finalized,
            ..RealtimeSessionState::default()
        };
        initial.record_played_mark(&data);
        let realtime_session = Mutex::new(initial);
        let stops = Mutex::new(HashMap::from([("EP1".to_owned(), 3500)]));
        let completed_eps = Mutex::new(HashMap::new());
        let http = HttpClient::new()?;
        finish_realtime_episode(
            &http,
            &data,
            Some("EP1"),
            3500,
            None,
            &stops,
            &completed_eps,
            &realtime_session,
        )
        .await;
        Ok(())
    }

    #[tokio::test]
    async fn finish_realtime_episode_failure_keeps_session_for_cleanup()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 0);
        data.netloc = host;

        let mut initial = RealtimeSessionState::default();
        initial.open_session("EP1".into(), &data);
        let realtime_session = Mutex::new(initial);
        let stops = Mutex::new(HashMap::from([("EP1".to_owned(), 266)]));
        let completed_eps = Mutex::new(HashMap::new());
        let http = HttpClient::new()?;
        finish_realtime_episode(
            &http,
            &data,
            Some("EP1"),
            266,
            None,
            &stops,
            &completed_eps,
            &realtime_session,
        )
        .await;

        let state = realtime_session.lock().unwrap_or_else(|p| p.into_inner());
        let session = state
            .open_sessions
            .get(&session_key(&data))
            .expect("failed End keeps the session tracked");
        assert_eq!(session.key, "EP1");
        assert_eq!(session.close_sec, 266);
        Ok(())
    }

    #[test]
    fn realtime_end_state_machine_claims_and_corrects() {
        let ep = dummy_data("EP1", 0);
        let other = dummy_data("EP2", 0);
        let mut state = RealtimeSessionState::default();
        state.open_session("EP2".into(), &other);

        // A different open episode is never claimed or cleared.
        let claimed = state.begin_realtime_end(&ep).expect("send end");
        assert!(claimed.is_none());
        assert_eq!(state.open_sessions.len(), 1);

        // The exact open episode is claimed while its End is in flight;
        // the unrelated session stays tracked.
        state.open_session("EP1".into(), &ep);
        let claimed = state.begin_realtime_end(&ep).expect("send end");
        assert!(claimed.is_some());
        assert_eq!(state.open_sessions.len(), 1);
        assert!(!state.open_sessions.contains_key(&session_key(&ep)));

        // Failure before finalization restores the claimed session with
        // the attempted End position as its fallback close position.
        assert_eq!(state.settle_realtime_end(&ep, claimed, 200, false), None);
        assert_eq!(state.open_sessions.len(), 2);
        let restored = state
            .open_sessions
            .get(&session_key(&ep))
            .expect("failed End restores the session");
        assert_eq!(restored.close_sec, 200);

        // Re-claim for the finalization scenarios below.
        assert!(state.begin_realtime_end(&ep).expect("send end").is_some());
        assert_eq!(state.open_sessions.len(), 1);

        // Finalization settled a different position mid-flight: correct it.
        state.phase = FinalizationPhase::Finalized;
        state.final_positions.insert(session_key(&ep), 261);
        assert_eq!(state.settle_realtime_end(&ep, None, 200, true), Some(261));
        // Same position already sent successfully: nothing to correct.
        assert_eq!(state.settle_realtime_end(&ep, None, 261, true), None);
        // Failed End after finalization: re-send is the retry.
        assert_eq!(state.settle_realtime_end(&ep, None, 261, false), Some(261));
        // Once settled by finalization, a new End is skipped entirely.
        assert!(state.begin_realtime_end(&ep).is_none());
    }

    #[test]
    fn realtime_end_failure_without_settled_position_retries_at_end() {
        let ep = dummy_data("EP1", 0);
        let mut state = RealtimeSessionState {
            phase: FinalizationPhase::Finalized,
            ..RealtimeSessionState::default()
        };
        // No settled position exists for this episode (e.g. a middle
        // episode left under the completion threshold): a failed End is
        // retried once at the switch-time position.
        assert_eq!(state.settle_realtime_end(&ep, None, 200, false), Some(200));
        // A successful End already closed the session; nothing to retry.
        assert_eq!(state.settle_realtime_end(&ep, None, 200, true), None);
    }

    #[test]
    fn playing_reports_track_position_and_reclose_after_finalization() {
        let ep = dummy_data("EP1", 100);
        let other = dummy_data("EP2", 0);
        let mut state = RealtimeSessionState::default();
        assert!(state.accepts_new_report());
        state.open_session("EP1".into(), &ep);
        assert_eq!(
            state
                .open_sessions
                .get(&session_key(&ep))
                .map(|s| s.close_sec),
            Some(100)
        );

        // A successful report advances the fallback close position;
        // a failed report leaves it untouched.
        assert_eq!(state.settle_playing_report(&ep, 260, true), None);
        assert_eq!(
            state
                .open_sessions
                .get(&session_key(&ep))
                .map(|s| s.close_sec),
            Some(260)
        );
        assert_eq!(state.settle_playing_report(&ep, 10, false), None);
        assert_eq!(
            state
                .open_sessions
                .get(&session_key(&ep))
                .map(|s| s.close_sec),
            Some(260)
        );

        // Once finalized, reports are suppressed. A report already in
        // flight is re-closed at the settled final write position when
        // one exists; without an authoritative write it is re-closed at
        // its own position, never the stale fallback close position. A
        // failed report is re-closed the same way: an error or timeout
        // does not prove the server never processed it, so it may still
        // have landed after the final `Stopped`.
        state.phase = FinalizationPhase::Finalized;
        assert!(!state.accepts_new_report());
        assert_eq!(state.settle_playing_report(&ep, 400, true), Some(400));
        assert_eq!(state.settle_playing_report(&ep, 200, false), Some(200));
        state.final_positions.insert(session_key(&ep), 261);
        assert_eq!(state.settle_playing_report(&ep, 200, true), Some(261));
        assert_eq!(state.settle_playing_report(&ep, 200, false), Some(261));
        // Without a settled or open session, the late report's own
        // position is used; negative samples clamp to zero.
        assert_eq!(state.settle_playing_report(&other, 90, true), Some(90));
        assert_eq!(state.settle_playing_report(&other, -5, true), Some(0));
    }

    /// Without an authoritative settled write, a late episode-switch
    /// `End` must still be sent at its own position instead of being
    /// suppressed by the open session's fallback close position.
    #[test]
    fn late_switch_end_not_suppressed_by_fallback_close() {
        let ep = dummy_data("EP1", 100);
        let mut state = RealtimeSessionState::default();
        state.open_session("EP1".into(), &ep);
        state.phase = FinalizationPhase::Finalized;

        let claimed = state
            .begin_realtime_end(&ep)
            .expect("late switch End must not be skipped");
        let session = claimed.expect("open session is claimed for the End");
        assert_eq!(session.close_sec, 100);
        assert!(state.open_sessions.is_empty());
        // Successful late End at the accurate switch position needs no
        // corrective re-close.
        assert_eq!(
            state.settle_realtime_end(&ep, Some(session), 500, true),
            None
        );

        // An authoritative final write still suppresses the late End.
        state.final_positions.insert(session_key(&ep), 350);
        assert!(state.begin_realtime_end(&ep).is_none());
    }

    /// In-flight `Playing`/`Start` settlements during finalization are
    /// queued until the final positions are installed, then resolved
    /// once into corrective `End`s.
    #[test]
    fn finalizing_queues_inflight_playing_and_start_corrections() {
        let ep = dummy_data("EP1", 100);
        let other = dummy_data("EP2", 200);
        let mut state = RealtimeSessionState::default();
        state.open_session("EP1".into(), &ep);
        state.phase = FinalizationPhase::Finalizing;
        assert!(!state.accepts_new_report());

        // A successful in-flight Playing does not advance the open
        // session while finalization owns the final position.
        assert_eq!(state.settle_playing_report(&ep, 400, true), None);
        assert_eq!(
            state
                .open_sessions
                .get(&session_key(&ep))
                .map(|s| s.close_sec),
            Some(100)
        );

        // A Start that succeeded while finalizing is closed after the
        // final writes instead of racing them, at the Start's actual
        // position when no authoritative final position exists.
        assert!(matches!(
            state.settle_start_report("EP2".into(), &other, None, true),
            StartReport::Finalized(None)
        ));
        assert!(!state.open_sessions.contains_key(&session_key(&other)));

        // An authoritative final position wins over the Start position.
        let settled = dummy_data("EP3", 300);
        assert!(matches!(
            state.settle_start_report("EP3".into(), &settled, Some(320), true),
            StartReport::Finalized(None)
        ));

        state.final_positions.insert(session_key(&ep), 261);
        state.final_positions.insert(session_key(&settled), 350);
        assert_eq!(
            state.take_pending_corrections(),
            vec![(ep.clone(), 261), (other.clone(), 200), (settled, 350),]
        );

        // Without an authoritative position, a late Playing uses its own
        // position and a late Start prefers its reported position over
        // `start_sec`.
        let mut fallback = RealtimeSessionState {
            phase: FinalizationPhase::Finalizing,
            ..RealtimeSessionState::default()
        };
        assert_eq!(fallback.settle_playing_report(&other, 215, true), None);
        assert!(matches!(
            fallback.settle_start_report("EP2".into(), &other, Some(220), true),
            StartReport::Finalized(None)
        ));
        assert!(matches!(
            fallback.settle_start_report("EP2".into(), &other, None, true),
            StartReport::Finalized(None)
        ));
        assert_eq!(
            fallback.take_pending_corrections(),
            vec![
                (other.clone(), 215),
                (other.clone(), 220),
                (other.clone(), 200),
            ]
        );

        // A failed in-flight Playing queues the same correction: an
        // error or timeout does not prove the server never processed
        // it. The authoritative final position wins when one exists;
        // otherwise the report's own position is used.
        let mut failed = RealtimeSessionState {
            phase: FinalizationPhase::Finalizing,
            ..RealtimeSessionState::default()
        };
        assert_eq!(failed.settle_playing_report(&ep, 400, false), None);
        failed.final_positions.insert(session_key(&ep), 261);
        assert_eq!(failed.take_pending_corrections(), vec![(ep.clone(), 261)]);
        assert_eq!(failed.settle_playing_report(&other, 215, false), None);
        assert_eq!(
            failed.take_pending_corrections(),
            vec![(other.clone(), 215)]
        );

        // A failed in-flight Start queues the same close for the same
        // reason, with the same position precedence.
        assert!(matches!(
            failed.settle_start_report("EP1".into(), &ep, Some(220), false),
            StartReport::Finalized(None)
        ));
        assert_eq!(failed.take_pending_corrections(), vec![(ep.clone(), 261)]);
        assert!(matches!(
            failed.settle_start_report("EP2".into(), &other, Some(220), false),
            StartReport::Finalized(None)
        ));
        assert_eq!(
            failed.take_pending_corrections(),
            vec![(other.clone(), 220)]
        );
        assert!(matches!(
            failed.settle_start_report("EP2".into(), &other, None, false),
            StartReport::Finalized(None)
        ));
        assert_eq!(
            failed.take_pending_corrections(),
            vec![(other.clone(), 200)]
        );

        // While still active, a failed Start is unconfirmed but its
        // possibly-open session is tracked for the dangling-session
        // cleanup, at the sampled start position; a later successful
        // Playing advances its fallback close position. Without a sampled
        // position the fallback is `start_sec`.
        let mut active = RealtimeSessionState::default();
        assert!(matches!(
            active.settle_start_report("EP1".into(), &ep, Some(220), false),
            StartReport::Unconfirmed
        ));
        assert_eq!(
            active
                .open_sessions
                .get(&session_key(&ep))
                .map(|s| s.close_sec),
            Some(220)
        );
        assert_eq!(active.settle_playing_report(&ep, 300, true), None);
        assert_eq!(
            active
                .open_sessions
                .get(&session_key(&ep))
                .map(|s| s.close_sec),
            Some(300)
        );
        assert!(matches!(
            active.settle_start_report("EP2".into(), &other, None, false),
            StartReport::Unconfirmed
        ));
        assert_eq!(
            active
                .open_sessions
                .get(&session_key(&other))
                .map(|s| s.close_sec),
            Some(200)
        );
        assert!(active.pending_corrections.is_empty());

        // Once finalization finishes, settlements close immediately with
        // the same precedence. A negative sampled position clamps to zero.
        state.phase = FinalizationPhase::Finalized;
        assert_eq!(state.settle_playing_report(&ep, 400, true), Some(261));
        assert_eq!(state.settle_playing_report(&other, 90, true), Some(90));
        assert!(matches!(
            state.settle_start_report("EP1".into(), &ep, Some(220), true),
            StartReport::Finalized(Some(261))
        ));
        assert!(matches!(
            state.settle_start_report("EP2".into(), &other, Some(220), true),
            StartReport::Finalized(Some(220))
        ));
        assert!(matches!(
            state.settle_start_report("EP2".into(), &other, None, true),
            StartReport::Finalized(Some(200))
        ));
        assert!(matches!(
            state.settle_start_report("EP2".into(), &other, Some(-5), true),
            StartReport::Finalized(Some(0))
        ));
        // Failed Starts close immediately too, with the same precedence.
        assert!(matches!(
            state.settle_start_report("EP1".into(), &ep, Some(220), false),
            StartReport::Finalized(Some(261))
        ));
        assert!(matches!(
            state.settle_start_report("EP2".into(), &other, Some(220), false),
            StartReport::Finalized(Some(220))
        ));
        assert!(matches!(
            state.settle_start_report("EP2".into(), &other, None, false),
            StartReport::Finalized(Some(200))
        ));
    }

    /// A new switch-time `End` is skipped while finalizing; an `End`
    /// already in flight is queued for correction/retry after the final
    /// writes and dangling closes.
    #[test]
    fn finalizing_skips_new_end_and_queues_inflight_end_corrections() {
        let ep = dummy_data("EP1", 100);
        let mut state = RealtimeSessionState::default();
        state.open_session("EP1".into(), &ep);
        let claimed = state.begin_realtime_end(&ep).expect("send end");
        assert!(claimed.is_some());

        state.phase = FinalizationPhase::Finalizing;
        assert!(state.begin_realtime_end(&ep).is_none());
        assert_eq!(state.settle_realtime_end(&ep, claimed, 500, true), None);
        state.final_positions.insert(session_key(&ep), 261);
        assert_eq!(state.take_pending_corrections(), vec![(ep.clone(), 261)]);

        // A successful in-flight End already at the settled position
        // needs no correction.
        state.final_positions.insert(session_key(&ep), 500);
        assert_eq!(state.settle_realtime_end(&ep, None, 500, true), None);
        assert!(state.take_pending_corrections().is_empty());

        // A failed in-flight End retries at the settled position, or at
        // the switch-time position when no settled write exists.
        assert_eq!(state.settle_realtime_end(&ep, None, 200, false), None);
        assert_eq!(state.take_pending_corrections(), vec![(ep.clone(), 500)]);

        let mut no_final = RealtimeSessionState {
            phase: FinalizationPhase::Finalizing,
            ..RealtimeSessionState::default()
        };
        assert_eq!(no_final.settle_realtime_end(&ep, None, 200, false), None);
        assert_eq!(no_final.take_pending_corrections(), vec![(ep, 200)]);
    }

    #[tokio::test]
    async fn playing_report_is_suppressed_after_finalization() {
        let ep = dummy_data("EP1", 0);
        let http = HttpClient::new().expect("client");
        let state = Mutex::new(RealtimeSessionState {
            phase: FinalizationPhase::Finalized,
            ..RealtimeSessionState::default()
        });
        let outcome = send_playing_report(&http, &ep, 42, false, &state).await;
        assert!(matches!(outcome, PlayingReport::Finalized));
    }

    /// A failed `Start` is settled in every phase, not dropped: while
    /// active its possibly-open session is tracked without setting
    /// `realtime_started`; if finalization begins while it is in flight
    /// its correction is queued; if finalization finishes first the
    /// corrective `End` is sent immediately at the settled position.
    /// Pins the loop-side `started = false` wiring.
    #[tokio::test]
    async fn failed_start_report_is_reconciled_in_every_phase()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let http = HttpClient::new()?;

        // Active: tracked as unconfirmed, loop continues.
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&mock_server)
            .await;
        let mut ep = dummy_data("EP1", 100);
        ep.netloc = mock_server.uri().trim_start_matches("http://").to_owned();
        let state = Mutex::new(RealtimeSessionState::default());
        let started = AtomicBool::new(false);
        let stop = send_start_report(
            &http,
            &ep,
            "EP1",
            Some(220),
            false,
            &state,
            &started,
        )
        .await;
        assert!(!stop);
        assert!(!started.load(Ordering::Acquire));
        {
            let state = state.lock().unwrap_or_else(|p| p.into_inner());
            assert_eq!(
                state
                    .open_sessions
                    .get(&session_key(&ep))
                    .map(|s| s.close_sec),
                Some(220)
            );
        }
        drop(mock_server);

        // Finalizing/finalized: the Start is sent while active and
        // finalization begins (or finishes) while its failure response is
        // still in flight. A Notify barrier holds the response until the
        // phase has been moved, so the interleaving is deterministic
        // instead of depending on a response delay outlasting the test
        // thread's scheduling.
        for phase in
            [FinalizationPhase::Finalizing, FinalizationPhase::Finalized]
        {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            use tokio::net::TcpListener;
            use tokio::sync::Notify;

            let listener = TcpListener::bind("127.0.0.1:0").await?;
            ep.netloc = listener.local_addr()?.to_string();
            let start_seen = Arc::new(Notify::new());
            let release_start = Arc::new(Notify::new());
            let events = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
            let server = {
                let start_seen = start_seen.clone();
                let release_start = release_start.clone();
                let events = events.clone();
                tokio::spawn(async move {
                    while let Ok((mut socket, _)) = listener.accept().await {
                        let start_seen = start_seen.clone();
                        let release_start = release_start.clone();
                        let events = events.clone();
                        tokio::spawn(async move {
                            let mut buf = Vec::new();
                            let mut chunk = [0u8; 1024];
                            let (path, body) = loop {
                                let Ok(n) = socket.read(&mut chunk).await
                                else {
                                    return;
                                };
                                if n == 0 {
                                    return;
                                }
                                buf.extend_from_slice(
                                    chunk.get(..n).unwrap_or(&[]),
                                );
                                let Some(head_end) = buf
                                    .windows(4)
                                    .position(|w| w == b"\r\n\r\n")
                                else {
                                    continue;
                                };
                                let head = String::from_utf8_lossy(
                                    buf.get(..head_end).unwrap_or(&[]),
                                );
                                let path = head
                                    .lines()
                                    .next()
                                    .and_then(|line| {
                                        line.split_whitespace().nth(1)
                                    })
                                    .unwrap_or("")
                                    .split('?')
                                    .next()
                                    .unwrap_or("")
                                    .to_owned();
                                let content_len = head
                                    .lines()
                                    .find_map(|line| {
                                        let (name, value) =
                                            line.split_once(':')?;
                                        name.trim()
                                            .eq_ignore_ascii_case(
                                                "content-length",
                                            )
                                            .then(|| {
                                                value
                                                    .trim()
                                                    .parse::<usize>()
                                                    .ok()
                                            })
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                if buf.len() < head_end + 4 + content_len {
                                    continue;
                                }
                                let body = String::from_utf8_lossy(
                                    buf.get(
                                        head_end + 4
                                            ..head_end + 4 + content_len,
                                    )
                                    .unwrap_or(&[]),
                                )
                                .into_owned();
                                break (path, body);
                            };
                            let is_start = path.ends_with("/Sessions/Playing");
                            if let Ok(mut events) = events.lock() {
                                events.push((path, body));
                            }
                            let status = if is_start {
                                start_seen.notify_one();
                                release_start.notified().await;
                                500
                            } else {
                                204
                            };
                            let response = format!(
                                "HTTP/1.1 {status} X\r\n\
                                 Content-Length: 0\r\n\
                                 Connection: close\r\n\r\n"
                            );
                            let _ = socket.write_all(response.as_bytes()).await;
                        });
                    }
                })
            };

            let state = Arc::new(Mutex::new(RealtimeSessionState::default()));
            let started = Arc::new(AtomicBool::new(false));
            let task = {
                let http = http.clone();
                let ep = ep.clone();
                let state = state.clone();
                let started = started.clone();
                tokio::spawn(async move {
                    send_start_report(
                        &http,
                        &ep,
                        "EP1",
                        Some(220),
                        false,
                        &state,
                        &started,
                    )
                    .await
                })
            };
            tokio::time::timeout(Duration::from_secs(5), start_seen.notified())
                .await?;
            {
                let mut state = state.lock().unwrap_or_else(|p| p.into_inner());
                state.phase = phase;
                state.final_positions.insert(session_key(&ep), 261);
            }
            release_start.notify_one();
            let stop = task.await?;
            server.abort();
            assert!(stop);
            assert!(!started.load(Ordering::Acquire));
            let mut state = state.lock().unwrap_or_else(|p| p.into_inner());
            assert!(state.open_sessions.is_empty());
            let events = events.lock().unwrap_or_else(|p| p.into_inner());
            if phase == FinalizationPhase::Finalizing {
                assert_eq!(
                    state.take_pending_corrections(),
                    vec![(ep.clone(), 261)]
                );
                assert_eq!(events.len(), 1);
            } else {
                assert!(state.pending_corrections.is_empty());
                assert_eq!(events.len(), 2);
                let correction = events.get(1).expect("correction request");
                assert!(correction.0.ends_with("/Sessions/Playing/Stopped"));
                let ticks =
                    serde_json::from_str::<serde_json::Value>(&correction.1)
                        .ok()
                        .and_then(|v| v.get("PositionTicks")?.as_i64());
                assert_eq!(ticks, Some(261_i64 * 10_000_000));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn write_progress_closes_all_tracked_sessions()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut ep1 = dummy_data("EP1", 0);
        ep1.netloc = host.clone();
        let mut ep2 = dummy_data("EP2", 200);
        ep2.netloc = host;

        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .and(body_partial_json(serde_json::json!({
                "ItemId": "item-EP1",
                "PositionTicks": 1_500_000_000_i64,
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .and(body_partial_json(serde_json::json!({
                "ItemId": "item-EP2",
                "PositionTicks": 2_000_000_000_i64,
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;

        // EP1's switch-time End failed at 150s, so its session stays
        // tracked with that fallback position; EP2 is still open from its
        // successful Start and falls back to `start_sec` (200s).
        let mut state = RealtimeSessionState::default();
        state.open_session("EP1".into(), &ep1);
        state.open_session("EP2".into(), &ep2);
        let claimed = state.begin_realtime_end(&ep1).expect("send end");
        assert_eq!(state.settle_realtime_end(&ep1, claimed, 150, false), None);

        let mgr = PlayerManager::new(PlayerHandle::Stub, ep1);
        {
            let mut guard = mgr
                .realtime_session
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            *guard = state;
        }

        let http = HttpClient::new()?;
        mgr.write_progress(&http).await;
        Ok(())
    }

    /// A successful final write under the same title but a different
    /// PlaySessionId must not count as closing an older dangling
    /// session: title is not server-session identity.
    #[tokio::test]
    async fn write_progress_same_title_other_session_still_closes_dangling()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        let host = mock_server.uri().trim_start_matches("http://").to_owned();

        // Final write for session-B at 500s, plus the dangling close for
        // session-A at its failed-End position (150s).
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .and(body_partial_json(serde_json::json!({
                "ItemId": "item-EP1",
                "PlaySessionId": "session-B",
                "PositionTicks": 5_000_000_000_i64,
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .and(body_partial_json(serde_json::json!({
                "ItemId": "item-EP1",
                "PlaySessionId": "session-A",
                "PositionTicks": 1_500_000_000_i64,
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;

        let mut ep_b = dummy_data("EP1", 0);
        ep_b.netloc = host.clone();
        ep_b.play_session_id = "session-B".into();
        let mut ep_a = ep_b.clone();
        ep_a.play_session_id = "session-A".into();

        let mut mgr = PlayerManager::new(PlayerHandle::Stub, ep_b.clone());
        mgr.register_playlist("EP1".into(), ep_b);
        mgr.realtime_started.store(true, Ordering::Release);
        {
            let mut state = mgr
                .realtime_session
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            state.open_session("EP1".into(), &ep_a);
            let claimed = state.begin_realtime_end(&ep_a).expect("send end");
            assert_eq!(
                state.settle_realtime_end(&ep_a, claimed, 150, false),
                None
            );
        }
        mgr.stop_times.insert("EP1".into(), 500);

        let http = HttpClient::new()?;
        mgr.write_progress(&http).await;
        Ok(())
    }

    /// The converse: a runtime probe rewriting `item_id` keeps the same
    /// PlaySessionId, so the successful final write does close the open
    /// session and no second `End` may overwrite it at `start_sec`.
    #[tokio::test]
    async fn write_progress_probed_item_id_same_session_not_double_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        let host = mock_server.uri().trim_start_matches("http://").to_owned();

        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .and(body_partial_json(serde_json::json!({
                "ItemId": "item-probed",
                "PositionTicks": 5_000_000_000_i64,
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;

        let mut ep_open = dummy_data("EP1", 200);
        ep_open.netloc = host.clone();
        let mut ep_write = ep_open.clone();
        ep_write.item_id = "item-probed".into();

        let mut mgr = PlayerManager::new(PlayerHandle::Stub, ep_write.clone());
        mgr.register_playlist("EP1".into(), ep_write);
        mgr.realtime_started.store(true, Ordering::Release);
        {
            let mut state = mgr
                .realtime_session
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            state.open_session("EP1".into(), &ep_open);
        }
        mgr.stop_times.insert("EP1".into(), 500);

        let http = HttpClient::new()?;
        mgr.write_progress(&http).await;

        // Exactly one request: the final write. A double-close would add
        // a second Stopped at `start_sec` under the pre-probe item id.
        let received = mock_server.received_requests().await.unwrap();
        assert_eq!(received.len(), 1);
        Ok(())
    }

    /// A runtime probe rewriting `item_id` must not split the internal session
    /// identity: the played mark is keyed by the pre-probe identity, so a late
    /// `finish_realtime_episode` recognizes it as already done and does not
    /// duplicate the PlayedItems request.
    #[tokio::test]
    async fn write_progress_probed_item_id_keeps_played_mark_identity()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/emby/Items/item-EP1/PlaybackInfo"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "MediaSources": [{
                        "Id": "src-probed",
                        "ItemId": "item-probed",
                        "RunTimeTicks": 3600 * 10_000_000_i64,
                    }]
                }),
            ))
            .expect(1)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .and(body_partial_json(serde_json::json!({
                "ItemId": "item-probed",
                "PositionTicks": 35_000_000_000_i64,
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/emby/Users/user/PlayedItems/item-probed"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/emby/Users/user/PlayedItems/item-EP1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .and(body_partial_json(serde_json::json!({
                "ItemId": "item-EP1",
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 0);
        data.netloc = host;
        data.total_sec = 86_400; // missing runtime sentinel

        let mut mgr = PlayerManager::new(PlayerHandle::Stub, data.clone());
        mgr.register_playlist("EP1".into(), data.clone());
        mgr.realtime_started.store(true, Ordering::Release);
        if let Ok(mut state) = mgr.realtime_session.lock() {
            state.open_session("EP1".into(), &data);
        }
        mgr.stop_times.insert("EP1".into(), 3500);

        let http = HttpClient::new()?;
        mgr.write_progress(&http).await;
        {
            let state = mgr
                .realtime_session
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            assert!(state.played_mark_done(&data));
        }

        // Late finish after finalization must see the mark as done.
        let mut completed = data.clone();
        completed.total_sec = 3600;
        let stops = Mutex::new(HashMap::from([("EP1".to_owned(), 3500)]));
        let completed_eps = Mutex::new(HashMap::new());
        finish_realtime_episode(
            &http,
            &completed,
            Some("EP1"),
            3500,
            None,
            &stops,
            &completed_eps,
            &mgr.realtime_session,
        )
        .await;

        Ok(())
    }

    /// `write_progress` records a played mark only when it succeeded, so
    /// finalization never suppresses a retry of a failed mark.
    #[tokio::test]
    async fn write_progress_records_only_successful_played_marks()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        for (mark_status, expect_recorded) in [(204, true), (500, false)] {
            let mock_server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/emby/Sessions/Playing/Stopped"))
                .respond_with(ResponseTemplate::new(204))
                .mount(&mock_server)
                .await;
            Mock::given(method("POST"))
                .and(path("/emby/Users/user/PlayedItems/item-EP1"))
                .respond_with(ResponseTemplate::new(mark_status))
                .expect(1)
                .mount(&mock_server)
                .await;

            let host =
                mock_server.uri().trim_start_matches("http://").to_owned();
            let mut data = dummy_data("EP1", 0);
            data.netloc = host;
            let mut mgr = PlayerManager::new(PlayerHandle::Stub, data.clone());
            mgr.realtime_started.store(true, Ordering::Release);
            mgr.stop_times.insert("EP1".into(), 3500); // past completion

            let http = HttpClient::new()?;
            mgr.write_progress(&http).await;

            let state = mgr
                .realtime_session
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            assert_eq!(
                state.played_mark_done(&data),
                expect_recorded,
                "mark_status={mark_status}"
            );
        }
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

    #[test]
    fn progress_report_suppression_only_applies_to_emby_like_servers() {
        assert!(progress_report_suppressed(true, Server::Emby));
        assert!(progress_report_suppressed(true, Server::Jellyfin));
        assert!(!progress_report_suppressed(true, Server::Plex));
        assert!(!progress_report_suppressed(false, Server::Emby));
    }

    #[tokio::test]
    async fn write_progress_dpr_incomplete_reports_final_position_once()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Progress"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .and(body_partial_json(serde_json::json!({
                "ItemId": "item-EP1",
                "PositionTicks": 1_800 * 10_000_000_i64,
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/emby/Users/user/PlayedItems/item-EP1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 0);
        data.netloc = host;

        let mut mgr = PlayerManager::new(PlayerHandle::Stub, data);
        mgr.disable_progress_report = true;
        mgr.stop_times.insert("EP1".into(), 1800);

        let http = HttpClient::new()?;
        mgr.write_progress(&http).await;
        Ok(())
    }

    #[tokio::test]
    async fn write_progress_dpr_completed_marks_played_without_heartbeat()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Progress"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/emby/Sessions/Playing/Stopped"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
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

        let mut mgr = PlayerManager::new(PlayerHandle::Stub, data);
        mgr.disable_progress_report = true;
        // 3500s / 3600s = 97% -> completed.
        mgr.stop_times.insert("EP1".into(), 3500);

        let http = HttpClient::new()?;
        mgr.write_progress(&http).await;
        Ok(())
    }

    #[tokio::test]
    async fn write_progress_dpr_leaves_plex_timeline_reporting_intact()
    -> Result<(), Box<dyn std::error::Error>> {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            // `HttpClient` percent-encodes ':' in request paths.
            .and(path("/%3A/timeline"))
            .and(query_param("ratingKey", "rk1"))
            .and(query_param("state", "stopped"))
            .and(query_param("time", "3500000"))
            .and(query_param("duration", "3600000"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&mock_server)
            .await;

        let host = mock_server.uri().trim_start_matches("http://").to_owned();
        let mut data = dummy_data("EP1", 0);
        data.server = Server::Plex;
        data.netloc = host;
        data.rating_key = Some("rk1".into());
        data.client_id = Some("cid".into());

        let mut mgr = PlayerManager::new(PlayerHandle::Stub, data);
        mgr.disable_progress_report = true;
        // 3500s / 3600s = 97% -> completed; Plex must still receive timeline.
        mgr.stop_times.insert("EP1".into(), 3500);

        let http = HttpClient::new()?;
        mgr.write_progress(&http).await;
        Ok(())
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

    fn sub_external(url: &str) -> Subtitle {
        Subtitle {
            external: Some(url.to_owned()),
            inner_index: None,
            none: false,
        }
    }

    fn sub_inner(idx: i64) -> Subtitle {
        Subtitle {
            external: None,
            inner_index: Some(idx),
            none: false,
        }
    }

    #[test]
    fn subtitle_form_classification() {
        assert_eq!(
            SubtitleForm::of(&sub_external("http://h/s.ass")),
            SubtitleForm::External("http://h/s.ass".to_owned())
        );
        assert_eq!(SubtitleForm::of(&sub_inner(2)), SubtitleForm::Inner(2));
        // Explicit no-subtitle wins over any leftover selection.
        assert_eq!(
            SubtitleForm::of(&Subtitle {
                external: Some("http://h/s.ass".to_owned()),
                inner_index: Some(1),
                none: true,
            }),
            SubtitleForm::None
        );
        assert_eq!(SubtitleForm::of(&Subtitle::default()), SubtitleForm::Auto);
        // Empty external URL is not a track; fall through to inner/auto.
        assert_eq!(
            SubtitleForm::of(&Subtitle {
                external: Some(String::new()),
                inner_index: Some(1),
                none: false,
            }),
            SubtitleForm::Inner(1)
        );
        // Log description never carries the token query string.
        assert_eq!(
            SubtitleForm::External(
                "http://h/Subtitles/2/Stream.ass?api_key=secret".to_owned()
            )
            .describe(),
            "external(http://h/Subtitles/2/Stream.ass)"
        );
    }

    #[test]
    fn subtitle_swap_state_plans_and_commits() {
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_external("http://h/ep1.ass");
        // Plain mpv: startup args applied the primary external subtitle.
        let mut state = SubtitleSwapState::new(&ep1, true);
        assert_eq!(state.pending_startup_global(), Some("http://h/ep1.ass"));
        assert!(
            state
                .plan(
                    "Show S1:E1",
                    SubtitleForm::External("http://h/ep1.ass".to_owned())
                )
                .is_none()
        );

        // External -> external: remove the startup URL by exact match.
        let plan = state
            .plan(
                "Show S1:E2",
                SubtitleForm::External("http://h/ep2.ass".to_owned()),
            )
            .expect("switch plans a swap");
        assert_eq!(plan.from_title.as_deref(), Some("Show S1:E1"));
        assert_eq!(plan.remove_urls, vec!["http://h/ep1.ass".to_owned()]);
        // Uncommitted (failed swap): planning again yields the same swap.
        assert_eq!(
            state.plan(
                "Show S1:E2",
                SubtitleForm::External("http://h/ep2.ass".to_owned())
            ),
            Some(plan.clone())
        );
        state.mark_startup_global_cleared();
        assert_eq!(state.pending_startup_global(), None);
        state.commit("Show S1:E2".to_owned(), plan.form.clone());
        assert!(
            state
                .plan(
                    "Show S1:E2",
                    SubtitleForm::External("http://h/ep2.ass".to_owned())
                )
                .is_none()
        );

        // Jump straight to E4 inner: startup URL is still an exact-removal
        // candidate (belt to the cleared global option), deduped with the
        // previously applied external URL.
        let plan = state
            .plan("Show S1:E4", SubtitleForm::Inner(2))
            .expect("jump plans a swap");
        assert_eq!(
            plan.remove_urls,
            vec!["http://h/ep1.ass".to_owned(), "http://h/ep2.ass".to_owned()]
        );
        state.commit("Show S1:E4".to_owned(), plan.form.clone());

        // Inner -> auto: the startup URL must still be removed exactly,
        // or `sid=auto` could reselect the re-injected first-episode
        // subtitle. This is the ep2-non-external -> ep3-auto regression.
        let plan = state
            .plan("Show S1:E5", SubtitleForm::Auto)
            .expect("switch plans a swap");
        assert_eq!(plan.remove_urls, vec!["http://h/ep1.ass".to_owned()]);
        state.commit("Show S1:E5".to_owned(), plan.form.clone());

        // Back to E1 (A->B->A): swaps again, and the desired startup URL
        // itself is never a removal candidate.
        let plan = state
            .plan(
                "Show S1:E1",
                SubtitleForm::External("http://h/ep1.ass".to_owned()),
            )
            .expect("return plans a swap");
        assert!(plan.remove_urls.is_empty());
    }

    #[test]
    fn subtitle_swap_state_iina_primary_external_unapplied() {
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_external("http://h/ep1.ass");
        // IINA/mpvnet: no --sub-files-toggle at startup, so the primary
        // external subtitle is unapplied and no global option to clear.
        let state = SubtitleSwapState::new(&ep1, false);
        assert_eq!(state.pending_startup_global(), None);
        let plan = state
            .plan(
                "Show S1:E1",
                SubtitleForm::External("http://h/ep1.ass".to_owned()),
            )
            .expect("primary external must be applied via IPC");
        assert!(plan.remove_urls.is_empty());

        // Inner/none primaries reach every mpv-family player via --sid.
        let mut ep_inner = dummy_data("Show S1:E1", 0);
        ep_inner.sub = sub_inner(2);
        let state = SubtitleSwapState::new(&ep_inner, false);
        assert!(state.plan("Show S1:E1", SubtitleForm::Inner(2)).is_none());
    }

    #[test]
    fn external_track_exact_matching_only() {
        use serde_json::json;
        let tracks = external_subtitle_tracks(&json!([
            {"id": 1, "type": "video", "external": false, "selected": true},
            {"id": 2, "type": "sub", "external": false, "selected": false},
            {"id": 5, "type": "sub", "external": true,
             "external-filename": "http://h/ep1.ass", "selected": true},
            {"id": 6, "type": "sub", "external": true,
             "external-filename": "http://h/sidecar.srt", "selected": false},
            {"id": 7, "type": "sub", "external": true,
             "external-filename": "http://h/ep1.ass", "selected": false},
        ]));
        assert_eq!(tracks.len(), 3);
        // Exact URL matches only, duplicates included; the sidecar track
        // sharing the file is never touched.
        assert_eq!(exact_removal_ids(&tracks, "http://h/ep1.ass"), vec![5, 7]);
        assert_eq!(
            exact_external_track(&tracks, "http://h/ep1.ass").map(|t| t.id),
            Some(5)
        );
        // No exact match: remove nothing, even though external tracks
        // exist. A lone sidecar is not assumed to be ours.
        assert!(exact_removal_ids(&tracks, "http://h/gone.ass").is_empty());
        let single = external_subtitle_tracks(&json!([
            {"id": 7, "type": "sub", "external": true,
             "external-filename": "http://h/sidecar.srt", "selected": true},
        ]));
        assert!(exact_removal_ids(&single, "http://h/ep1.ass").is_empty());
        assert!(exact_external_track(&single, "http://h/ep1.ass").is_none());

        // Malformed track-list shapes degrade to empty.
        assert!(external_subtitle_tracks(&json!(null)).is_empty());
        assert!(external_subtitle_tracks(&json!({ "id": 1 })).is_empty());
        assert!(
            external_subtitle_tracks(&json!([{ "type": "sub" }])).is_empty()
        );
    }

    /// Scripted mock mpv for subtitle-swap loop tests. The script is a
    /// closure over (command array, current episode index) returning
    /// `(data, advance_to, send_file_loaded, done)`; mutating commands are
    /// recorded. Track lists in scripts follow real mpv lifecycle: a new
    /// file's tracks are fresh, `sub-add` tracks die with their file, and
    /// only the global `sub-files` startup subtitle reappears per file
    /// until cleared.
    #[allow(clippy::type_complexity)]
    async fn run_subtitle_loop_mock<F>(
        episodes: Vec<PlaybackData>,
        startup_external_applied: bool,
        timing: SubtitleSwapTiming,
        script: F,
    ) -> Vec<serde_json::Value>
    where
        F: FnMut(
                &[serde_json::Value],
                usize,
            ) -> (serde_json::Value, Option<usize>, bool, bool)
            + Send
            + 'static,
    {
        run_subtitle_loop_mock_timeout(
            episodes,
            startup_external_applied,
            timing,
            Duration::from_secs(5),
            script,
        )
        .await
    }

    async fn run_subtitle_loop_mock_timeout<F>(
        episodes: Vec<PlaybackData>,
        startup_external_applied: bool,
        timing: SubtitleSwapTiming,
        harness_timeout: Duration,
        script: F,
    ) -> Vec<serde_json::Value>
    where
        F: FnMut(
                &[serde_json::Value],
                usize,
            ) -> (serde_json::Value, Option<usize>, bool, bool)
            + Send
            + 'static,
    {
        use serde_json::json;
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (client_io, server_io) = tokio::io::duplex(8192);
        let (cr, cw) = tokio::io::split(client_io);
        let client = MpvClient::from_halves(Box::new(cr), Box::new(cw), None);
        let events = client.subscribe_events();
        let primary = episodes.first().expect("episodes").clone();
        let mut playlist = HashMap::new();
        for ep in &episodes {
            playlist.insert(ep.media_title.clone(), ep.clone());
        }
        let resolved_urls = Arc::new(Mutex::new(HashMap::new()));
        let actions: Arc<Mutex<Vec<serde_json::Value>>> =
            Arc::new(Mutex::new(Vec::new()));
        let actions_clone = Arc::clone(&actions);
        let stage = Arc::new(AtomicUsize::new(0));
        let stage_clone = Arc::clone(&stage);
        let mut script = script;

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
                if matches!(
                    verb,
                    "change-list" | "sub-remove" | "sub-add" | "set_property"
                ) {
                    actions_clone.lock().unwrap().push(json!(cmd));
                }
                let cur = stage_clone.load(Ordering::Relaxed);
                let (data, advance, send_event, done) = script(&cmd, cur);
                if let Some(next) = advance {
                    stage_clone.store(next, Ordering::Relaxed);
                }
                let resp = if data == json!("__mpv_error__") {
                    format!(
                        "{}\n",
                        json!({ "request_id": id, "error": "loading failed" })
                    )
                } else {
                    format!(
                        "{}\n",
                        json!({ "request_id": id, "error": "success", "data": data })
                    )
                };
                if sw.write_all(resp.as_bytes()).await.is_err() {
                    break;
                }
                if send_event
                    && sw
                        .write_all(b"{\"event\":\"file-loaded\"}\n")
                        .await
                        .is_err()
                {
                    break;
                }
                if done {
                    break;
                }
            }
        });

        let _ = tokio::time::timeout(
            harness_timeout,
            subtitle_swap_loop_with_timing(
                client,
                events,
                playlist,
                primary,
                resolved_urls,
                startup_external_applied,
                timing,
            ),
        )
        .await;
        server_task.abort();
        actions.lock().unwrap().clone()
    }

    fn fast_timing() -> SubtitleSwapTiming {
        SubtitleSwapTiming {
            ipc: Duration::from_secs(2),
            episode_query: Duration::from_secs(2),
            sub_add: Duration::from_millis(200),
            confirm_poll: Duration::from_millis(300),
            retry_delay: Duration::from_millis(10),
            recheck_delay: Duration::from_millis(50),
        }
    }

    #[tokio::test]
    async fn subtitle_swap_clears_global_and_survives_auto_episode() {
        use serde_json::json;
        // E1 external (startup --sub-files-toggle), E2 inner, E3 auto.
        // Real mpv lifecycle: E2's fresh track-list contains the startup
        // subtitle re-injected by the global option (new id 3) plus an
        // unrelated sidecar (id 4); after the global option is cleared E3
        // only has the sidecar, and `sid=auto` must not reselect E1's.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_external("http://h/ep1.ass");
        let mut ep2 = dummy_data("Show S1:E2", 0);
        ep2.sub = sub_inner(2);
        let ep3 = dummy_data("Show S1:E3", 0);
        let titles = ["Show S1:E1", "Show S1:E2", "Show S1:E3"];

        let actions = run_subtitle_loop_mock(
            vec![ep1, ep2, ep3],
            true,
            fast_timing(),
            move |cmd, cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match (verb, cur) {
                    ("get_property", _) if arg1 == json!("playlist-pos") => {
                        (json!(cur), None, false, false)
                    }
                    ("get_property", _)
                        if arg1 == json!(format!("playlist/{cur}/title")) =>
                    {
                        (
                            json!(titles.get(cur).copied().unwrap_or("")),
                            None,
                            false,
                            false,
                        )
                    }
                    ("get_property", 0) if arg1 == json!("track-list") => (
                        json!([
                            {"id": 5, "type": "sub", "external": true,
                             "external-filename": "http://h/ep1.ass",
                             "selected": true},
                            {"id": 6, "type": "sub", "external": true,
                             "external-filename": "http://h/sidecar.srt",
                             "selected": false},
                        ]),
                        None,
                        false,
                        false,
                    ),
                    // Global option cleared while E1 on screen; user then
                    // switches to E2.
                    ("change-list", 0) => (json!(null), Some(1), true, false),
                    ("get_property", 1) if arg1 == json!("track-list") => (
                        json!([
                            {"id": 3, "type": "sub", "external": true,
                             "external-filename": "http://h/ep1.ass",
                             "selected": true},
                            {"id": 4, "type": "sub", "external": true,
                             "external-filename": "http://h/sidecar.srt",
                             "selected": false},
                        ]),
                        None,
                        false,
                        false,
                    ),
                    ("set_property", 1) if arg1 == json!("sid") => {
                        (json!(null), Some(2), true, false)
                    }
                    ("get_property", 2) if arg1 == json!("track-list") => (
                        json!([
                            {"id": 4, "type": "sub", "external": true,
                             "external-filename": "http://h/sidecar.srt",
                             "selected": false},
                        ]),
                        None,
                        false,
                        false,
                    ),
                    ("set_property", 2) if arg1 == json!("sid") => {
                        (json!(null), None, false, true)
                    }
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        assert_eq!(
            actions,
            vec![
                json!([
                    "change-list",
                    "sub-files",
                    "remove",
                    "http://h/ep1.ass"
                ]),
                json!(["sub-remove", 3]),
                json!(["set_property", "sid", 2]),
                json!(["set_property", "sid", "auto"]),
            ],
            "global cleared once, only the exact startup track removed, \
             sidecar untouched, auto episode clean"
        );
    }

    #[tokio::test]
    async fn subtitle_swap_external_to_external_then_auto() {
        use serde_json::json;
        // E1 external startup, E2 external via sub-add, E3 auto. E2's
        // track-list has E1 re-injected; E3's has neither (global cleared,
        // sub-add track died with E2's file).
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_external("http://h/ep1.ass");
        let mut ep2 = dummy_data("Show S1:E2", 0);
        ep2.sub = sub_external("http://h/ep2.ass");
        let ep3 = dummy_data("Show S1:E3", 0);
        let titles = ["Show S1:E1", "Show S1:E2", "Show S1:E3"];
        let mut sub_added = false;

        let actions = run_subtitle_loop_mock(
            vec![ep1, ep2, ep3],
            true,
            fast_timing(),
            move |cmd, cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match (verb, cur) {
                    ("get_property", _) if arg1 == json!("playlist-pos") => {
                        (json!(cur), None, false, false)
                    }
                    ("get_property", _)
                        if arg1 == json!(format!("playlist/{cur}/title")) =>
                    {
                        (
                            json!(titles.get(cur).copied().unwrap_or("")),
                            None,
                            false,
                            false,
                        )
                    }
                    ("get_property", 0) if arg1 == json!("track-list") => (
                        json!([{"id": 5, "type": "sub", "external": true,
                                "external-filename": "http://h/ep1.ass",
                                "selected": true}]),
                        None,
                        false,
                        false,
                    ),
                    ("change-list", 0) => (json!(null), Some(1), true, false),
                    ("get_property", 1) if arg1 == json!("track-list") => {
                        if sub_added {
                            // sub-add landed; confirming query sees the
                            // exact track, then the user switches to E3.
                            (
                                json!([{"id": 4, "type": "sub",
                                        "external": true,
                                        "external-filename":
                                            "http://h/ep2.ass",
                                        "selected": true}]),
                                Some(2),
                                true,
                                false,
                            )
                        } else {
                            (
                                json!([{"id": 3, "type": "sub",
                                        "external": true,
                                        "external-filename":
                                            "http://h/ep1.ass",
                                        "selected": true}]),
                                None,
                                false,
                                false,
                            )
                        }
                    }
                    ("sub-add", 1) => {
                        sub_added = true;
                        (json!(null), None, false, false)
                    }
                    ("get_property", 2) if arg1 == json!("track-list") => {
                        assert!(sub_added);
                        (json!([]), None, false, false)
                    }
                    ("set_property", 2) if arg1 == json!("sid") => {
                        (json!(null), None, false, true)
                    }
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        assert_eq!(
            actions,
            vec![
                json!([
                    "change-list",
                    "sub-files",
                    "remove",
                    "http://h/ep1.ass"
                ]),
                json!(["sub-remove", 3]),
                json!(["sub-add", "http://h/ep2.ass", "select"]),
                json!(["set_property", "sid", "auto"]),
            ]
        );
    }

    #[tokio::test]
    async fn subtitle_swap_iina_primary_external_applied_via_ipc() {
        use serde_json::json;
        // IINA/mpvnet: startup never carried the external subtitle, so the
        // loop applies the primary itself and never touches change-list.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_external("http://h/ep1.ass");

        let mut sub_added = false;
        let actions = run_subtitle_loop_mock(
            vec![ep1],
            false,
            fast_timing(),
            move |cmd, _cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match verb {
                    "get_property" if arg1 == json!("playlist-pos") => {
                        (json!(0), None, false, false)
                    }
                    "get_property" if arg1 == json!("playlist/0/title") => {
                        (json!("Show S1:E1"), None, false, false)
                    }
                    "get_property" if arg1 == json!("track-list") => {
                        if sub_added {
                            (
                                json!([{"id": 4, "type": "sub",
                                        "external": true,
                                        "external-filename":
                                            "http://h/ep1.ass",
                                        "selected": true}]),
                                None,
                                false,
                                true,
                            )
                        } else {
                            (
                                json!([{"id": 1, "type": "video",
                                        "external": false,
                                        "selected": true}]),
                                None,
                                false,
                                false,
                            )
                        }
                    }
                    "sub-add" => {
                        sub_added = true;
                        (json!(null), None, false, false)
                    }
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        assert_eq!(
            actions,
            vec![json!(["sub-add", "http://h/ep1.ass", "select"])]
        );
    }

    #[tokio::test]
    async fn subtitle_swap_sub_add_failure_retries() {
        use serde_json::json;
        // E1 inner (startup --sid), E2 external. First sub-add fails at
        // the mpv level; the loop retries within the same episode instead
        // of waiting for the next file-loaded.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_inner(2);
        let mut ep2 = dummy_data("Show S1:E2", 0);
        ep2.sub = sub_external("http://h/ep2.ass");
        let titles = ["Show S1:E1", "Show S1:E2"];
        let mut sub_adds = 0usize;

        let actions = run_subtitle_loop_mock(
            vec![ep1, ep2],
            true,
            fast_timing(),
            move |cmd, cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match (verb, cur) {
                    ("get_property", _) if arg1 == json!("playlist-pos") => {
                        (json!(cur), None, false, false)
                    }
                    ("get_property", _)
                        if arg1 == json!(format!("playlist/{cur}/title")) =>
                    {
                        let advance = (cur == 0).then_some(1);
                        (
                            json!(titles.get(cur).copied().unwrap_or("")),
                            advance,
                            cur == 0,
                            false,
                        )
                    }
                    ("get_property", _) if arg1 == json!("track-list") => {
                        if sub_adds >= 2 {
                            (
                                json!([{"id": 4, "type": "sub",
                                        "external": true,
                                        "external-filename":
                                            "http://h/ep2.ass",
                                        "selected": true}]),
                                None,
                                false,
                                true,
                            )
                        } else {
                            (
                                json!([{"id": 1, "type": "video",
                                        "external": false,
                                        "selected": true}]),
                                None,
                                false,
                                false,
                            )
                        }
                    }
                    ("sub-add", 1) => {
                        sub_adds += 1;
                        if sub_adds == 1 {
                            (json!("__mpv_error__"), None, false, false)
                        } else {
                            (json!(null), None, false, false)
                        }
                    }
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        assert_eq!(
            actions,
            vec![
                json!(["sub-add", "http://h/ep2.ass", "select"]),
                json!(["sub-add", "http://h/ep2.ass", "select"]),
            ],
            "failed sub-add retried in the same episode"
        );
    }

    #[tokio::test]
    async fn subtitle_swap_initial_empty_track_list_no_duplicate_sub_add() {
        use serde_json::json;
        // Regression: the immediate startup check runs while mpv is
        // still opening E1 — playlist title already resolves but
        // track-list is an empty array and the startup external track
        // has not been loaded by mpv's own loader yet. The loop must
        // not judge it missing and race that loader with a duplicate
        // sub-add. Deterministic phasing by query count, no wall
        // clock: the first track-list query (global-clear gate) sees
        // the empty list; the delayed re-check then sees the startup
        // track and only clears the global option.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_external("http://h/ep1.ass");
        let mut track_queries = 0usize;

        let actions = run_subtitle_loop_mock(
            vec![ep1],
            true,
            fast_timing(),
            move |cmd, _cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match verb {
                    "get_property" if arg1 == json!("playlist-pos") => {
                        (json!(0), None, false, false)
                    }
                    "get_property" if arg1 == json!("playlist/0/title") => {
                        (json!("Show S1:E1"), None, false, false)
                    }
                    "get_property" if arg1 == json!("track-list") => {
                        track_queries += 1;
                        if track_queries == 1 {
                            (json!([]), None, false, false)
                        } else {
                            (
                                json!([{"id": 5, "type": "sub",
                                        "external": true,
                                        "external-filename":
                                            "http://h/ep1.ass",
                                        "selected": true}]),
                                None,
                                false,
                                false,
                            )
                        }
                    }
                    "change-list" => (json!(null), None, false, true),
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        assert_eq!(
            actions,
            vec![json!([
                "change-list",
                "sub-files",
                "remove",
                "http://h/ep1.ass"
            ])],
            "no duplicate sub-add during primary load"
        );
    }

    #[tokio::test]
    async fn subtitle_swap_primary_startup_load_failure_rescued() {
        use serde_json::json;
        // Regression: mpv adds demuxer tracks before loading external
        // files, so during the startup external load track-list is
        // non-empty (video only) while the startup subtitle is still
        // absent — and if that load fails it stays absent. Before
        // file-loaded the loop must not race the loader; once
        // file-loaded fires (mpv sends it only after the external
        // loader finished) absence is a real failure: clear the
        // global option unconditionally and rescue once via sub-add.
        // The rescue delay is stretched past the mock harness timeout
        // so only the file-loaded path can produce these actions.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_external("http://h/ep1.ass");
        let timing = SubtitleSwapTiming {
            sub_add: Duration::from_secs(30),
            ..fast_timing()
        };
        let mut sub_added = false;

        let actions =
            run_subtitle_loop_mock(vec![ep1], true, timing, move |cmd, cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match (verb, cur) {
                    ("get_property", _) if arg1 == json!("playlist-pos") => {
                        (json!(0), None, false, false)
                    }
                    ("get_property", _)
                        if arg1 == json!("playlist/0/title") =>
                    {
                        (json!("Show S1:E1"), None, false, false)
                    }
                    // Stage 0: initial check, video track exists but
                    // the startup subtitle is still loading (or has
                    // failed). Answering also queues file-loaded,
                    // which the loop processes next.
                    ("get_property", 0) if arg1 == json!("track-list") => (
                        json!([{"id": 1, "type": "video",
                                "external": false, "selected": true}]),
                        None,
                        true,
                        false,
                    ),
                    // File-loaded check: force-clear the global option
                    // even though the exact track never appeared.
                    ("change-list", 0) => (json!(null), Some(1), false, false),
                    ("get_property", 1) if arg1 == json!("track-list") => {
                        if sub_added {
                            (
                                json!([{"id": 5, "type": "sub",
                                        "external": true,
                                        "external-filename":
                                            "http://h/ep1.ass",
                                        "selected": true}]),
                                None,
                                false,
                                true,
                            )
                        } else {
                            (
                                json!([{"id": 1, "type": "video",
                                        "external": false,
                                        "selected": true}]),
                                None,
                                false,
                                false,
                            )
                        }
                    }
                    ("sub-add", 1) => {
                        sub_added = true;
                        (json!(null), None, false, false)
                    }
                    _ => (json!(null), None, false, false),
                }
            })
            .await;

        assert_eq!(
            actions,
            vec![
                json!([
                    "change-list",
                    "sub-files",
                    "remove",
                    "http://h/ep1.ass"
                ]),
                json!(["sub-add", "http://h/ep1.ass", "select"]),
            ],
            "no sub-add before file-loaded; rescued once after it"
        );
    }

    #[tokio::test]
    async fn subtitle_swap_auto_removal_failure_retries_not_degraded() {
        use serde_json::json;
        // Regression: E1 external startup, E2 auto. The first
        // sub-remove of the re-injected startup track fails; Auto must
        // retry removal within the episode and end at sid=auto, not
        // commit a permanent sid=no degradation.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_external("http://h/ep1.ass");
        let ep2 = dummy_data("Show S1:E2", 0);
        let titles = ["Show S1:E1", "Show S1:E2"];
        let mut removes = 0usize;

        let actions = run_subtitle_loop_mock(
            vec![ep1, ep2],
            true,
            fast_timing(),
            move |cmd, cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match (verb, cur) {
                    ("get_property", _) if arg1 == json!("playlist-pos") => {
                        (json!(cur), None, false, false)
                    }
                    ("get_property", _)
                        if arg1 == json!(format!("playlist/{cur}/title")) =>
                    {
                        (
                            json!(titles.get(cur).copied().unwrap_or("")),
                            None,
                            false,
                            false,
                        )
                    }
                    ("get_property", 0) if arg1 == json!("track-list") => (
                        json!([{"id": 5, "type": "sub", "external": true,
                                "external-filename": "http://h/ep1.ass",
                                "selected": true}]),
                        None,
                        false,
                        false,
                    ),
                    ("change-list", 0) => (json!(null), Some(1), true, false),
                    ("get_property", 1) if arg1 == json!("track-list") => (
                        json!([{"id": 3, "type": "sub", "external": true,
                                "external-filename": "http://h/ep1.ass",
                                "selected": true}]),
                        None,
                        false,
                        false,
                    ),
                    ("sub-remove", 1) => {
                        removes += 1;
                        if removes == 1 {
                            (json!("__mpv_error__"), None, false, false)
                        } else {
                            (json!(null), None, false, false)
                        }
                    }
                    ("set_property", 1)
                        if arg1 == json!("sid")
                            && cmd.get(2) == Some(&json!("auto")) =>
                    {
                        (json!(null), None, false, true)
                    }
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        assert_eq!(
            actions,
            vec![
                json!([
                    "change-list",
                    "sub-files",
                    "remove",
                    "http://h/ep1.ass"
                ]),
                json!(["sub-remove", 3]),
                json!(["set_property", "sid", "no"]),
                json!(["sub-remove", 3]),
                json!(["set_property", "sid", "auto"]),
            ],
            "removal retried in-episode; Auto ends at sid=auto"
        );
    }

    #[tokio::test]
    async fn subtitle_swap_auto_removal_all_fail_delayed_recheck() {
        use serde_json::json;
        // Regression: every in-episode removal attempt fails, so Auto
        // stays uncommitted at sid=no; the delayed re-check (no new
        // file-loaded fires for the same episode) retries removal and
        // restores sid=auto once it succeeds.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_external("http://h/ep1.ass");
        let ep2 = dummy_data("Show S1:E2", 0);
        let titles = ["Show S1:E1", "Show S1:E2"];
        let mut removes = 0usize;

        let actions = run_subtitle_loop_mock(
            vec![ep1, ep2],
            true,
            fast_timing(),
            move |cmd, cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match (verb, cur) {
                    ("get_property", _) if arg1 == json!("playlist-pos") => {
                        (json!(cur), None, false, false)
                    }
                    ("get_property", _)
                        if arg1 == json!(format!("playlist/{cur}/title")) =>
                    {
                        (
                            json!(titles.get(cur).copied().unwrap_or("")),
                            None,
                            false,
                            false,
                        )
                    }
                    ("get_property", 0) if arg1 == json!("track-list") => (
                        json!([{"id": 5, "type": "sub", "external": true,
                                "external-filename": "http://h/ep1.ass",
                                "selected": true}]),
                        None,
                        false,
                        false,
                    ),
                    ("change-list", 0) => (json!(null), Some(1), true, false),
                    ("get_property", 1) if arg1 == json!("track-list") => (
                        json!([{"id": 3, "type": "sub", "external": true,
                                "external-filename": "http://h/ep1.ass",
                                "selected": true}]),
                        None,
                        false,
                        false,
                    ),
                    ("sub-remove", 1) => {
                        removes += 1;
                        if removes <= SUB_ADD_ATTEMPTS {
                            (json!("__mpv_error__"), None, false, false)
                        } else {
                            (json!(null), None, false, false)
                        }
                    }
                    ("set_property", 1)
                        if arg1 == json!("sid")
                            && cmd.get(2) == Some(&json!("auto")) =>
                    {
                        (json!(null), None, false, true)
                    }
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        let mut expected = vec![json!([
            "change-list",
            "sub-files",
            "remove",
            "http://h/ep1.ass"
        ])];
        for _ in 0..SUB_ADD_ATTEMPTS {
            expected.push(json!(["sub-remove", 3]));
            expected.push(json!(["set_property", "sid", "no"]));
        }
        expected.push(json!(["sub-remove", 3]));
        expected.push(json!(["set_property", "sid", "auto"]));
        assert_eq!(
            actions, expected,
            "uncommitted Auto recovered by the delayed re-check"
        );
    }

    #[tokio::test]
    async fn subtitle_swap_persistent_failure_rechecks_bounded() {
        use serde_json::json;
        // Removal never succeeds: the initial check plus the capped
        // delayed re-checks run, then the loop stops retrying for
        // this episode instead of re-forcing sid=no (and re-issuing
        // IPC) until the next file-loaded. The mock never disconnects,
        // so this also pins that no further actions appear before the
        // harness timeout.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_external("http://h/ep1.ass");
        let ep2 = dummy_data("Show S1:E2", 0);
        let titles = ["Show S1:E1", "Show S1:E2"];

        let actions = run_subtitle_loop_mock_timeout(
            vec![ep1, ep2],
            true,
            fast_timing(),
            // Long enough for the capped re-checks plus a quiet
            // window pinning that no further actions follow, without
            // waiting out the default harness timeout.
            Duration::from_secs(1),
            move |cmd, cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match (verb, cur) {
                    ("get_property", _) if arg1 == json!("playlist-pos") => {
                        (json!(cur), None, false, false)
                    }
                    ("get_property", _)
                        if arg1 == json!(format!("playlist/{cur}/title")) =>
                    {
                        (
                            json!(titles.get(cur).copied().unwrap_or("")),
                            None,
                            false,
                            false,
                        )
                    }
                    ("get_property", 0) if arg1 == json!("track-list") => (
                        json!([{"id": 5, "type": "sub", "external": true,
                                "external-filename": "http://h/ep1.ass",
                                "selected": true}]),
                        None,
                        false,
                        false,
                    ),
                    ("change-list", 0) => (json!(null), Some(1), true, false),
                    ("get_property", 1) if arg1 == json!("track-list") => (
                        json!([{"id": 3, "type": "sub", "external": true,
                                "external-filename": "http://h/ep1.ass",
                                "selected": true}]),
                        None,
                        false,
                        false,
                    ),
                    ("sub-remove", 1) => {
                        (json!("__mpv_error__"), None, false, false)
                    }
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        let mut expected = vec![json!([
            "change-list",
            "sub-files",
            "remove",
            "http://h/ep1.ass"
        ])];
        for _ in 0..(1 + SUBTITLE_MAX_DELAYED_RECHECKS) {
            for _ in 0..SUB_ADD_ATTEMPTS {
                expected.push(json!(["sub-remove", 3]));
                expected.push(json!(["set_property", "sid", "no"]));
            }
        }
        assert_eq!(actions, expected, "delayed re-checks are capped");
    }

    #[tokio::test]
    async fn subtitle_swap_sub_add_success_unconfirmed_retries() {
        use serde_json::json;
        // Regression: sub-add replies success but no selected external
        // track appears within the confirm window. The apply must
        // continue to the next bounded attempt (which re-checks for
        // the exact track first) instead of abandoning the episode.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_inner(2);
        let mut ep2 = dummy_data("Show S1:E2", 0);
        ep2.sub = sub_external("http://h/ep2.ass");
        let titles = ["Show S1:E1", "Show S1:E2"];
        let mut sub_adds = 0usize;

        let actions = run_subtitle_loop_mock(
            vec![ep1, ep2],
            true,
            SubtitleSwapTiming {
                // Stretch the delayed re-check past the harness so only
                // the in-episode attempt retry can produce a second
                // sub-add.
                recheck_delay: Duration::from_secs(30),
                ..fast_timing()
            },
            move |cmd, cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match (verb, cur) {
                    ("get_property", _) if arg1 == json!("playlist-pos") => {
                        (json!(cur), None, false, false)
                    }
                    ("get_property", _)
                        if arg1 == json!(format!("playlist/{cur}/title")) =>
                    {
                        let advance = (cur == 0).then_some(1);
                        (
                            json!(titles.get(cur).copied().unwrap_or("")),
                            advance,
                            cur == 0,
                            false,
                        )
                    }
                    ("get_property", _) if arg1 == json!("track-list") => {
                        if sub_adds >= 2 {
                            (
                                json!([{"id": 4, "type": "sub",
                                        "external": true,
                                        "external-filename":
                                            "http://h/ep2.ass",
                                        "selected": true}]),
                                None,
                                false,
                                true,
                            )
                        } else {
                            (
                                json!([{"id": 1, "type": "video",
                                        "external": false,
                                        "selected": true}]),
                                None,
                                false,
                                false,
                            )
                        }
                    }
                    ("sub-add", 1) => {
                        sub_adds += 1;
                        (json!(null), None, false, false)
                    }
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        assert_eq!(
            actions,
            vec![
                json!(["sub-add", "http://h/ep2.ass", "select"]),
                json!(["sub-add", "http://h/ep2.ass", "select"]),
            ],
            "unconfirmed sub-add retried within the episode"
        );
    }

    #[tokio::test]
    async fn subtitle_swap_selected_other_external_not_success() {
        use serde_json::json;
        // Regression: E2's target external B never appears (sub-add
        // replies success / times out) while a selected
        // sidecar/previous external track is present. Only
        // the exact B URL may confirm success; the other selected
        // track must not swallow the failure into a commit.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_inner(2);
        let mut ep2 = dummy_data("Show S1:E2", 0);
        ep2.sub = sub_external("http://h/ep2.ass");
        let titles = ["Show S1:E1", "Show S1:E2"];
        let mut sub_adds = 0usize;

        let actions = run_subtitle_loop_mock(
            vec![ep1, ep2],
            true,
            SubtitleSwapTiming {
                recheck_delay: Duration::from_secs(30),
                ..fast_timing()
            },
            move |cmd, cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match (verb, cur) {
                    ("get_property", _) if arg1 == json!("playlist-pos") => {
                        (json!(cur), None, false, false)
                    }
                    ("get_property", _)
                        if arg1 == json!(format!("playlist/{cur}/title")) =>
                    {
                        let advance = (cur == 0).then_some(1);
                        (
                            json!(titles.get(cur).copied().unwrap_or("")),
                            advance,
                            cur == 0,
                            false,
                        )
                    }
                    ("get_property", _) if arg1 == json!("track-list") => (
                        json!([
                            {"id": 1, "type": "video", "external": false,
                             "selected": true},
                            {"id": 6, "type": "sub", "external": true,
                             "external-filename": "http://h/sidecar.srt",
                             "selected": true}
                        ]),
                        None,
                        false,
                        false,
                    ),
                    ("sub-add", 1) => {
                        sub_adds += 1;
                        (json!(null), None, false, sub_adds >= SUB_ADD_ATTEMPTS)
                    }
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        assert_eq!(
            actions,
            vec![
                json!(["sub-add", "http://h/ep2.ass", "select"]),
                json!(["sub-add", "http://h/ep2.ass", "select"]),
                json!(["sub-add", "http://h/ep2.ass", "select"]),
            ],
            "selected other external track is not success; all attempts run"
        );
    }

    #[tokio::test]
    async fn subtitle_swap_slow_primary_no_sub_add_before_file_loaded() {
        use serde_json::json;
        // Regression: a slow startup external load outlasts any fixed
        // rescue delay. Repeated delayed checks with a non-advancing
        // position must not settle the primary load or race the
        // loader; only the real file-loaded rescues a failed load.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_external("http://h/ep1.ass");
        let early_sub_add = Arc::new(Mutex::new(false));
        let early_clone = Arc::clone(&early_sub_add);
        let mut track_queries = 0usize;
        let mut event_sent = false;
        let mut sub_added = false;

        let actions = run_subtitle_loop_mock(
            vec![ep1],
            true,
            fast_timing(),
            move |cmd, _cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match verb {
                    "get_property" if arg1 == json!("playlist-pos") => {
                        (json!(0), None, false, false)
                    }
                    "get_property" if arg1 == json!("playlist/0/title") => {
                        (json!("Show S1:E1"), None, false, false)
                    }
                    "get_property" if arg1 == json!("time-pos") => {
                        // Real mpv: unavailable until playback is
                        // initialized (after external files load).
                        if event_sent {
                            (json!(10.0), None, false, false)
                        } else {
                            (json!(null), None, false, false)
                        }
                    }
                    "get_property" if arg1 == json!("track-list") => {
                        track_queries += 1;
                        if sub_added {
                            (
                                json!([{"id": 5, "type": "sub",
                                        "external": true,
                                        "external-filename":
                                            "http://h/ep1.ass",
                                        "selected": true}]),
                                None,
                                false,
                                true,
                            )
                        } else {
                            // Several delayed checks pass before the
                            // loader finishes and file-loaded fires.
                            let send = track_queries >= 8 && !event_sent;
                            if send {
                                event_sent = true;
                            }
                            (
                                json!([{"id": 1, "type": "video",
                                        "external": false,
                                        "selected": true}]),
                                None,
                                send,
                                false,
                            )
                        }
                    }
                    "change-list" => (json!(null), None, false, false),
                    "sub-add" => {
                        if !event_sent {
                            *early_clone.lock().unwrap() = true;
                        }
                        sub_added = true;
                        (json!(null), None, false, false)
                    }
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        assert!(
            !*early_sub_add.lock().unwrap(),
            "no sub-add before file-loaded however long the load takes"
        );
        assert_eq!(
            actions,
            vec![
                json!([
                    "change-list",
                    "sub-files",
                    "remove",
                    "http://h/ep1.ass"
                ]),
                json!(["sub-add", "http://h/ep1.ass", "select"]),
            ],
            "failed startup load rescued once after file-loaded"
        );
    }

    #[tokio::test]
    async fn subtitle_swap_missed_file_loaded_rescued_on_numeric_pos() {
        use serde_json::json;
        // file-loaded was missed before subscribing, the startup
        // load failed, and playback is paused at the start: a
        // numeric time-pos alone proves playback initialized
        // (after external files load), so the rescue proceeds
        // without the event or any position advance.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_external("http://h/ep1.ass");
        let mut sub_added = false;

        let actions = run_subtitle_loop_mock(
            vec![ep1],
            true,
            fast_timing(),
            move |cmd, _cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match verb {
                    "get_property" if arg1 == json!("playlist-pos") => {
                        (json!(0), None, false, false)
                    }
                    "get_property" if arg1 == json!("playlist/0/title") => {
                        (json!("Show S1:E1"), None, false, false)
                    }
                    "get_property" if arg1 == json!("time-pos") => {
                        (json!(0.0), None, false, false)
                    }
                    "get_property" if arg1 == json!("track-list") => {
                        if sub_added {
                            (
                                json!([{"id": 5, "type": "sub",
                                        "external": true,
                                        "external-filename":
                                            "http://h/ep1.ass",
                                        "selected": true}]),
                                None,
                                false,
                                true,
                            )
                        } else {
                            (
                                json!([{"id": 1, "type": "video",
                                        "external": false,
                                        "selected": true}]),
                                None,
                                false,
                                false,
                            )
                        }
                    }
                    "change-list" => (json!(null), None, false, false),
                    "sub-add" => {
                        sub_added = true;
                        (json!(null), None, false, false)
                    }
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        assert_eq!(
            actions,
            vec![
                json!([
                    "change-list",
                    "sub-files",
                    "remove",
                    "http://h/ep1.ass"
                ]),
                json!(["sub-add", "http://h/ep1.ass", "select"]),
            ],
            "numeric time-pos settles a missed file-loaded while paused"
        );
    }

    #[tokio::test]
    async fn subtitle_swap_select_query_failure_no_blind_sub_add() {
        use serde_json::json;
        // Regression: the exact-track check's track-list query fails
        // transiently while the exact track actually exists. Absence
        // is unproven, so the loop must re-check, not sub-add a
        // duplicate.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_inner(2);
        let mut ep2 = dummy_data("Show S1:E2", 0);
        ep2.sub = sub_external("http://h/ep2.ass");
        let titles = ["Show S1:E1", "Show S1:E2"];
        let mut track_queries = 0usize;

        let actions = run_subtitle_loop_mock(
            vec![ep1, ep2],
            true,
            fast_timing(),
            move |cmd, cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match (verb, cur) {
                    ("get_property", _) if arg1 == json!("playlist-pos") => {
                        (json!(cur), None, false, false)
                    }
                    ("get_property", _)
                        if arg1 == json!(format!("playlist/{cur}/title")) =>
                    {
                        let advance = (cur == 0).then_some(1);
                        (
                            json!(titles.get(cur).copied().unwrap_or("")),
                            advance,
                            cur == 0,
                            false,
                        )
                    }
                    ("get_property", 1) if arg1 == json!("track-list") => {
                        track_queries += 1;
                        match track_queries {
                            // wait_for_tracks: file tracks exist.
                            1 => (
                                json!([{"id": 1, "type": "video",
                                        "external": false,
                                        "selected": true}]),
                                None,
                                false,
                                false,
                            ),
                            // select_exact check: transient failure.
                            2 => (json!("__mpv_error__"), None, false, false),
                            // Retry: exact track was there all along.
                            _ => (
                                json!([{"id": 4, "type": "sub",
                                        "external": true,
                                        "external-filename":
                                            "http://h/ep2.ass",
                                        "selected": true}]),
                                None,
                                false,
                                true,
                            ),
                        }
                    }
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        assert!(
            actions.is_empty(),
            "no blind sub-add after a failed exact-track check: {actions:?}"
        );
    }

    #[tokio::test]
    async fn subtitle_swap_change_list_failure_short_recheck() {
        use serde_json::json;
        // A failed global clear retries on the short re-check delay,
        // not a network-scale one. sub_add timing is stretched past
        // the harness so only the short delay can produce the second
        // change-list.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_external("http://h/ep1.ass");
        let timing = SubtitleSwapTiming {
            sub_add: Duration::from_secs(30),
            ..fast_timing()
        };
        let mut clears = 0usize;

        let actions = run_subtitle_loop_mock(
            vec![ep1],
            true,
            timing,
            move |cmd, _cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match verb {
                    "get_property" if arg1 == json!("playlist-pos") => {
                        (json!(0), None, false, false)
                    }
                    "get_property" if arg1 == json!("playlist/0/title") => {
                        (json!("Show S1:E1"), None, false, false)
                    }
                    "get_property" if arg1 == json!("track-list") => (
                        json!([{"id": 5, "type": "sub", "external": true,
                                "external-filename": "http://h/ep1.ass",
                                "selected": true}]),
                        None,
                        false,
                        false,
                    ),
                    "change-list" => {
                        clears += 1;
                        if clears == 1 {
                            (json!("__mpv_error__"), None, false, false)
                        } else {
                            (json!(null), None, false, true)
                        }
                    }
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        assert_eq!(
            actions,
            vec![
                json!([
                    "change-list",
                    "sub-files",
                    "remove",
                    "http://h/ep1.ass"
                ]),
                json!([
                    "change-list",
                    "sub-files",
                    "remove",
                    "http://h/ep1.ass"
                ]),
            ],
            "failed clear retried on the short re-check delay"
        );
    }

    #[tokio::test]
    async fn subtitle_swap_exact_track_sid_failure_no_duplicate_sub_add() {
        use serde_json::json;
        // Regression: the exact external track exists but is not
        // selected, and selecting it via sid keeps failing. Absence
        // is disproven, so the loop must retry selection, never
        // sub-add a duplicate. An empty track-list on the first
        // exact check (same-episode reload) likewise proves nothing.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_inner(2);
        let mut ep2 = dummy_data("Show S1:E2", 0);
        ep2.sub = sub_external("http://h/ep2.ass");
        let titles = ["Show S1:E1", "Show S1:E2"];
        let mut track_queries = 0usize;
        let mut sid_attempts = 0usize;

        let actions = run_subtitle_loop_mock(
            vec![ep1, ep2],
            true,
            fast_timing(),
            move |cmd, cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match (verb, cur) {
                    ("get_property", _) if arg1 == json!("playlist-pos") => {
                        (json!(cur), None, false, false)
                    }
                    ("get_property", _)
                        if arg1 == json!(format!("playlist/{cur}/title")) =>
                    {
                        let advance = (cur == 0).then_some(1);
                        (
                            json!(titles.get(cur).copied().unwrap_or("")),
                            advance,
                            cur == 0,
                            false,
                        )
                    }
                    ("get_property", 1) if arg1 == json!("track-list") => {
                        track_queries += 1;
                        match track_queries {
                            // wait_for_tracks: file tracks exist.
                            1 => (
                                json!([{"id": 1, "type": "video",
                                        "external": false,
                                        "selected": true}]),
                                None,
                                false,
                                false,
                            ),
                            // First exact check: reload emptied the
                            // list; absence unproven.
                            2 => (json!([]), None, false, false),
                            // Exact track present, unselected.
                            _ => (
                                json!([{"id": 4, "type": "sub",
                                        "external": true,
                                        "external-filename":
                                            "http://h/ep2.ass",
                                        "selected": false}]),
                                None,
                                false,
                                false,
                            ),
                        }
                    }
                    ("set_property", 1) if arg1 == json!("sid") => {
                        sid_attempts += 1;
                        (json!("__mpv_error__"), None, false, sid_attempts >= 3)
                    }
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        assert_eq!(
            actions,
            vec![
                json!(["set_property", "sid", 4]),
                json!(["set_property", "sid", 4]),
                json!(["set_property", "sid", 4]),
            ],
            "existing exact track retried via sid, never duplicated"
        );
    }

    #[tokio::test]
    async fn subtitle_swap_primary_reentry_pending_guard() {
        use serde_json::json;
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        // Regression: the global clear keeps failing, so the startup
        // subtitle stays pending. E1 settles, is left for E2 (which
        // commits), then re-entered before its new file-loaded:
        // settled evidence from the first visit must not carry over,
        // and the plan-Some apply must not race this visit's
        // external loader. Only the re-entry file-loaded rescues
        // the failed startup load, exactly once.
        let (client_io, server_io) = tokio::io::duplex(8192);
        let (cr, cw) = tokio::io::split(client_io);
        let client = MpvClient::from_halves(Box::new(cr), Box::new(cw), None);
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_external("http://h/ep1.ass");
        let mut ep2 = dummy_data("Show S1:E2", 0);
        ep2.sub = sub_inner(2);
        let mut playlist = HashMap::new();
        playlist.insert(ep1.media_title.clone(), ep1.clone());
        playlist.insert(ep2.media_title.clone(), ep2.clone());
        let resolved_urls = Mutex::new(HashMap::new());
        let sub_added = Arc::new(AtomicBool::new(false));
        let sub_added_clone = Arc::clone(&sub_added);
        let sub_adds = Arc::new(Mutex::new(0usize));
        let sub_adds_clone = Arc::clone(&sub_adds);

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
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                let (data, error) = match verb {
                    "get_property" if arg1 == json!("playlist-pos") => {
                        (json!(0), false)
                    }
                    "get_property" if arg1 == json!("playlist/0/title") => {
                        (json!("Show S1:E1"), false)
                    }
                    "get_property" if arg1 == json!("time-pos") => {
                        (json!(null), false)
                    }
                    "get_property" if arg1 == json!("track-list") => {
                        if sub_added_clone.load(Ordering::Relaxed) {
                            (
                                json!([{"id": 5, "type": "sub",
                                        "external": true,
                                        "external-filename":
                                            "http://h/ep1.ass",
                                        "selected": true}]),
                                false,
                            )
                        } else {
                            (
                                json!([{"id": 1, "type": "video",
                                        "external": false,
                                        "selected": true}]),
                                false,
                            )
                        }
                    }
                    "change-list" => (json!(null), true),
                    "sub-add" => {
                        *sub_adds_clone.lock().unwrap() += 1;
                        sub_added_clone.store(true, Ordering::Relaxed);
                        (json!(null), false)
                    }
                    _ => (json!(null), false),
                };
                let resp = if error {
                    format!(
                        "{}\n",
                        json!({ "request_id": id, "error": "loading failed" })
                    )
                } else {
                    format!(
                        "{}\n",
                        json!({ "request_id": id, "error": "success",
                                "data": data })
                    )
                };
                if sw.write_all(resp.as_bytes()).await.is_err() {
                    break;
                }
            }
        });

        let mut state = SubtitleSwapState::new(&ep1, true);
        // First visit settled, then E2 observed and committed.
        state.primary_load_settled = true;
        state.observe_title("Show S1:E2");
        state.commit("Show S1:E2".to_owned(), SubtitleForm::Inner(2));
        assert!(state.pending_startup_global().is_some());

        let outcome = swap_subtitle_for_current_episode(
            &client,
            &playlist,
            &ep1,
            &resolved_urls,
            &mut state,
            SubtitleCheckTrigger::Delayed,
            fast_timing(),
        )
        .await;
        assert_eq!(
            outcome,
            SwapOutcome::RetryIn {
                delay: fast_timing().recheck_delay,
                budgeted: false,
            },
            "re-entry waits for this visit to settle"
        );
        assert_eq!(
            *sub_adds.lock().unwrap(),
            0,
            "no sub-add on primary re-entry before its file-loaded"
        );

        let outcome = swap_subtitle_for_current_episode(
            &client,
            &playlist,
            &ep1,
            &resolved_urls,
            &mut state,
            SubtitleCheckTrigger::FileLoaded,
            fast_timing(),
        )
        .await;
        server_task.abort();
        assert_eq!(outcome, SwapOutcome::Continue);
        assert_eq!(
            *sub_adds.lock().unwrap(),
            1,
            "failed startup load rescued exactly once after re-entry \
             file-loaded"
        );
    }

    #[tokio::test]
    async fn subtitle_swap_switch_before_sub_remove_abandons_stale_check() {
        use serde_json::json;
        // E1 external startup, E2 inner, E3 auto. The user switches
        // E2 -> E3 after E2's removal track-list query but before its
        // sub-remove write: the stale check must abandon without
        // removing E2's track id (per-file, could name another track
        // in E3) or writing E2's sid; E3's queued file-loaded then
        // removes its own exact track and applies auto.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_external("http://h/ep1.ass");
        let mut ep2 = dummy_data("Show S1:E2", 0);
        ep2.sub = sub_inner(2);
        let ep3 = dummy_data("Show S1:E3", 0);
        let titles = ["Show S1:E1", "Show S1:E2", "Show S1:E3"];
        let mut track_queries = 0usize;

        let actions = run_subtitle_loop_mock(
            vec![ep1, ep2, ep3],
            true,
            fast_timing(),
            move |cmd, cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match (verb, cur) {
                    ("get_property", _) if arg1 == json!("playlist-pos") => {
                        (json!(cur), None, false, false)
                    }
                    ("get_property", _)
                        if arg1 == json!(format!("playlist/{cur}/title")) =>
                    {
                        (
                            json!(titles.get(cur).copied().unwrap_or("")),
                            None,
                            false,
                            false,
                        )
                    }
                    ("get_property", _) if arg1 == json!("track-list") => {
                        track_queries += 1;
                        match track_queries {
                            // E1 global-clear check.
                            1 => (
                                json!([{"id": 5, "type": "sub",
                                        "external": true,
                                        "external-filename":
                                            "http://h/ep1.ass",
                                        "selected": true}]),
                                None,
                                false,
                                false,
                            ),
                            // E1 plan-none re-check, already on E2's
                            // file: exact track present, no writes.
                            2 => (
                                json!([{"id": 3, "type": "sub",
                                        "external": true,
                                        "external-filename":
                                            "http://h/ep1.ass",
                                        "selected": true}]),
                                None,
                                false,
                                false,
                            ),
                            // E2 removal query; user switches to E3
                            // before the sub-remove write.
                            3 => (
                                json!([{"id": 3, "type": "sub",
                                        "external": true,
                                        "external-filename":
                                            "http://h/ep1.ass",
                                        "selected": true}]),
                                Some(2),
                                true,
                                false,
                            ),
                            // E3 removal query: its own exact track.
                            _ => (
                                json!([{"id": 7, "type": "sub",
                                        "external": true,
                                        "external-filename":
                                            "http://h/ep1.ass",
                                        "selected": true}]),
                                None,
                                false,
                                false,
                            ),
                        }
                    }
                    ("change-list", 0) => (json!(null), Some(1), true, false),
                    ("set_property", 2) if arg1 == json!("sid") => {
                        (json!(null), None, false, true)
                    }
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        assert_eq!(
            actions,
            vec![
                json!([
                    "change-list",
                    "sub-files",
                    "remove",
                    "http://h/ep1.ass"
                ]),
                json!(["sub-remove", 7]),
                json!(["set_property", "sid", "auto"]),
            ],
            "stale E2 check wrote nothing; E3 removed its own track"
        );
    }

    #[tokio::test]
    async fn subtitle_swap_switch_before_sid_write_abandons_stale_check() {
        use serde_json::json;
        // E1 inner, E2 inner, E3 auto, no external tracks to remove:
        // the only write is set sid. The user switches E2 -> E3 right
        // after E2's initial episode query, so the pre-write re-check
        // must abandon instead of landing E2's sid on E3; E3's queued
        // file-loaded then applies auto. Covers the Inner/None/Auto
        // sid path that never had the external form's wait.
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_inner(2);
        let mut ep2 = dummy_data("Show S1:E2", 0);
        ep2.sub = sub_inner(3);
        let ep3 = dummy_data("Show S1:E3", 0);
        let titles = ["Show S1:E1", "Show S1:E2", "Show S1:E3"];

        let actions = run_subtitle_loop_mock(
            vec![ep1, ep2, ep3],
            true,
            fast_timing(),
            move |cmd, cur| {
                let verb = cmd.first().and_then(|v| v.as_str()).unwrap_or("");
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match (verb, cur) {
                    ("get_property", _) if arg1 == json!("playlist-pos") => {
                        (json!(cur), None, false, false)
                    }
                    ("get_property", _)
                        if arg1 == json!(format!("playlist/{cur}/title")) =>
                    {
                        // Answer with the episode just queried, then
                        // advance: E1's initial check hands over to E2,
                        // and E2's check is already stale by write time.
                        let advance = match cur {
                            0 => Some(1),
                            1 => Some(2),
                            _ => None,
                        };
                        (
                            json!(titles.get(cur).copied().unwrap_or("")),
                            advance,
                            advance.is_some(),
                            false,
                        )
                    }
                    ("set_property", 2) if arg1 == json!("sid") => {
                        (json!(null), None, false, true)
                    }
                    _ => (json!(null), None, false, false),
                }
            },
        )
        .await;

        assert_eq!(
            actions,
            vec![json!(["set_property", "sid", "auto"])],
            "E2's sid never landed on E3"
        );
    }

    /// Direct-swap harness for the write-guard outcomes: E2 inner is
    /// planned, then an episode re-check either sees E3 (`changed`)
    /// or cannot resolve the episode at all (playlist-pos -1). With
    /// `after_write` the pre-write guard still sees E2 and the sid
    /// write succeeds; only the final pre-commit re-check sees the
    /// change. Returns the outcome, sid writes, and the state's
    /// applied title afterwards.
    async fn swap_write_guard_outcome(
        changed: bool,
        after_write: bool,
    ) -> (SwapOutcome, usize, Option<String>) {
        use serde_json::json;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (client_io, server_io) = tokio::io::duplex(8192);
        let (cr, cw) = tokio::io::split(client_io);
        let client = MpvClient::from_halves(Box::new(cr), Box::new(cw), None);
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_inner(2);
        let mut ep2 = dummy_data("Show S1:E2", 0);
        ep2.sub = sub_inner(3);
        let ep3 = dummy_data("Show S1:E3", 0);
        let mut playlist = HashMap::new();
        for ep in [&ep1, &ep2, &ep3] {
            playlist.insert(ep.media_title.clone(), ep.clone());
        }
        let resolved_urls = Mutex::new(HashMap::new());
        let sid_writes = Arc::new(Mutex::new(0usize));
        let sid_writes_clone = Arc::clone(&sid_writes);

        let server_task = tokio::spawn(async move {
            let (sr, mut sw) = tokio::io::split(server_io);
            let mut reader = BufReader::new(sr);
            let mut line = String::new();
            let mut pos_queries = 0usize;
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
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                let data = match verb {
                    "get_property" if arg1 == json!("playlist-pos") => {
                        pos_queries += 1;
                        // First query plans E2. The write guard sees
                        // E3/idle immediately, or — `after_write` —
                        // still sees E2 so the sid write lands and
                        // only the pre-commit re-check sees E3/idle.
                        if pos_queries == 1 || (after_write && pos_queries == 2)
                        {
                            json!(1)
                        } else if changed {
                            json!(2)
                        } else {
                            json!(-1)
                        }
                    }
                    "get_property" if arg1 == json!("playlist/1/title") => {
                        json!("Show S1:E2")
                    }
                    "get_property" if arg1 == json!("playlist/2/title") => {
                        json!("Show S1:E3")
                    }
                    "set_property" if arg1 == json!("sid") => {
                        *sid_writes_clone.lock().unwrap() += 1;
                        json!(null)
                    }
                    _ => json!(null),
                };
                let resp = format!(
                    "{}\n",
                    json!({ "request_id": id, "error": "success",
                            "data": data })
                );
                if sw.write_all(resp.as_bytes()).await.is_err() {
                    break;
                }
            }
        });

        let mut state = SubtitleSwapState::new(&ep1, true);
        let outcome = swap_subtitle_for_current_episode(
            &client,
            &playlist,
            &ep1,
            &resolved_urls,
            &mut state,
            SubtitleCheckTrigger::FileLoaded,
            fast_timing(),
        )
        .await;
        server_task.abort();
        let writes = *sid_writes.lock().unwrap();
        (outcome, writes, state.applied_title.clone())
    }

    #[tokio::test]
    async fn subtitle_swap_stale_write_guard_continues_without_budget() {
        // Confirmed switch before the sid write: StaleEpisode must
        // reach the swap loop as Continue (queued file-loaded plans
        // E3), not be swallowed into a budgeted failure re-check.
        let (outcome, sid_writes, applied) =
            swap_write_guard_outcome(true, false).await;
        assert_eq!(outcome, SwapOutcome::Continue);
        assert_eq!(sid_writes, 0, "E2's sid never landed on E3");
        assert_eq!(applied.as_deref(), Some("Show S1:E1"));
    }

    #[tokio::test]
    async fn subtitle_swap_unresolved_write_guard_schedules_recheck() {
        // Episode temporarily unresolvable (not proof of a switch):
        // the swap must schedule a delayed re-check instead of
        // abandoning as stale and stalling until the next event.
        let (outcome, sid_writes, applied) =
            swap_write_guard_outcome(false, false).await;
        assert_eq!(
            outcome,
            SwapOutcome::RetryIn {
                delay: fast_timing().recheck_delay,
                budgeted: true,
            }
        );
        assert_eq!(sid_writes, 0);
        assert_eq!(applied.as_deref(), Some("Show S1:E1"));
    }

    #[tokio::test]
    async fn subtitle_swap_switch_after_write_does_not_commit() {
        // The sid write lands on E2, then the user switches to E3
        // before the commit: the final presence re-check must keep
        // E2 uncommitted (applied title stays E1), or switching
        // back to E2 would plan `None` and keep the new load's
        // default subtitle. Continue, no budget consumed — the
        // queued file-loaded plans E3.
        let (outcome, sid_writes, applied) =
            swap_write_guard_outcome(true, true).await;
        assert_eq!(outcome, SwapOutcome::Continue);
        assert_eq!(sid_writes, 1, "sid write landed before the switch");
        assert_eq!(
            applied.as_deref(),
            Some("Show S1:E1"),
            "E2 not committed after switching away mid-check"
        );
    }

    #[tokio::test]
    async fn subtitle_swap_unresolved_after_write_defers_commit() {
        // Same window, but the final re-check cannot resolve the
        // episode: defer uncommitted to a budgeted re-check (which
        // re-applies idempotently) instead of committing blind.
        let (outcome, sid_writes, applied) =
            swap_write_guard_outcome(false, true).await;
        assert_eq!(
            outcome,
            SwapOutcome::RetryIn {
                delay: fast_timing().recheck_delay,
                budgeted: true,
            }
        );
        assert_eq!(sid_writes, 1, "sid write landed before the check");
        assert_eq!(
            applied.as_deref(),
            Some("Show S1:E1"),
            "E2 not committed while presence is unknown"
        );
    }

    /// Direct-swap harness for the wait-for-tracks outcomes: E2's
    /// external form waits on an empty `track-list` (file still
    /// opening), and the wait's episode re-check then sees E3
    /// (`changed`) or cannot resolve the episode (playlist-pos -1).
    async fn swap_wait_for_tracks_outcome(
        changed: bool,
    ) -> (SwapOutcome, usize) {
        use serde_json::json;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (client_io, server_io) = tokio::io::duplex(8192);
        let (cr, cw) = tokio::io::split(client_io);
        let client = MpvClient::from_halves(Box::new(cr), Box::new(cw), None);
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_inner(2);
        let mut ep2 = dummy_data("Show S1:E2", 0);
        ep2.sub = sub_external("http://h/ep2.ass");
        let ep3 = dummy_data("Show S1:E3", 0);
        let mut playlist = HashMap::new();
        for ep in [&ep1, &ep2, &ep3] {
            playlist.insert(ep.media_title.clone(), ep.clone());
        }
        let resolved_urls = Mutex::new(HashMap::new());
        let writes = Arc::new(Mutex::new(0usize));
        let writes_clone = Arc::clone(&writes);

        let server_task = tokio::spawn(async move {
            let (sr, mut sw) = tokio::io::split(server_io);
            let mut reader = BufReader::new(sr);
            let mut line = String::new();
            let mut pos_queries = 0usize;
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
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                let data = match verb {
                    "get_property" if arg1 == json!("playlist-pos") => {
                        pos_queries += 1;
                        // First query plans E2; the wait's re-check
                        // sees E3 (changed) or idle (unresolved).
                        if pos_queries == 1 {
                            json!(1)
                        } else if changed {
                            json!(2)
                        } else {
                            json!(-1)
                        }
                    }
                    "get_property" if arg1 == json!("playlist/1/title") => {
                        json!("Show S1:E2")
                    }
                    "get_property" if arg1 == json!("playlist/2/title") => {
                        json!("Show S1:E3")
                    }
                    // File still opening: no tracks yet.
                    "get_property" if arg1 == json!("track-list") => {
                        json!([])
                    }
                    "set_property" | "sub-add" | "sub-remove" => {
                        *writes_clone.lock().unwrap() += 1;
                        json!(null)
                    }
                    _ => json!(null),
                };
                let resp = format!(
                    "{}\n",
                    json!({ "request_id": id, "error": "success",
                            "data": data })
                );
                if sw.write_all(resp.as_bytes()).await.is_err() {
                    break;
                }
            }
        });

        let mut state = SubtitleSwapState::new(&ep1, true);
        // The wait re-checks the episode after one second; give it
        // a confirm window that reaches that check.
        let timing = SubtitleSwapTiming {
            confirm_poll: Duration::from_secs(2),
            ..fast_timing()
        };
        let outcome = swap_subtitle_for_current_episode(
            &client,
            &playlist,
            &ep1,
            &resolved_urls,
            &mut state,
            SubtitleCheckTrigger::FileLoaded,
            timing,
        )
        .await;
        server_task.abort();
        let writes = *writes.lock().unwrap();
        (outcome, writes)
    }

    #[tokio::test]
    async fn subtitle_swap_switch_while_waiting_for_tracks_continues() {
        // Confirmed switch during the track wait: Continue without
        // consuming the delayed-recheck budget, like every other
        // confirmed-switch path.
        let (outcome, writes) = swap_wait_for_tracks_outcome(true).await;
        assert_eq!(outcome, SwapOutcome::Continue);
        assert_eq!(writes, 0);
    }

    #[tokio::test]
    async fn subtitle_swap_unresolved_while_waiting_for_tracks_retries() {
        // Unresolvable during the track wait proves no switch:
        // budgeted re-check, not abandonment.
        let (outcome, writes) = swap_wait_for_tracks_outcome(false).await;
        assert_eq!(
            outcome,
            SwapOutcome::RetryIn {
                delay: fast_timing().recheck_delay,
                budgeted: true,
            }
        );
        assert_eq!(writes, 0);
    }

    #[tokio::test]
    async fn apply_external_timeout_confirms_via_track_list() {
        use serde_json::json;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        // sub-add is spawn-thread in mpv: the reply waits for the network
        // load. Simulate a reply slower than the client timeout while the
        // track actually appears; the loop must confirm via track-list
        // and not issue a duplicate sub-add.
        let (client_io, server_io) = tokio::io::duplex(8192);
        let (cr, cw) = tokio::io::split(client_io);
        let client = MpvClient::from_halves(Box::new(cr), Box::new(cw), None);
        let mut ep1 = dummy_data("Show S1:E1", 0);
        ep1.sub = sub_inner(2);
        let mut playlist = HashMap::new();
        playlist.insert(ep1.media_title.clone(), ep1.clone());
        let resolved_urls = Mutex::new(HashMap::new());
        let sub_adds = Arc::new(Mutex::new(0usize));
        let sub_adds_clone = Arc::clone(&sub_adds);

        let server_task = tokio::spawn(async move {
            let (sr, mut sw) = tokio::io::split(server_io);
            let mut reader = BufReader::new(sr);
            let mut line = String::new();
            let mut held_sub_add: Option<u64> = None;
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
                let arg1 = cmd.get(1).cloned().unwrap_or_default();
                match verb {
                    "get_property" if arg1 == json!("playlist-pos") => {
                        let resp = format!(
                            "{}\n",
                            json!({ "request_id": id, "error": "success",
                                    "data": json!(0) })
                        );
                        if sw.write_all(resp.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                    "get_property" if arg1 == json!("playlist/0/title") => {
                        let resp = format!(
                            "{}\n",
                            json!({ "request_id": id, "error": "success",
                                    "data": json!("Show S1:E1") })
                        );
                        if sw.write_all(resp.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                    "sub-add" => {
                        *sub_adds_clone.lock().unwrap() += 1;
                        // Hold the reply: mpv is still loading.
                        held_sub_add = Some(id);
                    }
                    "get_property" if arg1 == json!("track-list") => {
                        let data = if held_sub_add.is_some() {
                            json!([{"id": 4, "type": "sub", "external": true,
                                    "external-filename": "http://h/ep2.ass",
                                    "selected": true}])
                        } else {
                            // File loaded, exact track absent: absence
                            // is proven, sub-add may proceed.
                            json!([{"id": 1, "type": "video",
                                    "external": false,
                                    "selected": true}])
                        };
                        let resp = format!(
                            "{}\n",
                            json!({ "request_id": id, "error": "success",
                                    "data": data })
                        );
                        if sw.write_all(resp.as_bytes()).await.is_err() {
                            break;
                        }
                        if let Some(held) = held_sub_add.take() {
                            let resp = format!(
                                "{}\n",
                                json!({ "request_id": held,
                                        "error": "success",
                                        "data": json!(null) })
                            );
                            let _ = sw.write_all(resp.as_bytes()).await;
                        }
                    }
                    _ => {
                        let resp = format!(
                            "{}\n",
                            json!({ "request_id": id, "error": "success",
                                    "data": json!(null) })
                        );
                        if sw.write_all(resp.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });

        let timing = SubtitleSwapTiming {
            sub_add: Duration::from_millis(50),
            confirm_poll: Duration::from_secs(2),
            ..fast_timing()
        };
        let applied = apply_external_subtitle(
            &client,
            &playlist,
            &ep1,
            &resolved_urls,
            "http://h/ep2.ass",
            "Show S1:E1",
            timing,
        )
        .await
        .expect("no disconnect");
        server_task.abort();
        assert!(applied, "timed-out sub-add confirmed via track-list");
        assert_eq!(*sub_adds.lock().unwrap(), 1, "no duplicate sub-add");
    }
}
