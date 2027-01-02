import {
    createContext,
    useCallback,
    useContext,
    useLayoutEffect,
    useRef,
    useSyncExternalStore,
} from "react";
import { useWindowActivity } from "../../hooks/useWindowActivity";
import { createSavedCustomHostStore } from "../hostScope";
import {
    isSharedGateBlocked,
    isSharedGateOccupied,
    subscribeSharedGate,
    subscribeSharedGateRegistry,
    type SharedGate,
} from "../sharedGateLogic";
import { configGateRegistry } from "../configGates";

// ── Config-write gate plumbing (local deviation) ─────────────────────────────
// The gate registry and its named gates live in `../configGates.ts` (App
// holds some of them too); the rendered twins and the mount-ownership
// context live here so every section shares one implementation.

/**
 * HostScope switch-back targets, module-level for the same
 * reason as the gates: switching to "all servers" persists only
 * ".", so the custom list lives nowhere in the config, and
 * component memory lost it on navigation away and back.
 * Cleared when a restore/reset settles (the file it was
 * remembered against was replaced, possibly by an identical
 * "." the raw-value check cannot tell apart).
 */
export const savedCustomHostStore = createSavedCustomHostStore();

/**
 * Token identifying the current Settings mount, recorded as the
 * owner of every gate acquisition it starts. The settle-reload
 * observer compares against it: a write owned by a previous
 * mount refreshed a snapshot that no longer exists, so its
 * settlement must reload the live one before writers re-enable;
 * this mount's own writes already refreshed it before releasing.
 */
export const ConfigGateOwnerContext = createContext<object | null>(null);

export function useConfigGateOwner(): object | null {
    return useContext(ConfigGateOwnerContext);
}

/**
 * Rendered twin of a module-level shared gate: re-renders when
 * the gate is acquired or released, including by a previous
 * mount of the section — the write that holds the gate outlives
 * navigation away and back, so the remounted section must
 * observe its settlement instead of starting from a fresh, empty
 * gate. True while held *and* while a previous mount's settled
 * write is still reloading the snapshot it left stale
 * (`reloadPending`): writers stay disabled through both.
 */
export function useSharedGateBusy(gate: SharedGate): boolean {
    const subscribe = useCallback(
        (listener: () => void) => subscribeSharedGate(gate, listener),
        [gate],
    );
    return useSyncExternalStore(subscribe, () => isSharedGateBlocked(gate));
}

/** Whether any registered config-write gate blocks writers. */
export function useAnyConfigGateBusy(): boolean {
    const subscribe = useCallback((listener: () => void) => {
        let active = true;
        const unsubscribes = [...configGateRegistry.gates.values()].map((gate) =>
            subscribeSharedGate(gate, listener),
        );
        // A gate created later (first mount of a tag row) joins
        // the subscription; its creation alone re-renders so the
        // snapshot re-reads with it included.
        unsubscribes.push(
            subscribeSharedGateRegistry(configGateRegistry, (gate) => {
                if (!active) return;
                unsubscribes.push(subscribeSharedGate(gate, listener));
                listener();
            }),
        );
        return () => {
            active = false;
            for (const unsubscribe of [...unsubscribes]) unsubscribe();
        };
    }, []);
    // Occupied, not merely blocked: a scalar patch shared-holding
    // the config-file gate must disable whole-file actions too —
    // restore/reset/backup/delete/restart refuse while it flies.
    return useSyncExternalStore(subscribe, () =>
        [...configGateRegistry.gates.values()].some(isSharedGateOccupied),
    );
}

// ── Config snapshot staleness + gated derivation generation ───────────────────
//
// A focus regain means config.toml may have been hand-edited while
// the window was away: the cached snapshot is stale until a load
// that started after the regain lands, and writers refuse while
// stale. The generation additionally condemns values *derived*
// before the regain but only enqueued after it — a subject-map
// import still fetching (its merged table is built from the
// pre-edit file), a mapping add still validating (its whole table
// is built from the pre-edit snapshot), a queued HostScope tag
// commit, a Trakt credential save waiting out a device flow. A
// reload landing first clears the stale flag but cannot re-derive
// those values, so capturing the generation at `update()` enqueue
// time is too late: it must be captured when the derivation
// starts, which for every gated writer is its gate acquisition
// (the gate is taken before the dialog / fetch / validation /
// queue wait, precisely so the derivation is exclusive).
//
// Module-level, like the gates: a derivation started by a previous
// Settings mount keeps running after navigation, and the focus
// regain that condemns it must be recorded even while Settings is
// unmounted (the user Alt-Tabbed to an editor from Overview, then
// came back) — recording therefore lives in the resident
// `AppInner`, not in Settings (see
// `useConfigSnapshotStaleRecorder` below). A per-mount ref would
// leave the old mount's `update` closure reading a generation
// nobody increments. The per-gate record is keyed by the gate
// object itself, so it survives remounts with the gate and is
// overwritten by the next acquisition; `update` consults it only
// for the field whose gate this mount holds.

