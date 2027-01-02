//! WebView2 memory target level and activity coordination.
//!
//! Implements contract C2 from `optimize-gui-memory-without-compromise`:
//! the frontend reports its visibility/focus/minimized/interface-activity
//! state through the `report_ui_activity` command, and this module decides
//! the WebView2 memory usage target level and applies it on Windows.

use std::sync::LazyLock;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicBool, Ordering};

/// Additional Chromium arguments on Windows that disable unrelated browser
/// background subsystems. Must keep wry's default snapshot intact:
/// `--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection` and
/// `--autoplay-policy=no-user-gesture-required`.
#[cfg(target_os = "windows")]
pub const WINDOWS_ADDITIONAL_BROWSER_ARGS: &str = concat!(
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,",
    "OptimizationGuideModelDownloading,OptimizationHints,",
    "OptimizationTargetPrediction ",
    "--autoplay-policy=no-user-gesture-required ",
    "--disable-background-networking ",
    "--disable-component-update ",
    "--disable-sync ",
    "--disable-translate ",
    "--disable-default-apps"
);

/// Idle threshold before the focused-idle path switches to the low memory
/// target level (spec: 60-120 s, default 90 s).
pub const FOCUS_IDLE_THRESHOLD: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryTargetLevel {
    Normal,
    Low,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiActivity {
    pub visible: bool,
    pub focused: bool,
    pub minimized: bool,
    pub interface_active: bool,
    pub user_input: bool,
}

impl UiActivity {
    fn idle_eligible(&self) -> bool {
        self.visible
            && self.focused
            && !self.minimized
            && !self.interface_active
    }
}

/// Tracks the last reported UI activity and derives the WebView2 target level.
#[derive(Debug)]
pub struct ActivityTracker {
    visible: bool,
    focused: bool,
    minimized: bool,
    interface_active: bool,
    last_activity: Instant,
}

impl ActivityTracker {
    pub fn new(now: Instant) -> Self {
        Self {
            visible: true,
            focused: true,
            minimized: false,
            // Conservative until the frontend reports its real state so a
            // missing report can never trigger focused-idle low memory.
            interface_active: true,
            last_activity: now,
        }
    }

    /// Apply one frontend report and return the resulting target level.
    pub fn observe(
        &mut self,
        activity: UiActivity,
        now: Instant,
    ) -> MemoryTargetLevel {
        let was_idle_eligible = self.idle_eligible();
        let now_idle_eligible = activity.idle_eligible();
        if activity.user_input || !now_idle_eligible || !was_idle_eligible {
            self.last_activity = now;
        }
        self.visible = activity.visible;
        self.focused = activity.focused;
        self.minimized = activity.minimized;
        self.interface_active = activity.interface_active;
        self.level_at(now)
    }

    /// Target level for the tracked state at `now` without mutating it.
    pub fn level_at(&self, now: Instant) -> MemoryTargetLevel {
        if !self.visible || self.minimized || !self.focused {
            return MemoryTargetLevel::Low;
        }
        if !self.interface_active
            && now.saturating_duration_since(self.last_activity)
                >= FOCUS_IDLE_THRESHOLD
        {
            return MemoryTargetLevel::Low;
        }
        MemoryTargetLevel::Normal
    }

    fn idle_eligible(&self) -> bool {
        self.visible
            && self.focused
            && !self.minimized
            && !self.interface_active
    }
}

/// Per-window state bound to a window generation.
///
/// The main window is destroyed in lightweight mode and recreated
/// under the same label on reopen. A late `Destroyed` event (or a
/// queued apply) from the previous window must not clear the new
/// window's `alive`/`applied` bookkeeping — that left the target
/// stuck at `Normal` forever because the monitor saw the window
/// as dead. Every creation mints a fresh generation; destruction
/// and apply completion only take effect for the generation they
/// belong to (captured by the per-window event handler and the
/// scheduled apply, respectively).
struct SharedState {
    generation: u64,
    alive: bool,
    tracker: ActivityTracker,
    host_hidden: bool,
    applied: Option<MemoryTargetLevel>,
}

impl SharedState {
    fn new(now: Instant) -> Self {
        Self {
            generation: 0,
            alive: false,
            tracker: ActivityTracker::new(now),
            host_hidden: false,
            applied: Some(MemoryTargetLevel::Normal),
        }
    }

    /// Register a freshly created window and return its generation.
    fn window_created(&mut self, now: Instant) -> u64 {
        self.generation = self.generation.saturating_add(1);
        self.alive = true;
        self.tracker = ActivityTracker::new(now);
        self.host_hidden = false;
        self.applied = Some(MemoryTargetLevel::Normal);
        self.generation
    }

    /// Register destruction of `generation`. Returns `false` (and
    /// changes nothing) when a newer window has already replaced
    /// it or it was already destroyed.
    fn window_destroyed(&mut self, generation: u64) -> bool {
        if generation != self.generation || !self.alive {
            return false;
        }
        self.alive = false;
        self.host_hidden = false;
        self.applied = None;
        true
    }

    #[cfg(any(target_os = "windows", test))]
    fn is_current(&self, generation: u64) -> bool {
        generation == self.generation && self.alive
    }

    /// Record `level` as applied, only if the window it was
    /// applied to is still the live one.
    #[cfg(any(target_os = "windows", test))]
    fn mark_applied(&mut self, generation: u64, level: MemoryTargetLevel) {
        if self.is_current(generation) {
            self.applied = Some(level);
        }
    }
}

static SHARED: LazyLock<Mutex<SharedState>> =
    LazyLock::new(|| Mutex::new(SharedState::new(Instant::now())));

fn lock_shared() -> std::sync::MutexGuard<'static, SharedState> {
    SHARED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Handle a frontend activity report. Applies an immediate level transition
/// on Windows when the effective state can change; skips cross-thread dispatch
/// when already at `Normal` and the new report stays `Normal` (e.g. throttled
/// `pointermove` while actively using the window).
///
/// While the host considers the window hidden (`host_hidden`), late in-flight
/// frontend reports cannot flip `visible` back to `true`.
pub fn report_activity(app: &tauri::AppHandle, activity: UiActivity) {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, activity);
    }

    #[cfg(target_os = "windows")]
    {
        let should_dispatch = {
            let mut shared = lock_shared();
            let clamped = apply_host_hidden(activity, shared.host_hidden);
            let now = Instant::now();
            let next_level = shared.tracker.observe(clamped, now);
            should_dispatch_on_report(shared.applied, next_level)
        };
        if should_dispatch {
            schedule_apply(app);
        }
    }
}

