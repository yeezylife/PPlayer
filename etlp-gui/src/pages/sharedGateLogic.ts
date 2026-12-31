/**
 * Synchronous mutual-exclusion gates whose state lives outside any
 * React component, kept JSX-free so they can be unit-tested with
 * `node --test`.
 *
 * Why not a component ref: the writes these gates serialize (a
 * Bangumi subject-map validation/write, a Trakt credential save, a
 * tag-list save, a whole-file config restore/reset) keep running
 * after the user navigates to another section — or another page —
 * which unmounts the component that started them. A ref-backed
 * gate dies with that mount, so navigating away and back handed
 * the remounted section a fresh, empty gate and let a second
 * whole-table / credential write race the one still in flight.
 * Module-level gates survive section/page unmount for the app's
 * lifetime, so the remounted section observes — and queues or
 * disables behind — the write it did not start.
 *
 * Surviving the gate is only half of it: the config snapshot does
 * not survive. A remount during an in-flight write loads the
 * pre-write config, and the write's own `setCfg` lands on the
 * unmounted mount that started it, so simply re-enabling writers
 * when the gate releases would let the next whole-table write
 * build on the stale snapshot and swallow the landed write.
 * `observeGateSettleReload` closes that half: when a gate held by
 * a *previous* Settings mount settles, it reloads the config and
 * keeps `reloadPending` set — writers stay disabled — until the
 * reload settles. A write started by the current mount needs no
 * reload: its own `update()`/`reloadConfig()` already refreshed
 * the live snapshot before releasing. Ownership is the mount
 * token recorded at acquisition; an unowned acquisition counts
 * as foreign, so a missed token degrades to a harmless reload
 * rather than a stale snapshot.
 *
 * The config-file gate additionally carries *shared holds* (a
 * reader/writer-lock shared side, distinct from this module's
 * "shared across mounts" naming): every scalar `update()` patch
 * holds one for its whole flight, so a whole-file restore/reset
 * — the exclusive side, via acquire-all — refuses while any
 * patch is in flight instead of letting it land on (and
 * overwrite fields of) the restored file, and a patch starting
 * during a restore refuses instead of patching the file being
 * replaced. Shared holds never exclude each other: concurrent
 * scalar patches to different fields, including one issued by a
 * gated writer that already holds its field gate, co-run exactly
 * as before. A shared settlement advances the settle epoch (so
 * a config load that read before the patch landed re-reads
 * instead of overwriting the patch's snapshot update), and a
 * previous mount's shared settlement triggers the same settle
 * reload as an exclusive one — its `setCfg` went to a mount
 * that no longer exists.
 *
 * Subscribers are notified on every acquire/release (and on
 * `reloadPending` transitions) so a remounted section's rendered
 * twin (disabled buttons, the Trakt queue drain) tracks a write
 * started by a previous mount, including its settlement.
 * `generation` identifies each acquisition; `failedGeneration`
 * remembers the most recent acquisition that released as a
 * failure, so actions queued behind that write by a *later*
 * mount can still be invalidated when it fails — the mount that
 * started the write only drops its own queue. The settle reload
 * deliberately does not touch `failedGeneration`: it is not a
 * credential write, and clearing it would resurrect a queue the
 * failed write was supposed to invalidate.
 */

export interface SharedGate {
    busy: boolean;
    /** Incremented on every acquisition; 0 before the first. */
    generation: number;
    /** Generation of the last failed release, or 0 if none / last succeeded. */
    failedGeneration: number;
    /**
     * Mount token of the current holder, or null when idle (or when
     * the holder recorded no token). Compared against the observing
     * mount's token to tell its own writes from a previous mount's.
     */
    owner: object | null;
    /**
     * Whether this acquisition's settlement must reload the config
     * when the holder is a previous mount. False for read-only
     * holders (subject-map export): they block writers while they
     * run but change nothing a snapshot could go stale against.
     */
    reloadOnSettle: boolean;
    /**
     * A previous mount's write has settled and the config reload
     * that refreshes the stale snapshot is still in flight.
     * Writers treat this exactly like `busy`: enabling them in the
     * gap would let them build on the pre-write snapshot.
     */
    reloadPending: boolean;
    /**
     * Shared holds currently taken (see the module header): scalar
     * patches in flight against this gate. Exclusive acquisition
     * refuses while any are held; shared holds never block each
     * other or ordinary writers.
     */
    sharedHolders: number;
    /** Shared holders by mount token (`null` = unowned = foreign). */
    sharedOwners: Map<object | null, number>;
    /** Incremented on every shared acquisition; 0 before the first. */
    sharedGeneration: number;
    listeners: Set<() => void>;
}

