import { useSyncExternalStore } from "react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";

const MINIMIZED_QUERY_DEBOUNCE_MS = 150;

export interface WindowActivityState {
    focused: boolean;
    minimized: boolean;
    /**
     * Document visibility AND native window visibility: hiding
     * to the tray does not reliably flip `document.hidden` in
     * WebView2, so the backend's `main-window-visibility` event
     * (and an `isVisible()` seed) gate this too. Polling keyed
     * on it pauses in the tray instead of running unseen.
     */
    documentVisible: boolean;
}

function readDocumentVisible(): boolean {
    if (typeof document === "undefined") return true;
    return !document.hidden;
}

function safeUnlisten(unlisten: (() => void) | undefined): void {
    if (!unlisten) return;
    try {
        unlisten();
    } catch {
        /* ignore */
    }
}

let snapshot: WindowActivityState = {
    focused: true,
    minimized: false,
    documentVisible: readDocumentVisible(),
};
const listeners = new Set<() => void>();
let cleanupTracking: (() => void) | null = null;

function notify(): void {
    for (const listener of listeners) listener();
}

function updateSnapshot(patch: Partial<WindowActivityState>): void {
    const nextFocused = patch.focused ?? snapshot.focused;
    const nextMinimized = patch.minimized ?? snapshot.minimized;
    const nextVisible = patch.documentVisible ?? snapshot.documentVisible;
    if (
        nextFocused === snapshot.focused &&
        nextMinimized === snapshot.minimized &&
        nextVisible === snapshot.documentVisible
    ) {
        return;
    }
    snapshot = {
        focused: nextFocused,
        minimized: nextMinimized,
        documentVisible: nextVisible,
    };
    notify();
}

