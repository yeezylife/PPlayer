import { invoke } from "@tauri-apps/api/core";

/** Default 4px movement threshold on blank window chrome. */
export const DRAG_START_DISTANCE_PX = 4;

/** Higher 10px movement threshold on nav buttons so quick clicks never misfire. */
export const NAV_DRAG_START_DISTANCE_PX = 10;

/**
 * Arm a frameless-window drag from a `mousedown` event and only invoke
 * `startDragging()` once the pointer moves past a movement threshold while the
 * primary button is still held.
 *
 * Invoking a native drag directly inside `mousedown` races the async IPC:
 * a quick click or the first half of a double-click can release the button
 * before Windows receives the request. On Windows the backend command re-checks
 * the real physical primary button state on the UI thread immediately before
 * starting the move loop, so released presses are ignored safely.
 */
export function armWindowDrag(
    clientX: number,
    clientY: number,
    onStart?: () => void,
    thresholdPx = DRAG_START_DISTANCE_PX,
): void {
    const thresholdSq = thresholdPx * thresholdPx;
    let active = true;
    const cleanup = () => {
        if (!active) return;
        active = false;
        window.removeEventListener("mousemove", onMove);
        window.removeEventListener("mouseup", cleanup);
        window.removeEventListener("blur", cleanup);
    };
    const onMove = (moveEvent: MouseEvent) => {
        if ((moveEvent.buttons & 1) === 0) {
            cleanup();
            return;
        }
        const dx = moveEvent.clientX - clientX;
        const dy = moveEvent.clientY - clientY;
        if (dx * dx + dy * dy >= thresholdSq) {
            cleanup();
            onStart?.();
            void invoke("start_window_drag");
        }
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", cleanup);
    window.addEventListener("blur", cleanup);
}

/** How long after a nav drag ends its trailing click is suppressed. */
export const NAV_DRAG_CLICK_SUPPRESS_MS = 300;

export interface DragClickSuppressor {
    /** A window drag that started on a nav tab crossed its threshold. */
    dragStarted: () => void;
    /**
     * Whether this nav click is the trailing click of that drag
     * (and must not switch section). Consumes the suppression.
     */
    shouldSuppressClick: () => boolean;
}

/**
 * Suppress the click that trails a nav-tab window drag, however
 * long the drag lasted. Timing the window from drag *start*
 * (the previous `Date.now() - dragStart < 300` test) let a drag
 * held past 300ms and released back on the same tab switch
 * section on release. The window therefore runs from drag
 * *end*: while the drag is still awaiting its release, a click
 * with no intervening mousedown can only be that drag's
 * trailing click (the OS move loop may swallow the mouseup
 * itself but still dispatch the click), and once the release
 * is observed the click is suppressed for
 * `NAV_DRAG_CLICK_SUPPRESS_MS` after it.
 *
 * A fresh mousedown disarms the awaiting-release state: any
 * click after it belongs to the new press, so a release the
 * webview never saw (button let go outside the window) cannot
 * suppress the next genuine click. A mousemove reporting no
 * buttons held likewise proves the release already happened
 * and starts the post-release window from there, bounding how
 * long a missed release can linger. The post-release window
 * is likewise cancelled by a fresh mousedown: releasing the
 * drag off-tab and immediately pressing another tab is a
 * genuine click, not the drag's trailing click (which has no
 * intervening mousedown), so it must not be swallowed just
 * because it lands inside the window.
 */
export function createDragClickSuppressor(
    now: () => number = Date.now,
): DragClickSuppressor {
    let awaitingRelease = false;
    let suppressUntil = 0;

    const disarm = () => {
        awaitingRelease = false;
        window.removeEventListener("mouseup", onRelease, true);
        window.removeEventListener("mousedown", onNewPress, true);
        window.removeEventListener("mousemove", onMove, true);
        window.removeEventListener("blur", onBlur);
    };
    // Post-release: only the mousedown watcher stays armed, so
    // a fresh press inside the window cancels the suppression
    // instead of having its click swallowed. It removes itself
    // on that press, on blur, when the suppression is consumed,
    // or when the next drag starts; if none of those happen it
    // lingers harmlessly past expiry and clears an already-dead
    // window on the next press.
    const clearPostRelease = () => {
        suppressUntil = 0;
        window.removeEventListener("mousedown", onPostReleasePress, true);
        window.removeEventListener("blur", onPostReleasePress);
    };
    const onPostReleasePress = () => {
        clearPostRelease();
    };
    const onRelease = () => {
        disarm();
        suppressUntil = now() + NAV_DRAG_CLICK_SUPPRESS_MS;
        window.addEventListener("mousedown", onPostReleasePress, true);
        window.addEventListener("blur", onPostReleasePress);
    };
    const onNewPress = () => {
        disarm();
        clearPostRelease();
    };
    const onMove = (event: MouseEvent) => {
        if ((event.buttons & 1) === 0) onRelease();
    };
    const onBlur = () => {
        // No trailing click follows a blur; just do not linger
        // armed into the next focused press.
        disarm();
        clearPostRelease();
    };

    return {
        dragStarted: () => {
            disarm();
            clearPostRelease();
            awaitingRelease = true;
            // Capture, so the release is stamped before the
            // trailing click it precedes reaches the tab.
            window.addEventListener("mouseup", onRelease, true);
            window.addEventListener("mousedown", onNewPress, true);
            window.addEventListener("mousemove", onMove, true);
            window.addEventListener("blur", onBlur);
        },
        shouldSuppressClick: () => {
            if (awaitingRelease) {
                disarm();
                clearPostRelease();
                return true;
            }
            if (now() < suppressUntil) {
                clearPostRelease();
                return true;
            }
            return false;
        },
    };
}