export interface SharedGateAcquireOptions {
    /** Token identifying the acquiring mount (see `owner`). */
    owner?: object | null;
    /** Set false for read-only holders (see `reloadOnSettle`). */
    reloadOnSettle?: boolean;
    /**
     * Shared holds only: proceed through `reloadPending`. For a
     * gated writer already holding its field gate when a previous
     * mount's scalar patch settles — the pending reload refreshes
     * a field the writer's whole-table value does not build on,
     * and the settle epoch makes that reload re-read past the
     * writer's patch instead of overwriting it, so refusing
     * would only fail a write that was safe to land. An
     * exclusive hold (`busy`) still refuses: that is a
     * restore/reset replacing the file under the patch.
     */
    allowReloadPending?: boolean;
}

export function createSharedGate(): SharedGate {
    return {
        busy: false,
        generation: 0,
        failedGeneration: 0,
        owner: null,
        reloadOnSettle: true,
        reloadPending: false,
        sharedHolders: 0,
        sharedOwners: new Map(),
        sharedGeneration: 0,
        listeners: new Set(),
    };
}

function notifySharedGate(gate: SharedGate): void {
    // Copy: a listener may unsubscribe (unmount) while being called.
    for (const listener of [...gate.listeners]) listener();
}

/** Whether writers must stay disabled: held, or settle-reloading. */
export function isSharedGateBlocked(gate: SharedGate): boolean {
    return gate.busy || gate.reloadPending;
}

/**
 * Whether the gate is occupied in either mode: exclusive-held,
 * settle-reloading, or shared-held by a scalar patch in flight.
 * This is the acquire-all refusal test and the rendered twin for
 * whole-file actions (restore/reset/backup/delete/restart):
 * they must wait out a patch, while ordinary writers — checked
 * against `isSharedGateBlocked` — co-run with one.
 */
export function isSharedGateOccupied(gate: SharedGate): boolean {
    return isSharedGateBlocked(gate) || gate.sharedHolders > 0;
}

/**
 * Try to acquire the gate synchronously, before any `await`, so a
 * same-tick second attempt cannot slip past a not-yet-rendered
 * disabled state. On failure nothing is acquired.
 *
 * `reloadPending` refuses exactly like `busy`, here in the
 * primitive rather than at each call site: a writer starting in
 * the settle-reload gap builds on the pre-write snapshot and
 * swallows the landed write, and a call site that forgets the
 * check (an Enter key reaching a handler whose button alone was
 * disabled) reopens that window. No legitimate holder needs to
 * acquire through its own pending reload — the reload is what
 * makes the next acquisition safe.
 */
export function tryAcquireSharedGate(
    gate: SharedGate,
    options: SharedGateAcquireOptions = {},
): boolean {
    // Shared holders refuse exclusive acquisition exactly like
    // `busy`: taking the gate exclusively over a scalar patch in
    // flight is the restore-overwrites-patch race in reverse.
    if (isSharedGateOccupied(gate)) return false;
    gate.busy = true;
    gate.generation += 1;
    gate.owner = options.owner ?? null;
    gate.reloadOnSettle = options.reloadOnSettle ?? true;
    notifySharedGate(gate);
    return true;
}

/**
 * Monotonic count of gate settlements, for config loads: a load
 * that started before a gated write settled may hold a snapshot
 * read before that write landed, and applying it after the
 * write's own `setCfg` would resurrect the stale snapshot with
 * writers already re-enabled. The loader compares the epoch
 * across its read and re-reads instead of applying when it moved.
 */