function startTracking(): () => void {
    let cancelled = false;
    let unlistenFocus: (() => void) | undefined;
    let unlistenResize: (() => void) | undefined;
    let unlistenMove: (() => void) | undefined;
    let unlistenVisibility: (() => void) | undefined;
    let queryTimer: ReturnType<typeof setTimeout> | null = null;
    // Native (tray hide/show, minimize) visibility, ANDed with
    // document visibility into the snapshot's documentVisible.
    let nativeVisible = true;
    const applyVisible = () => {
        updateSnapshot({
            documentVisible: nativeVisible && readDocumentVisible(),
        });
    };
    // Per-field event epochs: an async seed query that resolves
    // after a newer event for the same field must not overwrite
    // it with the pre-event value (the snapshot would then sit
    // wrong until the next event, which may never come).
    let focusEpoch = 0;
    let minimizedEpoch = 0;
    let visibilityEpoch = 0;

    const currentVisible = readDocumentVisible();
    if (
        snapshot.focused !== true ||
        snapshot.minimized !== false ||
        snapshot.documentVisible !== currentVisible
    ) {
        snapshot = {
            focused: true,
            minimized: false,
            documentVisible: currentVisible,
        };
        notify();
    }

    const onVisibilityChange = () => {
        if (!cancelled) applyVisible();
    };
    if (typeof document !== "undefined") {
        document.addEventListener("visibilitychange", onVisibilityChange);
    }

    const clearQueryTimer = () => {
        if (queryTimer !== null) {
            clearTimeout(queryTimer);
            queryTimer = null;
        }
    };

    const cleanup = () => {
        cancelled = true;
        clearQueryTimer();
        if (typeof document !== "undefined") {
            document.removeEventListener("visibilitychange", onVisibilityChange);
        }
        safeUnlisten(unlistenFocus);
        safeUnlisten(unlistenResize);
        safeUnlisten(unlistenMove);
        safeUnlisten(unlistenVisibility);
    };

    // Listener registration is async (Tauri IPC): an event
    // landing before registration completes is never delivered,
    // so a seed query started first could read the pre-event
    // value, resolve after the (missed) event, and leave the
    // snapshot wrong until the next event — which may never
    // come. The epochs only guard events actually received.
    // Seeds therefore start only after every registration has
    // settled: state changes before that are reflected in the
    // seed reads, changes after it arrive as events and bump
    // the epoch the seed captured.
    const registrations: Promise<void>[] = [];
    const register = (
        registration: Promise<() => void>,
        assign: (fn: () => void) => void,
    ) => {
        registrations.push(
            registration
                .then((fn) => {
                    if (cancelled) safeUnlisten(fn);
                    else assign(fn);
                })
                .catch(() => {}),
        );
    };

    // Backend tray/minimize visibility.
    try {
        register(
            listen<boolean>("main-window-visibility", ({ payload }) => {
                if (cancelled) return;
                visibilityEpoch += 1;
                nativeVisible = payload;
                applyVisible();
            }),
            (fn) => {
                unlistenVisibility = fn;
            },
        );
    } catch {
        /* ignore: document visibility only */
    }

    let win;
    try {
        win = getCurrentWindow();
    } catch {
        return cleanup;
    }

    const queryMinimized = () => {
        const epoch = minimizedEpoch;
        try {
            win.isMinimized()
                .then((value) => {
                    if (!cancelled && epoch === minimizedEpoch) {
                        updateSnapshot({ minimized: value });
                    }
                })
                .catch(() => {});
        } catch {
            /* ignore */
        }
    };

    const scheduleMinimizedQuery = () => {
        // A resize/move supersedes any minimized query already
        // in flight: its answer predates this event and must
        // not land over the state the scheduled query reads.
        minimizedEpoch += 1;
        clearQueryTimer();
        queryTimer = setTimeout(() => {
            queryTimer = null;
            if (!cancelled) queryMinimized();
        }, MINIMIZED_QUERY_DEBOUNCE_MS);
    };

    try {
        register(
            win.onFocusChanged(({ payload }) => {
                if (cancelled) return;
                focusEpoch += 1;
                updateSnapshot({ focused: payload });
            }),
            (fn) => {
                unlistenFocus = fn;
            },
        );
    } catch {
        /* ignore */
    }

    // Windows WebView2 can leave `document.hidden` unreliable on minimize;
    // mirror native zero-size resize + `isMinimized()` so the dial and
    // polling always pause when minimized regardless of visibility signal.
    try {
        register(
            win.onResized(({ payload }) => {
                if (cancelled) return;
                if (payload.width === 0 || payload.height === 0) {
                    clearQueryTimer();
                    // Invalidate any in-flight minimized query: its
                    // pre-minimize answer must not un-minimize us.
                    minimizedEpoch += 1;
                    updateSnapshot({ minimized: true });
                    return;
                }
                scheduleMinimizedQuery();
            }),
            (fn) => {
                unlistenResize = fn;
            },
        );
    } catch {
        /* ignore */
    }

    try {
        register(
            win.onMoved(() => {
                if (!cancelled) scheduleMinimizedQuery();
            }),
            (fn) => {
                unlistenMove = fn;
            },
        );
    } catch {
        /* ignore */
    }

    void Promise.allSettled(registrations).then(() => {
        if (cancelled) return;
        try {
            const epoch = focusEpoch;
            win.isFocused()
                .then((value) => {
                    if (!cancelled && epoch === focusEpoch) {
                        updateSnapshot({ focused: value });
                    }
                })
                .catch(() => {});
        } catch {
            /* ignore */
        }
        try {
            const epoch = visibilityEpoch;
            win.isVisible()
                .then((value) => {
                    if (!cancelled && epoch === visibilityEpoch) {
                        nativeVisible = value;
                        applyVisible();
                    }
                })
                .catch(() => {});
        } catch {
            /* ignore */
        }
        queryMinimized();
    });

    return cleanup;
}

function subscribe(listener: () => void): () => void {
    listeners.add(listener);
    if (listeners.size === 1) {
        cleanupTracking = startTracking();
    }
    return () => {
        listeners.delete(listener);
        if (listeners.size === 0) {
            cleanupTracking?.();
            cleanupTracking = null;
            // Reset module state when no subscribers remain so subsequent mounts
            // (and isolated tests) never observe stale focus/minimized flags.
            snapshot = {
                focused: true,
                minimized: false,
                documentVisible: readDocumentVisible(),
            };
        }
    };
}

function getSnapshot(): WindowActivityState {
    return snapshot;
}

/**
 * Track the main window's real focus / minimized state alongside document
 * visibility through a single shared listener set across all consumers.
 */
export function useWindowActivity(): WindowActivityState {
    return useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}
