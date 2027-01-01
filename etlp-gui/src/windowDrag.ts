import { invoke } from "@tauri-apps/api/core";

/** Squared 4px movement threshold before a press becomes a window drag. */
const DRAG_START_DISTANCE_SQ = 16;

/**
 * Arm a frameless-window drag from a `mousedown` event and only invoke
 * `startDragging()` once the pointer moves past a small threshold while the
 * primary button is still held.
 *
 * Invoking a native drag directly inside `mousedown` races the async IPC:
 * a quick click or the first half of a double-click can release the button
 * before Windows receives the request. On Windows that leaves tao's internal
 * `dragging` flag latched or the window stuck following the cursor. The
 * backend command re-checks the real button state on the main thread before
 * starting the move loop, so released presses are ignored safely.
 */
export function armWindowDrag(
    clientX: number,
    clientY: number,
    onStart?: () => void,
): void {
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
        if (dx * dx + dy * dy >= DRAG_START_DISTANCE_SQ) {
            cleanup();
            onStart?.();
            void invoke("start_window_drag");
        }
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", cleanup);
    window.addEventListener("blur", cleanup);
}