let settleEpoch = 0;

export function sharedGateSettleEpoch(): number {
    return settleEpoch;
}

/**
 * Release the gate once the write it guarded has settled.
 * Idempotent, so a stray release is harmless and does not
 * overwrite the recorded settlement. `succeeded` records whether
 * this generation's write landed, for queue invalidation.
 */
export function releaseSharedGate(gate: SharedGate, succeeded = true): void {
    if (!gate.busy) return;
    gate.busy = false;
    gate.owner = null;
    gate.failedGeneration = succeeded ? 0 : gate.generation;
    settleEpoch += 1;
    notifySharedGate(gate);
}

/**
 * Release only the acquisition identified by `generation` — the
 * auth-flow form. A terminal event / cancel belonging to flow A
 * can arrive after A already released and flow B re-acquired the
 * same gate; an unconditional release there would free B's hold
 * mid-flow (restore/reset could then race B's token write). A
 * stale generation is a no-op and moves nothing. Returns whether
 * this call released the gate.
 */
export function releaseSharedGateIfGeneration(
    gate: SharedGate,
    generation: number,
    succeeded = true,
): boolean {
    if (!gate.busy || gate.generation !== generation) return false;
    releaseSharedGate(gate, succeeded);
    return true;
}

/**
 * Take a shared hold: the scalar-patch side of the config-file
 * gate. Refuses while the gate is exclusive-held (a restore/
 * reset is replacing the file the patch would land on) or
 * settle-reloading (the snapshot the patch's `setCfg` merges
 * into is mid-refresh). Never refuses for other shared holders,
 * so a gated writer — already excluding restore through its
 * field gate — can always patch through `update()` without
 * self-rejecting, and concurrent scalar patches co-run.
 * `owner` is the acquiring mount's token, for settle reload.
 * `allowReloadPending` is the gated-writer exception described
 * on the option: it never overrides an exclusive hold.
 */
export function tryAcquireSharedHold(
    gate: SharedGate,
    options: SharedGateAcquireOptions = {},
): boolean {
    if (gate.busy || (gate.reloadPending && !options.allowReloadPending)) return false;
    gate.sharedHolders += 1;
    gate.sharedGeneration += 1;
    const owner = options.owner ?? null;
    gate.sharedOwners.set(owner, (gate.sharedOwners.get(owner) ?? 0) + 1);
    notifySharedGate(gate);
    return true;
}

/**
 * Release a shared hold once its patch has settled — after the
 * snapshot update (or the failure reload) it owed, never
 * before: the settlement advances the settle epoch, and a
 * config load that read before the patch landed compares the
 * epoch across its read and re-reads instead of overwriting
 * the patch's `setCfg` with its pre-patch snapshot. A stray or
 * owner-mismatched release is a no-op and moves nothing.
 */
export function releaseSharedHold(
    gate: SharedGate,
    options: SharedGateAcquireOptions = {},
): void {
    const owner = options.owner ?? null;
    const held = gate.sharedOwners.get(owner) ?? 0;
    if (held === 0) return;
    if (held === 1) gate.sharedOwners.delete(owner);
    else gate.sharedOwners.set(owner, held - 1);
    gate.sharedHolders -= 1;
    settleEpoch += 1;
    notifySharedGate(gate);
}

/** Shared holders belonging to mounts other than `owner`. */
function foreignSharedHolders(gate: SharedGate, owner: object): number {
    return gate.sharedHolders - (gate.sharedOwners.get(owner) ?? 0);
}

/** Subscribe to acquire/release; returns the unsubscribe function. */
export function subscribeSharedGate(gate: SharedGate, listener: () => void): () => void {
    gate.listeners.add(listener);
    return () => {
        gate.listeners.delete(listener);
    };
}

// ── Gate registry ────────────────────────────────────────────────────────────

/**
 * Every config-write gate, keyed by field identity (`subject-map`,
 * `trakt-credentials`, `tag:dev.version_prefer`, …). One registry
 * is what lets a whole-file restore/reset exclude *all* writers —
 * including tag rows whose gate was created by an earlier mount —
 * by acquiring every registered gate at once, and lets the
 * settle-reload observer watch gates created after it registered.
 * Keys must be stable per config field, never per mount: a
 * remounted row must find the gate its predecessor's write holds.
 */