let snapshotStale = false;
let snapshotStaleGeneration = 0;
// Native file/folder dialogs blur the main window and regain
// focus when they close. That self-inflicted regain is not a
// hand edit: recording it condemns the very derivation the
// dialog belongs to (subject-map file import stamps its gate
// before the dialog, then its write refuses against the
// generation the dialog's close bumped — deterministically, on
// every retry). Callers arm a one-shot suppression before
// opening such a dialog; the recorder consumes it on the next
// regain instead of marking stale. Settings' reload effect is
// separate and still re-reads the snapshot on that regain, so
// a hand edit made while the dialog was open still surfaces;
// only the generation condemnation is skipped, for that one
// regain. The suppression disarms after a grace window if the
// dialog never blurred the window, so it cannot swallow a
// later, unrelated regain.
// Identity tokens, not a counter: a dialog's grace timer
// must only ever expire its own suppression. With a counter,
// closing one dialog and opening the next within the grace
// window let the first attempt's timer decrement the retry's
// suppression, so the retry dialog's close regain marked stale
// and condemned the retry deterministically.
const suppressedRegainTokens = new Set<object>();
const SUPPRESSION_GRACE_MS = 1500;

/**
 * Arm one-shot suppression of the next focus-regain stale
 * marking (native dialog close). Returns the disarm function:
 * call it when the dialog invoke settles; an unconsumed
 * suppression then expires after a short grace window (the
 * focus event can lag the invoke resolution).
 */
export function suppressNextFocusRegainStale(): () => void {
    const token = {};
    suppressedRegainTokens.add(token);
    let armed = true;
    return () => {
        if (!armed) return;
        armed = false;
        setTimeout(() => {
            suppressedRegainTokens.delete(token);
        }, SUPPRESSION_GRACE_MS);
    };
}
const gateDerivationGenerations = new WeakMap<SharedGate, number>();

/** Record a focus regain: snapshot stale, prior derivations condemned. */
export function markConfigSnapshotStale(): void {
    snapshotStaleGeneration += 1;
    snapshotStale = true;
}

/**
 * Resident focus-regain recorder: call exactly once from
 * `AppInner`, which stays mounted across Overview / Logs /
 * Settings navigation. Settings itself unmounts on Overview, so
 * recording there missed a hand edit made while away from
 * Settings — an in-flight derivation from the previous Settings
 * mount (subject-map import, tag commit, Trakt credential save)
 * then landed its pre-edit value over the edit when it settled
 * after the return. Settings keeps only the reload half: on a
 * regain it re-reads the snapshot (deferred while on
 * Appearance), and a remount after a regain recorded here loads
 * fresh and clears staleness with that load.
 *
 * A layout effect, deliberately: layout effects run before
 * passive effects in the same commit, so the generation bump
 * lands before Settings' passive focus effect starts its reload
 * — that reload captures the post-regain generation and may
 * clear staleness when it lands, instead of capturing the
 * pre-regain generation and leaving writers refusing against a
 * snapshot that was in fact re-read after the edit.
 */
export function useConfigSnapshotStaleRecorder(): void {
    const { focused } = useWindowActivity();
    const prevFocusedRef = useRef(focused);
    useLayoutEffect(() => {
        const wasFocused = prevFocusedRef.current;
        prevFocusedRef.current = focused;
        if (focused && !wasFocused) {
            const suppressed = suppressedRegainTokens.values().next();
            if (!suppressed.done) {
                suppressedRegainTokens.delete(suppressed.value);
            } else {
                markConfigSnapshotStale();
            }
        }
    }, [focused]);
}

export function isConfigSnapshotStale(): boolean {
    return snapshotStale;
}

export function configSnapshotGeneration(): number {
    return snapshotStaleGeneration;
}

/**
 * Clear staleness for a load that started at `generationAtStart`:
 * only a load that started after the last regain may clear it — a
 * read already in flight when the hand edit landed must not
 * re-enable writers against its pre-edit snapshot.
 */
export function clearConfigSnapshotStale(generationAtStart: number): void {
    if (generationAtStart === snapshotStaleGeneration) {
        snapshotStale = false;
    }
}

/**
 * Stamp `gate` with the current snapshot generation. Call
 * synchronously on every successful acquisition that starts a
 * config derivation/write, before any await: this is the
 * derivation-start capture `update` later checks.
 */
export function recordGateDerivation(gate: SharedGate): void {
    // A derivation starting while already stale builds on the
    // pre-edit snapshot even though the generation has already
    // moved: stamp a generation that can never be current, so
    // the write refuses whenever it lands and the caller retries
    // against the reloaded snapshot. (An import whose backend
    // merge may already include the hand edit is refused too —
    // retrying it is safe, landing it on a guess is not.)
    gateDerivationGenerations.set(gate, snapshotStale ? -1 : snapshotStaleGeneration);
}

/** Generation stamped at `gate`'s latest acquisition, if any. */
export function gateDerivationGeneration(gate: SharedGate): number | undefined {
    return gateDerivationGenerations.get(gate);
}

/**
 * Whether a value derived at `generation` may still land: no
 * focus regain since it was derived, and the snapshot it was
 * derived from is not known-stale.
 */
export function isDerivationCurrent(generation: number): boolean {
    return !snapshotStale && generation === snapshotStaleGeneration;
}