#[cfg(any(target_os = "windows", test))]
fn apply_host_hidden(activity: UiActivity, host_hidden: bool) -> UiActivity {
    if host_hidden {
        UiActivity {
            visible: false,
            ..activity
        }
    } else {
        activity
    }
}

/// Immediately mark the window hidden and request the low memory target level
/// from the host side (without waiting for WebView focus/visibility events).
pub fn on_window_hidden(app: &tauri::AppHandle) {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = app;
    }

    #[cfg(target_os = "windows")]
    {
        let should_dispatch = {
            let mut shared = lock_shared();
            shared.host_hidden = true;
            shared.tracker.visible = false;
            let now = Instant::now();
            let next_level = shared.tracker.level_at(now);
            should_dispatch_on_report(shared.applied, next_level)
        };
        if should_dispatch {
            schedule_apply(app);
        }
    }
}

/// Symmetric host-side restore called when `show_main_window` reveals or
/// unminimizes the window so the WebView cannot stay stuck at `Low` if no
/// subsequent non-deduplicated frontend report arrives.
pub fn on_window_shown(app: &tauri::AppHandle) {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = app;
    }

    #[cfg(target_os = "windows")]
    {
        let should_dispatch = {
            let mut shared = lock_shared();
            shared.host_hidden = false;
            let now = Instant::now();
            shared.tracker.visible = true;
            shared.tracker.minimized = false;
            shared.tracker.last_activity = now;
            let next_level = shared.tracker.level_at(now);
            should_dispatch_on_report(shared.applied, next_level)
        };
        if should_dispatch {
            schedule_apply(app);
        }
    }
}

#[cfg(any(target_os = "windows", test))]
fn should_dispatch_on_report(
    applied: Option<MemoryTargetLevel>,
    next_level: MemoryTargetLevel,
) -> bool {
    applied != Some(next_level)
}

/// Start the periodic (1 s) reevaluation loop that catches the focused-idle
/// threshold without any frontend timer. No-op on non-Windows platforms.
pub fn spawn_monitor(app: tauri::AppHandle) {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = app;
    }

    #[cfg(target_os = "windows")]
    {
        tauri::async_runtime::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            interval.set_missed_tick_behavior(
                tokio::time::MissedTickBehavior::Skip,
            );
            loop {
                interval.tick().await;
                evaluate(&app);
            }
        });
    }
}