export interface SharedGateRegistry {
    gates: Map<string, SharedGate>;
    listeners: Set<(gate: SharedGate) => void>;
}

export function createSharedGateRegistry(): SharedGateRegistry {
    return { gates: new Map(), listeners: new Set() };
}

/** The gate for `key`, created (idle) on first use. */
export function sharedGateFor(registry: SharedGateRegistry, key: string): SharedGate {
    let gate = registry.gates.get(key);
    if (!gate) {
        gate = createSharedGate();
        registry.gates.set(key, gate);
        for (const listener of [...registry.listeners]) listener(gate);
    }
    return gate;
}

/** Subscribe to gates created after this call; returns unsubscribe. */
export function subscribeSharedGateRegistry(
    registry: SharedGateRegistry,
    listener: (gate: SharedGate) => void,
): () => void {
    registry.listeners.add(listener);
    return () => {
        registry.listeners.delete(listener);
    };
}

/**
 * Acquire every gate in `gates` atomically (synchronously, so no
 * writer can slip between two acquisitions), or none of them: a
 * whole-file restore/reset either excludes every writer or
 * refuses and leaves the in-flight write untouched. Returns the
 * acquired gates for `releaseAllSharedGates`, or null on refusal.
 * A gate that is settle-reloading also refuses: its snapshot is
 * mid-refresh, and replacing the file under it would race the
 * reload the same way a writer would.
 */
export function tryAcquireAllSharedGates(
    gates: Iterable<SharedGate>,
    options: SharedGateAcquireOptions = {},
): SharedGate[] | null {
    // Check every gate before acquiring any: the whole sequence
    // is synchronous, so nothing can slip between the check and
    // the acquisitions, and a refusal is truly untouched — no
    // generation bump, no settlement epoch advance, and no
    // `failedGeneration` cleared. Rolling back partial
    // acquisitions through `releaseSharedGate` would do all
    // three, resurrecting a queue the recorded failure was
    // supposed to invalidate.
    const unique = [...new Set(gates)];
    // Occupied, not merely blocked: a scalar patch shared-holding
    // the config-file gate must refuse the whole-file action, or
    // the patch lands after it and overwrites its result.
    if (unique.some((gate) => isSharedGateOccupied(gate))) return null;
    for (const gate of unique) {
        // Cannot fail: every gate was just checked idle in this
        // same synchronous run, and duplicates were removed.
        tryAcquireSharedGate(gate, options);
    }
    return unique;
}

/**
 * Acquire `gate` exclusively only if every gate in `registry` is
 * idle — the backup/delete authority. Those actions must not
 * interleave with a gated writer in its pre-patch phase (a
 * subject-map import still fetching, a queued HostScope commit,
 * a Trakt switch): the writer holds its field gate through that
 * phase, so an occupied registry refuses, untouched. Acquiring
 * only `gate` (the config-file gate) rather than the whole
 * registry is enough for the other direction: the check and the
 * acquisition are one synchronous run, so no writer can start
 * between them, and a writer starting afterwards checks the
 * config-file gate before acquiring its own (scalar patches
 * shared-hold it and refuse an exclusive hold). It also leaves
 * the field gates' generations and `failedGeneration` records
 * alone — acquiring and releasing the credential gate would
 * clear a recorded failure a queued Trakt action must still be
 * invalidated by, for an action that writes no config at all.
 */
export function tryAcquireGateIfRegistryIdle(
    registry: SharedGateRegistry,
    gate: SharedGate,
    options: SharedGateAcquireOptions = {},
): boolean {
    if ([...registry.gates.values()].some((g) => isSharedGateOccupied(g))) {
        return false;
    }
    // Cannot fail on occupancy: every gate was just checked idle
    // in this same synchronous run, `gate` included.
    return tryAcquireSharedGate(gate, options);
}

