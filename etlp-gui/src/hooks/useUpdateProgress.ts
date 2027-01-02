import { useSyncExternalStore } from "react";

/** Live progress frame emitted by the backend on the `update-progress` event. */
export interface UpdateProgressEvent {
    /** Pipeline stage: download → extract (portable only) → install. */
    phase: "download" | "extract" | "install";
    /** Units done so far (bytes while downloading, entries while extracting). */
    received: number;
    /** Total units; 0 when unknown, rendered as an indeterminate bar. */
    total: number;
}

let snapshot: UpdateProgressEvent | null = null;
const progressListeners = new Set<() => void>();
const activeListeners = new Set<() => void>();

/**
 * Publish a live update-progress frame without lifting state into `AppInner`,
 * so periodic download/extract ticks only re-render the progress bar leaves.
 */
export function publishUpdateProgress(next: UpdateProgressEvent | null): void {
    const wasActive = snapshot !== null;
    const nowActive = next !== null;
    if (
        snapshot === next ||
        (snapshot !== null &&
            next !== null &&
            snapshot.phase === next.phase &&
            snapshot.received === next.received &&
            snapshot.total === next.total)
    ) {
        return;
    }
    snapshot = next;
    for (const listener of progressListeners) listener();
    if (wasActive !== nowActive) {
        for (const listener of activeListeners) listener();
    }
}

function subscribeProgress(listener: () => void): () => void {
    progressListeners.add(listener);
    return () => {
        progressListeners.delete(listener);
    };
}

function getProgressSnapshot(): UpdateProgressEvent | null {
    return snapshot;
}

function subscribeActive(listener: () => void): () => void {
    activeListeners.add(listener);
    return () => {
        activeListeners.delete(listener);
    };
}

function getActiveSnapshot(): boolean {
    return snapshot !== null;
}

/** Subscribe to raw progress frames (for progress-bar leaf components only). */
export function useUpdateProgress(): UpdateProgressEvent | null {
    return useSyncExternalStore(
        subscribeProgress,
        getProgressSnapshot,
        getProgressSnapshot,
    );
}

/**
 * Subscribe to the coarse boolean covering any live update phase
 * (`download` | `extract` | `install`), avoiding per-frame parent re-renders.
 */
export function useIsUpdatePhaseActive(): boolean {
    return useSyncExternalStore(subscribeActive, getActiveSnapshot, getActiveSnapshot);
}
