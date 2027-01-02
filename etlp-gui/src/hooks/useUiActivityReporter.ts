import { useCallback, useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";

const LOG_ACTIVITY_WINDOW_MS = 2000;
const USER_INPUT_THROTTLE_MS = 1000;
const INPUT_EVENTS = [
    "pointerdown",
    "pointermove",
    "keydown",
    "wheel",
    "touchstart",
] as const;

let activeBusyCount = 0;
const busyListeners = new Set<() => void>();

function notifyBusyListeners(): void {
    for (const listener of busyListeners) listener();
}

/**
 * Mark an async UI operation / spinning refresh indicator as active so the
 * host does not enter focused-idle low memory while the operation is running.
 */
export function useReportInterfaceBusy(busy: boolean): void {
    useEffect(() => {
        if (!busy) return;
        activeBusyCount += 1;
        if (activeBusyCount === 1) notifyBusyListeners();
        return () => {
            activeBusyCount = Math.max(0, activeBusyCount - 1);
            if (activeBusyCount === 0) notifyBusyListeners();
        };
    }, [busy]);
}

export interface UiActivityState {
    visible: boolean;
    focused: boolean;
    minimized: boolean;
    /** Continuous interface activity (dial spinning, update download/extract/install). */
    interfaceActive: boolean;
}

/**
 * Report UI activity to the host's WebView2 memory manager (contract C2).
 * State transitions are reported immediately; user input is throttled to at
 * most once per second; transient log activity is reported for 2 seconds after
 * the last appended line; active settings refresh/loading indicators block
 * focused-idle low memory. Missing/older backends are ignored.
 *
 * Returns a callback for callers to signal that the logs view appended lines.
 */
export function useUiActivityReporter(state: UiActivityState): () => void {
    const stateRef = useRef(state);
    const logActiveRef = useRef(false);
    const busyActiveRef = useRef(activeBusyCount > 0);
    const logTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
    const lastSentKeyRef = useRef<string | null>(null);
    const lastInputAtRef = useRef(0);

    const send = useCallback((userInput: boolean) => {
        const current = stateRef.current;
        const active =
            current.interfaceActive || logActiveRef.current || busyActiveRef.current;
        const key = `${current.visible ? 1 : 0}${current.focused ? 1 : 0}${
            current.minimized ? 1 : 0
        }${active ? 1 : 0}`;
        if (!userInput && key === lastSentKeyRef.current) return;
        lastSentKeyRef.current = key;
        try {
            void invoke("report_ui_activity", {
                visible: current.visible,
                focused: current.focused,
                minimized: current.minimized,
                interfaceActive: active,
                userInput,
            }).catch(() => {});
        } catch {
            /* older backend or standalone browser preview */
        }
    }, []);

    useEffect(() => {
        stateRef.current = state;
        send(false);
        // eslint-disable-next-line react-hooks/exhaustive-deps -- fields above are the full dependency set of `state`
    }, [state.visible, state.focused, state.minimized, state.interfaceActive, send]);

    useEffect(() => {
        const onBusyChange = () => {
            busyActiveRef.current = activeBusyCount > 0;
            send(false);
        };
        busyListeners.add(onBusyChange);
        onBusyChange();
        return () => {
            busyListeners.delete(onBusyChange);
        };
    }, [send]);

    useEffect(() => {
        const onInput = () => {
            const now = Date.now();
            if (now - lastInputAtRef.current < USER_INPUT_THROTTLE_MS) return;
            lastInputAtRef.current = now;
            send(true);
        };
        const options: AddEventListenerOptions = { passive: true, capture: true };
        for (const event of INPUT_EVENTS) {
            window.addEventListener(event, onInput, options);
        }
        return () => {
            for (const event of INPUT_EVENTS) {
                window.removeEventListener(event, onInput, options);
            }
        };
    }, [send]);

    useEffect(
        () => () => {
            clearTimeout(logTimerRef.current);
            logTimerRef.current = undefined;
        },
        [],
    );

    return useCallback(() => {
        logActiveRef.current = true;
        clearTimeout(logTimerRef.current);
        logTimerRef.current = setTimeout(() => {
            logTimerRef.current = undefined;
            logActiveRef.current = false;
            send(false);
        }, LOG_ACTIVITY_WINDOW_MS);
        send(false);
    }, [send]);
}