/**
 * Release gates taken by `tryAcquireAllSharedGates`. Always
 * releases as success: the holder (restore/reset) is not a
 * credential write, so a Trakt action queued behind it must
 * survive to drain against the settled config whether the
 * restore landed or not — the credentials it runs under are the
 * ones the post-restore reload just showed the user.
 */
export function releaseAllSharedGates(gates: Iterable<SharedGate>): void {
    for (const gate of gates) releaseSharedGate(gate, true);
}

// ── Wait-latest load ─────────────────────────────────────────────────────────

/**
 * Serialize config loads so every caller waits for an applied
 * snapshot at least as new as its own load, never merely for its
 * own load to give up.
 *
 * A load task resolves `true` when it applied its snapshot, or
 * `false` when a newer load superseded it before it could apply
 * (checked through `isCurrent`). Resolving `false` to the caller
 * is not enough: gate holders `await` their reload and then
 * release in `finally`, so a superseded reload resolving early
 * re-enables writers in the gap before the newer load lands —
 * against the pre-write snapshot the reload existed to replace.
 * Retrying from each caller instead ping-pongs with the settle
 * observer's own retry. So the superseded load waits on the
 * latest load's promise (which itself waits on any load that
 * supersedes it), and every caller resolves only once some load
 * at least as new as theirs has applied. No extra reads: the
 * newer load was already running.
 */
export interface WaitLatestLoad {
    load: (task: (isCurrent: () => boolean) => Promise<boolean>) => Promise<boolean>;
}

export function createWaitLatestLoad(): WaitLatestLoad {
    let seq = 0;
    let latest: Promise<boolean> | null = null;
    return {
        load(task) {
            const mine = ++seq;
            const promise = (async (): Promise<boolean> => {
                if (await task(() => mine === seq)) return true;
                // Superseded: `latest` is the newer load (assigned
                // synchronously by its `load` call before this
                // task could observe the sequence move), and it
                // in turn waits out any load superseding it.
                return latest as Promise<boolean>;
            })();
            latest = promise;
            return promise;
        },
    };
}

// ── Settle reload ────────────────────────────────────────────────────────────

export interface GateSettleReloadObserver {
    dispose: () => void;
}

/**
 * Watch every gate in `registry` for a previous mount's write
 * settling, and reload the config before writers re-enable.
 *
 * `owner` is the current mount's token: a settlement whose
 * acquisition recorded a different (or no) owner is foreign — the
 * live snapshot predates that write — so the gate's
 * `reloadPending` is set synchronously inside the release
 * notification, before any writer can observe the gate idle, and
 * cleared only once a reload that started after the settlement
 * has itself settled. Settlements of the current mount's own
 * writes are ignored: they refreshed the snapshot before
 * releasing. Read-only holders (`reloadOnSettle: false`) never
 * trigger a reload.
 *
 * `initialBusyGenerations` covers the render→effect gap: the
 * caller snapshots busy gates' generations during its first
 * render and registers this observer in an effect; a gate that
 * settled in between (idle now, generation unchanged) is
 * reloaded immediately instead of being missed. A gate busy
 * under a newer generation was re-acquired by the current mount
 * and needs nothing. `initialSharedHolds` is the same snapshot
 * for shared holds (all foreign by construction — the current
 * mount has taken none yet): a hold that settled, or turned
 * over, in the gap reloads immediately.
 *
 * Reloads coalesce: settlements landing while a reload runs
 * queue exactly one more pass, since the running reload may have
 * read the config before the later write landed. A reload
 * failure still clears `reloadPending` — the caller's reload
 * surfaces its own error state, and wedging every writer
 * disabled would be worse than the stale snapshot. A reload
 * resolving `false` was superseded by a newer load and applied
 * nothing, so it clears nothing either: the pass re-runs (the
 * retry supersedes in turn and applies) instead of re-enabling
 * writers against a snapshot no load has refreshed yet.
 *
 * Disposing (unmount) stops future triggers but never cancels a
 * reload already running or clears its `reloadPending` early: a
 * remount in the gap must still find writers blocked until the
 * snapshot is fresh. A write settling after dispose triggers
 * nothing here; the next mount's observer (or its initial load,
 * if the write settled before it) covers it.
 */