#[cfg(target_os = "windows")]
fn evaluate(app: &tauri::AppHandle) {
    schedule_apply(app);
}

/// Queue a level evaluation on the UI thread. `with_webview` runs inline when
/// called from the main thread but only enqueues when called from a worker, so
/// the desired level is resolved and the COM call + `applied` bookkeeping are
/// all performed inside the main-thread task (FIFO with inline reports) to
/// keep the actual WebView2 level and `applied` in lock-step.
#[cfg(target_os = "windows")]
fn schedule_apply(app: &tauri::AppHandle) {
    if !should_schedule_apply(
        lock_shared().alive,
        LEVEL_API_UNSUPPORTED.load(Ordering::Acquire),
    ) {
        return;
    }
    let app_for_main = app.clone();
    let _ = app.run_on_main_thread(move || {
        // Resolve generation, desired level, and applied state in
        // one lock hold so the apply below is bound to the window
        // generation it was decided for.
        let (generation, level) = {
            let shared = lock_shared();
            if !should_schedule_apply(
                shared.alive,
                LEVEL_API_UNSUPPORTED.load(Ordering::Acquire),
            ) {
                return;
            }
            (shared.generation, shared.tracker.level_at(Instant::now()))
        };
        if lock_shared().applied == Some(level) {
            return;
        }
        apply_target_level(&app_for_main, generation, level);
    });
}

#[cfg(any(target_os = "windows", test))]
fn should_schedule_apply(window_alive: bool, api_unsupported: bool) -> bool {
    window_alive && !api_unsupported
}

/// Reset per-window state right after the main window is created
/// and return the new window's generation. A fresh WebView starts
/// at the normal level, and no report exists for it yet. The
/// caller binds the generation into that window's own event
/// handler so its `Destroyed` event can never be mistaken for a
/// successor window's.
pub fn on_window_created(window: &tauri::WebviewWindow) -> u64 {
    let generation = lock_shared().window_created(Instant::now());

    #[cfg(target_os = "windows")]
    {
        LEVEL_API_UNSUPPORTED.store(false, Ordering::Release);
        configure_webview_settings(window);
    }

    #[cfg(not(target_os = "windows"))]
    let _ = window;

    generation
}

/// Forget the applied level once the WebView of `generation` is
/// destroyed so the next window applies the target level from
/// scratch. A stale generation (a late `Destroyed` from a window
/// already replaced) changes nothing and returns `false`.
pub fn on_window_destroyed(generation: u64) -> bool {
    lock_shared().window_destroyed(generation)
}

#[cfg(test)]
mod ordering_tests {
    use super::*;

    #[test]
    fn idle_transition_only_happens_after_threshold_and_activity_resets() {
        let t0 = Instant::now();
        let mut tracker = ActivityTracker::new(t0);
        let idle = UiActivity {
            visible: true,
            focused: true,
            minimized: false,
            interface_active: false,
            user_input: false,
        };
        assert_eq!(tracker.observe(idle, t0), MemoryTargetLevel::Normal);
        // A worker-side monitor tick at 90s observes Low...
        assert_eq!(
            tracker.level_at(t0 + Duration::from_secs(90)),
            MemoryTargetLevel::Low
        );
        // ...but a later inline input report must be able to bring it back:
        // the desired level is resolved when the main-thread task runs.
        let input = UiActivity {
            user_input: true,
            ..idle
        };
        assert_eq!(
            tracker.observe(input, t0 + Duration::from_secs(91)),
            MemoryTargetLevel::Normal
        );
        // The input at 91s restarted the idle clock: still Normal
        // just before 91+90s, Low once that threshold passes.
        assert_eq!(
            tracker.level_at(t0 + Duration::from_secs(180)),
            MemoryTargetLevel::Normal
        );
        assert_eq!(
            tracker.level_at(t0 + Duration::from_secs(181)),
            MemoryTargetLevel::Low
        );
    }
}

/// Frontend activity report command (contract C2). JavaScript passes
/// camelCase keys (`interfaceActive`, `userInput`) which Tauri maps to the
/// snake_case parameters below.
#[tauri::command]
pub fn report_ui_activity(
    app: tauri::AppHandle,
    visible: bool,
    focused: bool,
    minimized: bool,
    interface_active: bool,
    user_input: bool,
) {
    #[cfg(target_os = "windows")]
    report_activity(
        &app,
        UiActivity {
            visible,
            focused,
            minimized,
            interface_active,
            user_input,
        },
    );

    #[cfg(not(target_os = "windows"))]
    let _ = (
        app,
        visible,
        focused,
        minimized,
        interface_active,
        user_input,
    );
}

