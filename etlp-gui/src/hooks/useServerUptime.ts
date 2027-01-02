import { useEffect, useState, useSyncExternalStore } from "react";

export interface ServerUptimeSnapshot {
    running: boolean;
    /** Authoritative seconds since start, or null when stopped/unavailable. */
    uptimeSecs: number | null;
    /** Monotonic revision bumped whenever an authoritative value is published. */
    revision: number;
}

let snapshot: ServerUptimeSnapshot = {
    running: false,
    uptimeSecs: null,
    revision: 0,
};
// Stored outside the immutable snapshot object so unchanged polls can re-anchor
// the local clock without mutating the object returned by `getSnapshot`.
let anchoredAt = Date.now();
const listeners = new Set<() => void>();

/**
 * Publish authoritative service status from a poll or start/stop transition.
 * Unchanged running/uptime values only re-anchor the local clock without
 * notifying subscribers, so periodic polls never re-render the app tree.
 */
export function publishServerUptime(running: boolean, uptimeSecs: number | null): void {
    const nextUptime = running && uptimeSecs != null ? uptimeSecs : null;
    anchoredAt = Date.now();
    if (snapshot.running === running && snapshot.uptimeSecs === nextUptime) {
        return;
    }
    snapshot = {
        running,
        uptimeSecs: nextUptime,
        revision: snapshot.revision + 1,
    };
    for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
    listeners.add(listener);
    return () => {
        listeners.delete(listener);
    };
}

function getSnapshot(): ServerUptimeSnapshot {
    return snapshot;
}

interface UptimeTick {
    revision: number;
    elapsed: number;
}

/**
 * Live seconds-since-start for the running service, or `null` when stopped or
 * no authoritative uptime value has been received yet. Each consumer owns its
 * own 1-second ticker so only that leaf re-renders.
 */
export function useServerUptimeOrNull(visible: boolean): number | null {
    const snap = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
    const [tick, setTick] = useState<UptimeTick | null>(null);

    useEffect(() => {
        if (!visible || !snap.running || snap.uptimeSecs == null) return;
        const update = () => {
            setTick({
                revision: snap.revision,
                elapsed: Math.max(0, Math.floor((Date.now() - anchoredAt) / 1000)),
            });
        };
        update();
        const iv = setInterval(update, 1000);
        return () => clearInterval(iv);
    }, [visible, snap.running, snap.uptimeSecs, snap.revision]);

    if (!snap.running || snap.uptimeSecs == null) return null;
    // Ignore `elapsed` measured against a previous snapshot revision so the
    // first render after a poll never overshoots the authoritative value.
    const elapsed = tick !== null && tick.revision === snap.revision ? tick.elapsed : 0;
    return snap.uptimeSecs + elapsed;
}

/**
 * Live seconds-since-start for the running service (`0` when stopped/unknown).
 */
export function useServerUptime(visible: boolean): number {
    return useServerUptimeOrNull(visible) ?? 0;
}