export function observeGateSettleReload(
    registry: SharedGateRegistry,
    args: {
        owner: object;
        /** Resolves `false` when superseded without applying. */
        reload: () => Promise<boolean | void>;
        initialBusyGenerations?: ReadonlyMap<SharedGate, number>;
        initialSharedHolds?: ReadonlyMap<
            SharedGate,
            { holders: number; generation: number }
        >;
    },
): GateSettleReloadObserver {
    const { owner, reload } = args;
    let disposed = false;
    const unsubscribes = new Map<SharedGate, () => void>();
    // Last busy state this observer saw per gate, with the holder
    // recorded while busy — release clears `gate.owner` before
    // notifying, so ownership must be captured on the way in.
    const seen = new Map<
        SharedGate,
        {
            busy: boolean;
            owner: object | null;
            reloadOnSettle: boolean;
            foreignShared: number;
        }
    >();
    // Gates whose foreign settlement a reload pass must cover.
    const awaitingReload = new Set<SharedGate>();
    let reloadRunning = false;

    const runReloads = async () => {
        if (reloadRunning) return;
        reloadRunning = true;
        try {
            while (awaitingReload.size > 0) {
                const covered = [...awaitingReload];
                awaitingReload.clear();
                let applied = true;
                try {
                    applied = (await reload()) !== false;
                } catch {
                    /* caller's reload reports; pending clears below */
                }
                if (!applied) {
                    // Superseded by a newer load that has not
                    // necessarily applied yet: keep every covered
                    // gate pending and run another pass, whose
                    // load supersedes in turn. Clearing here
                    // would re-enable writers in the gap between
                    // this load giving up and the newer one
                    // landing, against the stale snapshot.
                    for (const gate of covered) awaitingReload.add(gate);
                    continue;
                }
                for (const gate of covered) {
                    // A newer foreign settlement of the same gate
                    // during this pass re-queued it; its pending
                    // belongs to the next pass, not this one.
                    if (awaitingReload.has(gate)) continue;
                    if (gate.reloadPending) {
                        gate.reloadPending = false;
                        notifySharedGate(gate);
                    }
                }
            }
        } finally {
            reloadRunning = false;
        }
    };

    const triggerReload = (gate: SharedGate) => {
        awaitingReload.add(gate);
        if (!gate.reloadPending) {
            gate.reloadPending = true;
            notifySharedGate(gate);
        }
        void runReloads();
    };

    const watch = (gate: SharedGate) => {
        if (unsubscribes.has(gate)) return;
        seen.set(gate, {
            busy: gate.busy,
            owner: gate.owner,
            reloadOnSettle: gate.reloadOnSettle,
            foreignShared: foreignSharedHolders(gate, owner),
        });
        const listener = () => {
            const prev = seen.get(gate);
            const wasBusy = prev?.busy ?? false;
            const heldBy = prev?.owner ?? null;
            const reloadWanted = prev?.reloadOnSettle ?? true;
            const prevForeignShared = prev?.foreignShared ?? 0;
            const nowForeignShared = foreignSharedHolders(gate, owner);
            seen.set(gate, {
                busy: gate.busy,
                owner: gate.owner,
                reloadOnSettle: gate.reloadOnSettle,
                foreignShared: nowForeignShared,
            });
            if (disposed) return;
            // A previous mount's scalar patch settled: its setCfg
            // went to the unmounted mount, so this snapshot is
            // stale in that field until a reload lands. Holders
            // still in flight settle (and re-trigger) on their
            // own; the reload's epoch check re-reads past any
            // that land while it reads.
            if (nowForeignShared < prevForeignShared) {
                triggerReload(gate);
                return;
            }
            if (!wasBusy || gate.busy) return;
            // Busy → idle: a settlement. Only a previous mount's
            // config write can have left the snapshot stale.
            if (heldBy === owner || !reloadWanted) return;
            triggerReload(gate);
        };
        unsubscribes.set(gate, subscribeSharedGate(gate, listener));
    };

    for (const gate of registry.gates.values()) watch(gate);
    const unsubscribeRegistry = subscribeSharedGateRegistry(registry, watch);

    // Settled between the caller's first render and this
    // registration: no release notification will ever arrive.
    if (args.initialBusyGenerations) {
        for (const [gate, generation] of args.initialBusyGenerations) {
            if (!gate.busy && gate.generation === generation && gate.reloadOnSettle) {
                triggerReload(gate);
            }
        }
    }
    if (args.initialSharedHolds) {
        for (const [gate, snapshot] of args.initialSharedHolds) {
            // Fewer holders than at first render: one settled in
            // the gap. A moved generation with the count intact:
            // one settled and another started — the settled one's
            // snapshot update still went to the previous mount.
            if (
                gate.sharedHolders < snapshot.holders ||
                gate.sharedGeneration !== snapshot.generation
            ) {
                triggerReload(gate);
            }
        }
    }

    return {
        dispose: () => {
            disposed = true;
            unsubscribeRegistry();
            for (const unsubscribe of unsubscribes.values()) unsubscribe();
            unsubscribes.clear();
        },
    };
}