// ── Windows WebView2 integration ──────────────────────────────────────────────

#[cfg(target_os = "windows")]
static LEVEL_API_UNSUPPORTED: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "windows")]
static WARNED_CORE_WEBVIEW: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "windows")]
static WARNED_SETTINGS: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "windows")]
static WARNED_SETTINGS4: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "windows")]
static WARNED_LEVEL_INTERFACE: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "windows")]
static WARNED_LEVEL_APPLY: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "windows")]
fn warn_once(flag: &AtomicBool, message: &str, error: &dyn std::fmt::Display) {
    if !flag.swap(true, Ordering::Relaxed) {
        tracing::warn!(error = %error, "{message}");
    }
}

/// Disable unrelated WebView2 settings (general autofill, password autosave)
/// on the freshly created main webview. Capability-checked; failures are
/// non-fatal and logged once.
#[cfg(target_os = "windows")]
fn configure_webview_settings(window: &tauri::WebviewWindow) {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Settings4;
    use windows::core::Interface as _;

    let result = window.with_webview(|webview| {
        let controller = webview.controller();
        let core = match unsafe { controller.CoreWebView2() } {
            Ok(core) => core,
            Err(e) => {
                warn_once(
                    &WARNED_CORE_WEBVIEW,
                    "WebView2 CoreWebView2 unavailable; settings not applied",
                    &e,
                );
                return;
            }
        };
        let settings = match unsafe { core.Settings() } {
            Ok(settings) => settings,
            Err(e) => {
                warn_once(
                    &WARNED_SETTINGS,
                    "WebView2 Settings unavailable; settings not applied",
                    &e,
                );
                return;
            }
        };
        // Spell check has no WebView2 settings API in webview2-com 0.38.2
        // (recorded as N/A). General autofill and password autosave are
        // available from Settings4; older runtimes fail the cast harmlessly.
        match settings.cast::<ICoreWebView2Settings4>() {
            Ok(settings4) => {
                if let Err(e) =
                    unsafe { settings4.SetIsGeneralAutofillEnabled(false) }
                {
                    warn_once(
                        &WARNED_SETTINGS4,
                        "WebView2 SetIsGeneralAutofillEnabled failed",
                        &e,
                    );
                }
                if let Err(e) =
                    unsafe { settings4.SetIsPasswordAutosaveEnabled(false) }
                {
                    warn_once(
                        &WARNED_SETTINGS4,
                        "WebView2 SetIsPasswordAutosaveEnabled failed",
                        &e,
                    );
                }
            }
            Err(e) => warn_once(
                &WARNED_SETTINGS4,
                "WebView2 Settings4 unavailable; autofill/password autosave not disabled",
                &e,
            ),
        }
    });
    if let Err(e) = result {
        tracing::debug!(
            error = %e,
            "with_webview unavailable; WebView2 settings not applied"
        );
    }
}

#[cfg(target_os = "windows")]
fn apply_level_to_controller(
    controller: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller,
    generation: u64,
    level: MemoryTargetLevel,
) -> bool {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL, ICoreWebView2_19,
    };
    use windows::core::Interface as _;

    let core = match unsafe { controller.CoreWebView2() } {
        Ok(core) => core,
        Err(e) => {
            warn_once(
                &WARNED_CORE_WEBVIEW,
                "WebView2 CoreWebView2 unavailable; memory target level not applied",
                &e,
            );
            return false;
        }
    };
    let core19 = match core.cast::<ICoreWebView2_19>() {
        Ok(core19) => core19,
        Err(e) => {
            // Only the live window's failure may disable the API
            // for the session; a late failure from a replaced
            // window must not stick the new one at Normal.
            if lock_shared().is_current(generation) {
                LEVEL_API_UNSUPPORTED.store(true, Ordering::Release);
            }
            warn_once(
                &WARNED_LEVEL_INTERFACE,
                "WebView2 ICoreWebView2_19 unavailable; memory target level not applied",
                &e,
            );
            return false;
        }
    };
    let target = match level {
        MemoryTargetLevel::Low => COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
        MemoryTargetLevel::Normal => {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
        }
    };
    if let Err(e) = unsafe { core19.SetMemoryUsageTargetLevel(target) } {
        warn_once(
            &WARNED_LEVEL_APPLY,
            "WebView2 SetMemoryUsageTargetLevel failed",
            &e,
        );
        return false;
    }
    true
}