/**
 * Latest-request-wins sequence guard for overlapping async reads
 * (recent-sync refresh, path validation): each `next()` supersedes
 * every earlier request, whose late response must be discarded
 * instead of overwriting the newer request's result.
 * `invalidate()` supersedes without starting a request (history
 * cleared, input replaced).
 */
export interface LatestRequestGuard {
    next: () => number;
    isCurrent: (seq: number) => boolean;
    invalidate: () => void;
}

export function createLatestRequestGuard(): LatestRequestGuard {
    let current = 0;
    return {
        next: () => ++current,
        isCurrent: (seq) => seq === current,
        invalidate: () => {
            current += 1;
        },
    };
}

// ── Keyed serial queue ───────────────────────────────────────────────────────

/**
 * Serialize async tasks per key while different keys co-run: the
 * scalar config-write chain. Two writes to the same field issued
 * in quick succession (a toggle clicked twice before the first
 * patch lands — the checkbox DOM state has already flipped, so
 * the second click carries the opposite value) must reach the
 * backend, and apply their snapshot updates, in click order;
 * concurrent invokes can complete out of order and leave both
 * the file and the snapshot showing the earlier click. Writes to
 * different fields stay concurrent exactly as before.
 *
 * A task submitted to an idle key starts synchronously (up to
 * its first `await`), preserving the caller's same-tick
 * acquisitions — a scalar patch shared-holds the config-file
 * gate before any same-tick restore can acquire it. A queued
 * task starts in the microtask after its predecessor settles,
 * still before any later user event can interleave, so its own
 * synchronous acquisitions land before a restore click can.
 * A task's failure rejects only its own caller; the chain
 * continues with the next task. A task must not `run` its own
 * key and await the result (that is a self-deadlock by
 * construction).
 */
export interface KeyedSerialQueue {
    run: <T>(key: string, task: () => Promise<T>) => Promise<T>;
}

export function createKeyedSerialQueue(): KeyedSerialQueue {
    const tails = new Map<string, Promise<void>>();
    return {
        run<T>(key: string, task: () => Promise<T>): Promise<T> {
            const prev = tails.get(key);
            let result: Promise<T>;
            if (prev) {
                result = prev.then(task);
            } else {
                try {
                    result = task();
                } catch (e) {
                    result = Promise.reject(e);
                }
            }
            // The tail never rejects, so one task's failure cannot
            // poison the tasks queued behind it. Eviction rides
            // the tail's own settlement reaction — registered
            // before any caller's `await` continuation, so a
            // caller submitting the next task for this key from
            // that continuation finds the key idle and starts
            // synchronously. A newer task for the same key has
            // already replaced the tail and must not be evicted;
            // the map stays bounded by keys actually in flight.
            const onSettle = () => {
                if (tails.get(key) === tail) tails.delete(key);
            };
            const tail = result.then(onSettle, onSettle);
            tails.set(key, tail);
            return result;
        },
    };
}