#[cfg(target_os = "windows")]
fn apply_target_level(
    app: &tauri::AppHandle,
    generation: u64,
    level: MemoryTargetLevel,
) {
    use tauri::Manager as _;

    if !lock_shared().is_current(generation) {
        return;
    }
    let Some(window) = app.get_webview_window(crate::MAIN_WINDOW_LABEL) else {
        return;
    };
    if let Err(e) = window.with_webview(move |webview| {
        if apply_level_to_controller(webview.controller(), generation, level) {
            lock_shared().mark_applied(generation, level);
        }
    }) {
        // The window may be mid-destroy; skipping is expected, not fatal.
        tracing::debug!(
            error = %e,
            "with_webview unavailable; memory target level skipped"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn activity(
        visible: bool,
        focused: bool,
        minimized: bool,
        interface_active: bool,
        user_input: bool,
    ) -> UiActivity {
        UiActivity {
            visible,
            focused,
            minimized,
            interface_active,
            user_input,
        }
    }

    #[test]
    fn unfocused_hidden_and_minimized_go_low_immediately() {
        let t0 = Instant::now();
        let mut tracker = ActivityTracker::new(t0);

        assert_eq!(
            tracker.observe(activity(true, true, false, true, false), t0),
            MemoryTargetLevel::Normal
        );

        assert_eq!(
            tracker.observe(activity(false, true, false, true, false), t0),
            MemoryTargetLevel::Low
        );
        assert_eq!(
            tracker.observe(activity(true, true, false, true, false), t0),
            MemoryTargetLevel::Normal
        );

        assert_eq!(
            tracker.observe(activity(true, false, false, true, false), t0),
            MemoryTargetLevel::Low
        );
        assert_eq!(
            tracker.observe(activity(true, true, false, true, false), t0),
            MemoryTargetLevel::Normal
        );

        assert_eq!(
            tracker.observe(activity(true, true, true, true, false), t0),
            MemoryTargetLevel::Low
        );
        assert_eq!(
            tracker.observe(activity(true, true, false, true, false), t0),
            MemoryTargetLevel::Normal
        );
    }

    #[test]
    fn focused_idle_goes_low_only_after_threshold() {
        let t0 = Instant::now();
        let mut tracker = ActivityTracker::new(t0);

        assert_eq!(
            tracker.observe(activity(true, true, false, false, false), t0),
            MemoryTargetLevel::Normal
        );
        assert_eq!(
            tracker.level_at(t0 + Duration::from_secs(89)),
            MemoryTargetLevel::Normal
        );
        assert_eq!(
            tracker.level_at(t0 + Duration::from_secs(90)),
            MemoryTargetLevel::Low
        );
        // Same state reported without input must not restart the idle clock.
        assert_eq!(
            tracker.observe(
                activity(true, true, false, false, false),
                t0 + Duration::from_secs(100)
            ),
            MemoryTargetLevel::Low
        );
        // Any user input resets the idle clock and returns to normal at once.
        assert_eq!(
            tracker.observe(
                activity(true, true, false, false, true),
                t0 + Duration::from_secs(100)
            ),
            MemoryTargetLevel::Normal
        );
        assert_eq!(
            tracker.level_at(t0 + Duration::from_secs(189)),
            MemoryTargetLevel::Normal
        );
        assert_eq!(
            tracker.level_at(t0 + Duration::from_secs(190)),
            MemoryTargetLevel::Low
        );
    }

    #[test]
    fn interface_active_blocks_idle_and_restarts_timer() {
        let t0 = Instant::now();
        let mut tracker = ActivityTracker::new(t0);

        assert_eq!(
            tracker.observe(activity(true, true, false, true, false), t0),
            MemoryTargetLevel::Normal
        );
        assert_eq!(
            tracker.level_at(t0 + Duration::from_secs(200)),
            MemoryTargetLevel::Normal
        );
        // Activity ends: the idle countdown must start from this report.
        let t1 = t0 + Duration::from_secs(200);
        assert_eq!(
            tracker.observe(activity(true, true, false, false, false), t1),
            MemoryTargetLevel::Normal
        );
        assert_eq!(
            tracker.level_at(t1 + Duration::from_secs(89)),
            MemoryTargetLevel::Normal
        );
        assert_eq!(
            tracker.level_at(t1 + Duration::from_secs(90)),
            MemoryTargetLevel::Low
        );
        // Activity resuming while in low level returns to normal immediately.
        let t2 = t1 + Duration::from_secs(120);
        assert_eq!(
            tracker.observe(activity(true, true, false, true, false), t2),
            MemoryTargetLevel::Normal
        );
    }

    #[test]
    fn host_hidden_clamps_in_flight_visible_reports_to_low() {
        let t0 = Instant::now();
        let mut tracker = ActivityTracker::new(t0);
        let in_flight = activity(true, true, false, true, true);
        let clamped = apply_host_hidden(in_flight, true);
        assert_eq!(tracker.observe(clamped, t0), MemoryTargetLevel::Low);
        let restored = apply_host_hidden(in_flight, false);
        assert_eq!(tracker.observe(restored, t0), MemoryTargetLevel::Normal);
    }

    #[test]
    fn dispatch_skips_redundant_normal_reports_and_dispatches_transitions() {
        assert!(!should_dispatch_on_report(
            Some(MemoryTargetLevel::Normal),
            MemoryTargetLevel::Normal
        ));
        assert!(!should_dispatch_on_report(
            Some(MemoryTargetLevel::Low),
            MemoryTargetLevel::Low
        ));
        assert!(should_dispatch_on_report(
            Some(MemoryTargetLevel::Normal),
            MemoryTargetLevel::Low
        ));
        assert!(should_dispatch_on_report(
            Some(MemoryTargetLevel::Low),
            MemoryTargetLevel::Normal
        ));
        assert!(should_dispatch_on_report(None, MemoryTargetLevel::Normal));
        assert!(should_dispatch_on_report(None, MemoryTargetLevel::Low));
    }

    #[test]
    fn late_destroyed_from_replaced_window_does_not_hurt_successor() {
        let t0 = Instant::now();
        let mut shared = SharedState::new(t0);
        let first = shared.window_created(t0);
        shared.mark_applied(first, MemoryTargetLevel::Low);
        assert_eq!(shared.applied, Some(MemoryTargetLevel::Low));

        // Lightweight destroy, then reopen creates the successor
        // before the first window's Destroyed event is delivered.
        let second = shared.window_created(t0);
        assert_ne!(first, second);
        assert!(shared.alive);
        assert_eq!(shared.applied, Some(MemoryTargetLevel::Normal));

        // The late Destroyed is stale: successor stays alive at
        // its own applied level, so the monitor keeps evaluating
        // instead of sticking at Normal with a dead flag.
        assert!(!shared.window_destroyed(first));
        assert!(shared.alive);
        assert_eq!(shared.applied, Some(MemoryTargetLevel::Normal));
        assert!(shared.is_current(second));

        // A late apply completion for the old window likewise
        // cannot mark the successor as Low.
        shared.mark_applied(first, MemoryTargetLevel::Low);
        assert_eq!(shared.applied, Some(MemoryTargetLevel::Normal));

        // The successor's own destruction still registers, once.
        assert!(shared.window_destroyed(second));
        assert!(!shared.alive);
        assert_eq!(shared.applied, None);
        assert!(!shared.window_destroyed(second));
    }

    #[test]
    fn schedule_apply_skips_when_window_absent_or_api_unsupported() {
        assert!(!should_schedule_apply(false, false));
        assert!(!should_schedule_apply(false, true));
        assert!(!should_schedule_apply(true, true));
        assert!(should_schedule_apply(true, false));
    }

    #[test]
    fn returning_from_hidden_or_minimized_restarts_idle_timer() {
        let t0 = Instant::now();
        let mut tracker = ActivityTracker::new(t0);

        assert_eq!(
            tracker.observe(activity(true, true, false, false, false), t0),
            MemoryTargetLevel::Normal
        );
        let t1 = t0 + Duration::from_secs(300);
        assert_eq!(
            tracker.observe(activity(false, true, false, false, false), t1),
            MemoryTargetLevel::Low
        );
        // Restoring visibility/focus must immediately return to normal even
        // though a long time passed since the last input.
        let t2 = t1 + Duration::from_secs(1);
        assert_eq!(
            tracker.observe(activity(true, true, false, false, false), t2),
            MemoryTargetLevel::Normal
        );
        assert_eq!(
            tracker.level_at(t2 + Duration::from_secs(89)),
            MemoryTargetLevel::Normal
        );
        assert_eq!(
            tracker.level_at(t2 + Duration::from_secs(90)),
            MemoryTargetLevel::Low
        );
    }
}
