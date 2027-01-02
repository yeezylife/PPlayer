import { useState, useEffect, useCallback, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useI18n } from "../../i18n";
import { useReportInterfaceBusy } from "../../hooks/useUiActivityReporter";
import { isImeComposing } from "../../keyboardLogic";
import { ChevronIcon, HostScopeRow, InputRow, NumberRow, ToggleRow } from "./rows";
import {
    configSnapshotGeneration,
    gateDerivationGeneration,
    isConfigSnapshotStale,
    isDerivationCurrent,
    recordGateDerivation,
    useConfigGateOwner,
    useSharedGateBusy,
} from "./gatePlumbing";
import {
    DUP_THROTTLE_MAX,
    DUP_THROTTLE_MIN,
    mapBackendError,
    type ConfigDto,
    type UpdateFn,
} from "./types";
import {
    enqueueTraktAction,
    settleTraktQueueAfterCredentialWrite,
    type TraktPendingAction,
} from "../traktPendingQueue";
import { createTraktTerminalBuffer } from "../traktTerminalBuffer";
import { createTraktUsernameCacheGuard } from "../traktUsernameCacheGuard";
import {
    isSharedGateBlocked,
    releaseSharedGateIfGeneration,
    tryAcquireSharedGate,
} from "../sharedGateLogic";
import { configFileGate, traktAuthGate, traktCredentialGate } from "../configGates";

// ── Trakt ──────────────────────────────────────────────────────────────────────

interface TraktPendingAuth {
    epoch: number;
    user_code: string;
    verification_url: string;
    activation_url: string;
    expires_at_ms: number;
}

/** Account/credential status reported by `get_trakt_account_status`. */
interface TraktAccountStatus {
    has_builtin_client_id: boolean;
    using_custom_client_id: boolean;
    has_effective_client_id: boolean;
    authorized: boolean;
    username: string | null;
    pending_auth?: TraktPendingAuth | null;
}

/** Payload returned by `start_trakt_device_auth`. */
interface TraktDeviceAuthStart {
    epoch: number;
    user_code: string;
    verification_url: string;
    activation_url: string;
    expires_in: number;
    interval: number;
}

/** Payload of the `trakt-device-auth-status` Tauri event. */
interface TraktDeviceAuthStatus {
    epoch?: number;
    status: "authorized" | "expired" | "denied" | "cancelled" | "error";
    username?: string | null;
    error?: string | null;
    invalid_client?: boolean;
}

const TRAKT_USERNAME_CACHE_KEY = "kiseki-trakt-username";

/// Read the last known Trakt username so the Trakt settings tab can render
/// the connected account from local state alone: mounting the tab performs
/// no network request, so this cache (refreshed on login / explicit test)
/// is the name source until the next explicit refresh.
function readCachedTraktUsername(): string | null {
    try {
        const value = localStorage.getItem(TRAKT_USERNAME_CACHE_KEY)?.trim();
        return value ? value : null;
    } catch {
        return null;
    }
}

// Module-level sequence ordering every cache writer across
// mounts (see traktUsernameCacheGuard.ts): a refresh captures it
// on entry and writes only while it is unmoved; terminal
// verdicts write unconditionally and credential settlements
// invalidate, so a stale refresh from a previous mount can
// never resurrect the previous account's name.
const traktUsernameCacheGuard = createTraktUsernameCacheGuard();

function writeCachedTraktUsername(
    username: string | null,
    capturedSeq?: number,
): boolean {
    return traktUsernameCacheGuard.tryWrite(capturedSeq, () => {
        try {
            if (username) localStorage.setItem(TRAKT_USERNAME_CACHE_KEY, username);
            else localStorage.removeItem(TRAKT_USERNAME_CACHE_KEY);
        } catch {
            /* ignore storage failures */
        }
    });
}

/**
 * The live Trakt auth holder, module-level like its gate: the
 * section that started a device flow may unmount before it
 * settles, and every release path — terminal event, cancel,
 * credential-write supersede, status-read recovery — must
 * release exactly this acquisition, never a later flow's.
 * `generation` is the gate acquisition; `epoch` is the backend
 * device-auth generation (known once the start invoke or a
 * status read reports it), matched against terminal events so
 * a superseded flow's late event cannot free or clear the live
 * flow. `superseded` marks a flow the user cancelled or a
 * credential write displaced while its start invoke was still
 * in flight: the start settlement then cancels whatever the
 * backend registered and releases, instead of the cancel
 * releasing early and the late-registered flow running ungated.
 * `settled` resolves when the gate is released, so a credential
 * write that displaced a starting flow can wait it out.
 */
interface TraktAuthFlow {
    generation: number;
    phase: "starting" | "awaiting" | "testing";
    epoch: number | null;
    expiresAtMs: number | null;
    superseded: boolean;
    settled: Promise<void>;
    resolveSettled: () => void;
}
let traktAuthFlow: TraktAuthFlow | null = null;

/**
 * Terminal events that arrived during a flow's `starting` phase,
 * module-level like the flow tracker: the section that started
 * the flow may unmount before its start invoke settles, and the
 * settlement still has to replay the verdict (see
 * `traktTerminalBuffer.ts` for the backend emit order that makes
 * this reachable). Cleared when a flow begins, so a verdict
 * buffered for a dead flow can never leak into the next one.
 */
const traktTerminalBuffer = createTraktTerminalBuffer<TraktDeviceAuthStatus>();

function beginTraktAuthFlow(
    generation: number,
    phase: TraktAuthFlow["phase"],
): TraktAuthFlow {
    let resolveSettled: () => void = () => {};
    const settled = new Promise<void>((resolve) => {
        resolveSettled = resolve;
    });
    const flow: TraktAuthFlow = {
        generation,
        phase,
        epoch: null,
        expiresAtMs: null,
        superseded: false,
        settled,
        resolveSettled,
    };
    traktAuthFlow = flow;
    traktTerminalBuffer.clear();
    return flow;
}

/**
 * Settlement subscribers, module-level like the flow tracker.
 * The section that started a flow may unmount during
 * `starting` (the start invoke carries a device-code request,
 * so the window is seconds wide): its settlement closure then
 * promotes/replays/releases against a dead mount, and the
 * remounted section — whose init read may have snapshotted
 * the backend before pending registration, or before the
 * terminal verdict — would show no waiting UI for a live flow
 * (login clicks silently swallowed by the busy gate) or
 * revive one for a dead flow. The live mount subscribes and
 * re-reads account status on every settlement transition
 * (promotion to awaiting, gate release), which also bumps
 * its request counter past any pre-settlement read still in
 * flight. Local IPC only; no Trakt network request.
 */
const traktAuthSettlementListeners = new Set<() => void>();

function notifyTraktAuthSettlement(): void {
    for (const listener of [...traktAuthSettlementListeners]) listener();
}

function subscribeTraktAuthSettlement(listener: () => void): () => void {
    traktAuthSettlementListeners.add(listener);
    return () => {
        traktAuthSettlementListeners.delete(listener);
    };
}

/** Release exactly `flow`'s gate acquisition, once. */
function releaseTraktAuthFlow(flow: TraktAuthFlow, succeeded = true): void {
    const wasTracked = traktAuthFlow === flow;
    if (wasTracked) traktAuthFlow = null;
    releaseSharedGateIfGeneration(traktAuthGate, flow.generation, succeeded);
    flow.resolveSettled();
    // Only the tracked flow's release is a settlement the live
    // mount must re-read against; an idempotent twin release
    // (module listener + section listener) notifies once.
    if (wasTracked) notifyTraktAuthSettlement();
}

/**
 * Terminal device-auth events release the Trakt auth gate even
 * when the Trakt section is unmounted (the user approved in the
 * browser after navigating away): the section's own listener
 * dies with its mount, and a gate nobody releases would refuse
 * every later restore/reset. Registered once at module load —
 * Settings is statically imported by App, so this lives for the
 * app's lifetime. Only the tracked flow's own event releases:
 * an event whose epoch names another (superseded) flow leaves
 * the gate alone, as does any event during a connection test
 * (a test starts no device flow, so the event is an older
 * flow's). During `starting` the event is buffered instead of
 * dropped: the backend spawns the poll before returning from
 * the start invoke and the poll requests a token immediately,
 * so this flow's own terminal verdict can precede the start
 * response — the first moment its epoch is known. The start
 * settlement replays the buffered event for its epoch (and
 * discards a superseded flow's). A `cancelled` event carrying
 * an error is the one exception: it reports a token-cleanup
 * failure for a flow already displaced, the section listener
 * toasts and re-reads immediately, and replaying it at the
 * settlement would toast it twice. The section listener still
 * owns all UI/toast handling. If this registration itself
 * fails, the section listener buffers the same event while
 * mounted, and the status-read recovery in `refreshAccount`
 * releases an awaiting flow whose pending entry is gone.
 */
void listen<TraktDeviceAuthStatus>("trakt-device-auth-status", (event) => {
    const payload = event.payload;
    const status = payload?.status;
    if (
        status !== "authorized" &&
        status !== "expired" &&
        status !== "denied" &&
        status !== "error" &&
        status !== "cancelled"
    ) {
        return;
    }
    const flow = traktAuthFlow;
    if (!flow) return;
    if (flow.phase === "starting") {
        if (!(status === "cancelled" && payload.error)) {
            traktTerminalBuffer.offer(payload);
        }
        return;
    }
    if (flow.phase !== "awaiting") return;
    const epoch = payload.epoch;
    if (epoch !== undefined && flow.epoch !== null && epoch !== flow.epoch) {
        return;
    }
    releaseTraktAuthFlow(flow);
}).catch(() => {});

/**
 * Trakt settings. Credential writes serialize on the module-level
 * `traktCredentialGate` (see the registry at the top of this
 * file): a Client ID/Secret save or built-in switch outlives
 * navigation away and back, and the remounted section keeps
 * credential inputs disabled while login/switch queue behind the
 * earlier write and drain (or drop, if it failed) once it — and,
 * for a previous mount's write, the snapshot reload — settles.
 */
function TraktSection({
    cfg,
    update,
    addToast,
    reloadConfig,
}: {
    cfg: ConfigDto;
    update: UpdateFn;
    addToast: (msg: string, err?: boolean) => void;
    reloadConfig: () => Promise<boolean | void>;
}) {
    const t = useI18n();
    const [acct, setAcct] = useState<TraktAccountStatus | null>(null);
    const [cachedUsername, setCachedUsername] = useState<string | null>(() =>
        readCachedTraktUsername(),
    );
    const [starting, setStarting] = useState(false);
    const [awaiting, setAwaiting] = useState(false);
    const [deviceCode, setDeviceCode] = useState<string | null>(null);
    const [advancedOpen, setAdvancedOpen] = useState(false);
    const [testing, setTesting] = useState(false);
    const [switching, setSwitching] = useState(false);
    const [savingClientId, setSavingClientId] = useState(false);
    // UI/drain twin of the credential gate for a client_secret save;
    // the gate itself is the module-level traktCredentialGate,
    // shared with the Client ID save and the built-in switch below
    // and surviving navigation away and back mid-write.
    // `credentialBusy` is its rendered twin for this mount.
    const [savingClientSecret, setSavingClientSecret] = useState(false);
    const gateOwner = useConfigGateOwner();
    const credentialBusy = useSharedGateBusy(traktCredentialGate);
    // Rendered twin of the config-file gate: login/switch also
    // queue while it alone is held (backup/delete), so the drain
    // below must wait it out too — see the drain effect.
    const configFileBusy = useSharedGateBusy(configFileGate);
    // Rendered twin of the auth gate: the queue drain waits it
    // out too — a login popped into a busy auth gate (a flow a
    // previous mount started, whose awaiting state this mount
    // has not restored yet) would be silently swallowed by
    // startLogin's duplicate guard.
    const authBusy = useSharedGateBusy(traktAuthGate);
    // Report interface-busy like Bangumi/Config/System: a
    // device-code wait, auth test, built-in switch or credential
    // save is continuous interface activity, and focused-idle
    // low memory must not reclaim the WebView mid-flow (the
    // awaiting state alone can sit for minutes with no input).
    // The gate twins cover a flow a previous mount started.
    useReportInterfaceBusy(
        starting ||
            awaiting ||
            testing ||
            switching ||
            savingClientId ||
            savingClientSecret ||
            authBusy ||
            credentialBusy,
    );
    // Acquire the credential gate for a write this mount starts.
    // Refuses while a previous mount's settled write is still
    // reloading the snapshot (the write would be based on stale
    // credentials) and while a restore/reset holds the file;
    // callers queue (switch/login) or retain their input (saves)
    // exactly as when the gate itself is held.
    const tryAcquireCredentialGate = useCallback(() => {
        const acquired =
            !isSharedGateBlocked(configFileGate) &&
            !traktCredentialGate.reloadPending &&
            tryAcquireSharedGate(traktCredentialGate, { owner: gateOwner });
        // Derivation/intent start for the credential write
        // (client_id save and built-in switch wait out a device
        // flow before patching/invoking): stamp the snapshot
        // generation now so a hand edit during that wait
        // condemns the write instead of being overwritten by it.
        if (acquired) recordGateDerivation(traktCredentialGate);
        return acquired;
    }, [gateOwner]);
    const [invalidClient, setInvalidClient] = useState(false);
    const authGenRef = useRef(0);
    const accountReqRef = useRef(0);
    // Actions clicked while a credential write is in flight, in click
    // order and visible in the UI; a second action never overwrites the
    // first silently.
    const [pendingQueue, setPendingQueue] = useState<TraktPendingAction[]>([]);
    // Synchronous mirror of the drain's local guards. The drain
    // timer rechecks the two gates, but a manual login/switch
    // starting after the effect ran (before its cleanup/render)
    // sets `starting`/`switching` only as state — the timer
    // could pop the head and hand it to a handler whose guard
    // then silently swallows it. Handlers set this ref
    // synchronously; render re-mirrors it from state.
    const drainGuardRef = useRef({
        starting: false,
        awaiting: false,
        switching: false,
        saving: false,
    });
    useEffect(() => {
        drainGuardRef.current = {
            starting,
            awaiting,
            switching,
            saving: savingClientId || savingClientSecret,
        };
    });
    // Synchronous mirror of the queue: failure settlement and the
    // unmount notice below must see actions queued in the same tick,
    // before React has rendered them. Every mutation goes through
    // replacePendingQueue so the mirror can never lag the state.
    const pendingQueueRef = useRef<TraktPendingAction[]>([]);
    const queuedActionLabel = useCallback(
        (action: TraktPendingAction) =>
            action === "login" ? t("trakt_login") : t("trakt_switch_builtin"),
        [t],
    );
    // Gate generation the current queue is waiting behind. The
    // mount that started that write drops only its own queue when
    // it fails; a queue formed by a later mount (navigation
    // roundtrip mid-write) is invalidated by the drain effect
    // comparing this against the gate's failed generation.
    const queuedDuringGenerationRef = useRef<number | null>(null);
    // Snapshot generation at the first queued click: the queued
    // login/switch intent predates its gate acquisition at drain
    // time, so a hand edit during the queue wait (focus regain +
    // reload clearing staleness) must drop the queue instead of
    // letting the drained switch clear the credentials the edit
    // just set — the same derivation-generation rule `update`
    // applies to gated writes. Queuing while already stale
    // stamps a never-current generation, like recordGateDerivation.
    const queuedDerivationGenRef = useRef<number | null>(null);
    const replacePendingQueue = useCallback((next: TraktPendingAction[]) => {
        pendingQueueRef.current = next;
        if (next.length === 0) {
            queuedDuringGenerationRef.current = null;
            queuedDerivationGenRef.current = null;
        }
        setPendingQueue(next);
    }, []);
    const enqueuePendingAction = useCallback(
        (action: TraktPendingAction) => {
            if (isSharedGateBlocked(traktCredentialGate)) {
                queuedDuringGenerationRef.current = traktCredentialGate.generation;
            }
            if (pendingQueueRef.current.length === 0) {
                queuedDerivationGenRef.current = isConfigSnapshotStale()
                    ? -1
                    : configSnapshotGeneration();
            }
            replacePendingQueue(enqueueTraktAction(pendingQueueRef.current, action));
        },
        [replacePendingQueue],
    );
    // Invalidate every queued action with a visible notice. Used when
    // the credential write they waited behind failed (they were clicked
    // for the credential state that write was meant to produce, and
    // must not run against the one still on disk) and for the explicit
    // cancel button.
    // False after unmount: the unmount notice below already reported
    // the dropped queue, so a credential write settling afterwards
    // must not toast the same drop a second time.
    const traktMountedRef = useRef(true);
    const dropPendingQueue = useCallback(
        (error: boolean) => {
            const { queue, dropped } = settleTraktQueueAfterCredentialWrite(
                pendingQueueRef.current,
                false,
            );
            if (dropped.length === 0) return;
            replacePendingQueue(queue);
            if (!traktMountedRef.current) return;
            addToast(
                t("trakt_queued_dropped", {
                    action: dropped.map(queuedActionLabel).join(" → "),
                }),
                error,
            );
        },
        [addToast, queuedActionLabel, replacePendingQueue, t],
    );
    const queuedDropTimerRef = useRef<number | null>(null);
    const queuedNoticeRef = useRef({ addToast, queuedActionLabel, t });
    useEffect(() => {
        queuedNoticeRef.current = { addToast, queuedActionLabel, t };
    }, [addToast, queuedActionLabel, t]);
    useEffect(() => {
        traktMountedRef.current = true;
        // StrictMode remounts immediately; cancelling the pending
        // notice here keeps the dev double-mount from false-firing.
        if (queuedDropTimerRef.current !== null) {
            window.clearTimeout(queuedDropTimerRef.current);
            queuedDropTimerRef.current = null;
        }
        return () => {
            traktMountedRef.current = false;
            const dropped = pendingQueueRef.current;
            if (dropped.length === 0) return;
            queuedDropTimerRef.current = window.setTimeout(() => {
                const notice = queuedNoticeRef.current;
                notice.addToast(
                    notice.t("trakt_queued_dropped", {
                        action: dropped.map(notice.queuedActionLabel).join(" → "),
                    }),
                    true,
                );
            }, 0);
        };
        // Mount/unmount only; latest values ride the refs above.
    }, []);
    const cancelPendingQueue = useCallback(() => {
        dropPendingQueue(false);
    }, [dropPendingQueue]);
    // Settles when an in-flight cancel reaches the backend; account
    // refreshes wait for it so they cannot revive the waiting UI from a
    // pre-cancel pending_auth snapshot.
    const cancelBarrierRef = useRef<Promise<void> | null>(null);
    const lastClientIdRef = useRef(cfg.trakt_client_id);

    // A previous client_id error cannot survive an authoritative config change
    // (including a change persisted before a cleanup error was returned).
    useEffect(() => {
        if (lastClientIdRef.current === cfg.trakt_client_id) return;
        lastClientIdRef.current = cfg.trakt_client_id;
        setInvalidClient(false);
    }, [cfg.trakt_client_id]);

    // Latest `has_builtin_client_id`, readable from async handlers without
    // re-subscribing the device-auth event listener every time the account
    // status refreshes.
    const hasBuiltinRef = useRef(true);
    useEffect(() => {
        hasBuiltinRef.current = acct?.has_builtin_client_id !== false;
    }, [acct]);

    // Latest configured Client ID, readable from the device-auth event
    // listener without re-subscribing (which would briefly drop events) every
    // time the config refreshes.
    const traktClientIdRef = useRef(cfg.trakt_client_id);
    useEffect(() => {
        traktClientIdRef.current = cfg.trakt_client_id;
    }, [cfg.trakt_client_id]);

    /**
     * Wording for a rejected Client ID. Only promise the one-click switch to
     * the built-in login when this build actually ships a built-in Client ID.
     */
    const invalidClientToast = useCallback(
        () =>
            hasBuiltinRef.current
                ? t("trakt_invalid_client")
                : t("trakt_invalid_client_custom"),
        [t],
    );

    // Local deviation: `refresh = false` (mount and post-action re-reads)
    // reads config + stored token only — no Trakt network request. Only an
    // explicit user action (the connection test below) passes `true`, which
    // validates the token and re-fetches the username; offline, the backend
    // still reports the stored connection instead of "disconnected".
    const refreshAccount = useCallback(async (refresh = false) => {
        const req = ++accountReqRef.current;
        // Cache-write ticket for this read (module-level, so it
        // orders against other mounts' writers too).
        const cacheSeq = traktUsernameCacheGuard.capture();
        const gen = authGenRef.current;
        // The flow this read can speak for: only a flow already
        // awaiting when the read started. A read that began
        // during the start invoke may snapshot the backend
        // before pending registration and must not conclude the
        // flow is gone.
        const flowAtRead = traktAuthFlow;
        const awaitingAtRead = flowAtRead?.phase === "awaiting";
        try {
            // A refresh racing a cancel must read post-cancel state, not
            // restore pending_auth the user just cancelled.
            if (cancelBarrierRef.current) await cancelBarrierRef.current;
            const status = await invoke<TraktAccountStatus>("get_trakt_account_status", {
                refresh,
            });
            if (req !== accountReqRef.current) return;
            // A credential switch / cancel / new login bumped the
            // generation while this read was in flight: the whole
            // snapshot (authorized, username, pending) predates
            // it and must not be applied over the newer state.
            if (gen !== authGenRef.current) return;
            setAcct(status);
            if (status.authorized) {
                if (
                    status.username &&
                    writeCachedTraktUsername(status.username, cacheSeq)
                ) {
                    setCachedUsername(status.username);
                }
            } else if (writeCachedTraktUsername(null, cacheSeq)) {
                setCachedUsername(null);
            }
            // Re-authorizing an already connected account keeps `authorized: true`
            // while a new device flow is active, so pending_auth restoration must
            // stay independent of `status.authorized`. But a snapshot taken
            // before a cancel / credential switch (generation changed while
            // in flight) must not revive or clear the waiting UI.
            {
                // A pending snapshot only speaks for the tracked
                // flow if it names that flow: a read that started
                // while a new flow's start invoke was in flight
                // can snapshot the superseded flow's pending
                // entry and land after the new flow entered
                // awaiting with its own epoch. Adopting then
                // would overwrite the live epoch/expires/code
                // with the dead flow's, and the live flow's
                // terminal event would be ignored as an epoch
                // mismatch, wedging the gate. An unknown epoch
                // (tracker not yet told, e.g. after a remount)
                // still adopts — that is how it learns.
                const pending = status.pending_auth;
                const pendingIsLiveFlow =
                    !flowAtRead ||
                    flowAtRead.epoch === null ||
                    pending?.epoch === flowAtRead.epoch;
                // The flow must also still be the tracked one
                // when this read lands: a read that started
                // during `starting` can snapshot pending_auth
                // and land after the start settlement replayed
                // a buffered terminal verdict and released the
                // gate (in a previous mount's closure, whose
                // generation bump cannot invalidate this mount's
                // read). Adopting then would revive the waiting
                // UI of a dead flow. A pending entry with no
                // tracked flow at all (WebView reload) is not
                // adopted either: no gate is held for it, and
                // starting a fresh login replaces it.
                const flowStillLive =
                    flowAtRead !== null &&
                    traktAuthFlow === flowAtRead &&
                    flowAtRead.phase !== "testing";
                if (pending && pendingIsLiveFlow && flowStillLive) {
                    // Adopt the backend identity of the live flow
                    // (a remount's tracker may not know it yet).
                    flowAtRead.epoch = pending.epoch ?? flowAtRead.epoch;
                    flowAtRead.expiresAtMs = pending.expires_at_ms;
                    // Phase stays "starting" until the start
                    // settlement: promoting here would let a
                    // cancel release the gate while the start
                    // invoke is still in flight.
                    setAwaiting(true);
                    setDeviceCode(pending.user_code);
                } else if (!pending) {
                    // Status-read recovery: the tracked flow was
                    // awaiting when this read started and the
                    // backend no longer holds a pending entry —
                    // its terminal event was lost (listener
                    // registration failed, emit failed) or the
                    // backend ended it silently. Release its gate
                    // instead of wedging restore/reset/backup
                    // behind a flow that no longer exists. The
                    // expiry window is excluded: pending entries
                    // also disappear lazily at expiry while the
                    // poll may still be saving a token, so inside
                    // [expiry, expiry + 60s] the terminal event
                    // (or a later read) decides.
                    if (
                        flowAtRead &&
                        awaitingAtRead &&
                        traktAuthFlow === flowAtRead &&
                        flowAtRead.expiresAtMs !== null &&
                        (Date.now() < flowAtRead.expiresAtMs ||
                            Date.now() > flowAtRead.expiresAtMs + 60_000)
                    ) {
                        releaseTraktAuthFlow(flowAtRead);
                    }
                    setAwaiting(false);
                    setDeviceCode(null);
                }
            }
            // No compile-time built-in Client ID: surface the manual fields.
            if (!status.has_builtin_client_id) setAdvancedOpen(true);
            // Local deviation: no fetch_trakt_username here — mounting
            // Settings must issue zero Trakt network requests. The cached
            // username shows until an explicit refresh (connection test).
        } catch {
            /* ignore: older backend without the command */
        }
    }, []);

    useEffect(() => {
        const init = setTimeout(() => void refreshAccount(), 0);
        return () => clearTimeout(init);
    }, [refreshAccount]);

    // A flow a previous mount started settles in that mount's
    // closure: promotion to awaiting and gate release notify
    // here so this mount re-reads the backend truth (waiting
    // UI + device code for a live flow, cleared state and
    // fresh account status for a settled one) instead of
    // keeping whatever its init read happened to snapshot.
    useEffect(
        () => subscribeTraktAuthSettlement(() => void refreshAccount()),
        [refreshAccount],
    );

    // Device-code flow result arrives on a Tauri event from the backend poll.
    // Leaving this page does not cancel the backend poll: the user may finish
    // browser approval after switching tabs, and returning later reflects the
    // saved account status via get_trakt_account_status.
    //
    // Applying a terminal event is factored out of the listener
    // because the start settlement replays through here too: a
    // verdict emitted during `starting` (the backend spawns the
    // poll before the start invoke returns) is buffered by both
    // listeners, and the settlement — the first moment the
    // flow's epoch is known — takes its own epoch's event and
    // applies it exactly as if it had arrived while awaiting.
    const applyTraktTerminal = useCallback(
        (payload: TraktDeviceAuthStatus) => {
            if (payload.status === "cancelled" && payload.error) {
                // The cancelled session's token could not be removed from
                // disk (backend already retried once): toast and re-read
                // the account status so the UI shows the truth (likely
                // still authorized) instead of a clean cancel. Do not
                // reset the waiting UI or bump the generation here — a
                // newer login may already be in flight, and the manual
                // cancel / credential switch that caused this already
                // reset its own UI. Recorded residual: the toast shows
                // the raw English backend error, not localized — same
                // style as the `error` branch below.
                addToast(payload.error, true);
                void refreshAccount();
                return;
            }
            // A superseded flow's late terminal event must not
            // clear the live flow's waiting UI or invalidate its
            // account reads. (The cancelled-with-error branch
            // above only toasts and re-reads, so it stays.)
            const flow = traktAuthFlow;
            if (
                flow &&
                (flow.phase !== "awaiting" ||
                    (payload.epoch !== undefined &&
                        flow.epoch !== null &&
                        payload.epoch !== flow.epoch))
            ) {
                // A test in flight owns no device flow, and a
                // starting flow's verdict reaches here only via
                // the settlement replay (which promotes it to
                // awaiting first) — a direct event in either
                // phase belongs to an older flow.
                return;
            }
            // Every terminal state invalidates account reads
            // started before it: a status snapshot carrying the
            // dead flow's pending_auth, landing after this event
            // cleared the waiting UI, would revive it. The
            // authorized branch below already did this; expired/
            // denied/error/cancelled now do too.
            accountReqRef.current += 1;
            authGenRef.current += 1;
            setStarting(false);
            setAwaiting(false);
            setDeviceCode(null);
            // Release the tracked flow here as well as in the
            // module listener (idempotent, generation-checked):
            // on the settlement-replay path the module listener
            // already consumed this event into the buffer and
            // will not see it again, so this is the only
            // release; on the direct path it is a no-op twin.
            if (flow) releaseTraktAuthFlow(flow);
            if (payload.status === "cancelled") {
                return;
            }
            if (payload.status === "authorized") {
                // Optimistically mark the account connected before the status
                // refresh so the login button never flashes back while local
                // account data is reloaded.
                setInvalidClient(false);
                // Authorization may belong to a different account; clear any
                // cached name when this event could not fetch the new one.
                writeCachedTraktUsername(payload.username ?? null);
                setCachedUsername(payload.username ?? null);
                const optimisticUsername = payload.username ?? null;
                setAcct((prev) => ({
                    has_builtin_client_id:
                        prev?.has_builtin_client_id ?? hasBuiltinRef.current,
                    using_custom_client_id:
                        prev?.using_custom_client_id ??
                        traktClientIdRef.current.trim() !== "",
                    has_effective_client_id: prev?.has_effective_client_id ?? true,
                    authorized: true,
                    username: optimisticUsername,
                    pending_auth: null,
                }));
                addToast(
                    payload.username
                        ? t("trakt_connected_user", { username: payload.username })
                        : t("trakt_connected"),
                );
                void refreshAccount();
            } else if (payload.status === "expired") {
                addToast(t("trakt_status_expired"), true);
            } else if (payload.status === "denied") {
                addToast(t("trakt_status_denied"), true);
            } else if (payload.status === "error") {
                if (payload.invalid_client) {
                    setInvalidClient(true);
                    setAdvancedOpen(true);
                    addToast(invalidClientToast(), true);
                } else {
                    addToast(payload.error || t("trakt_status_error"), true);
                }
            }
        },
        [addToast, t, refreshAccount, invalidClientToast],
    );

    useEffect(() => {
        let cancelled = false;
        let unlisten: (() => void) | undefined;
        listen<TraktDeviceAuthStatus>("trakt-device-auth-status", (event) => {
            const payload = event.payload;
            // During `starting` the flow's epoch is not yet
            // known, so this event cannot be told apart from a
            // superseded flow's: buffer it for the start
            // settlement to replay by epoch (the module listener
            // buffers the same event for the unmounted case).
            // The cancelled-with-error report is exempt, exactly
            // as there: it applies immediately and must not be
            // replayed into a second toast.
            if (
                traktAuthFlow?.phase === "starting" &&
                !(payload.status === "cancelled" && payload.error)
            ) {
                traktTerminalBuffer.offer(payload);
                return;
            }
            applyTraktTerminal(payload);
        })
            .then((fn) => {
                if (cancelled) fn();
                else unlisten = fn;
            })
            .catch(() => {});
        return () => {
            cancelled = true;
            unlisten?.();
        };
    }, [applyTraktTerminal]);

    // A manual action executing now supersedes the opposite
    // action still queued behind an earlier credential write:
    // switch queued, then manual login completes, then the
    // drain running the stale switch would clear the token the
    // login just obtained (and symmetrically login queued
    // behind a manual switch would re-login under credentials
    // the switch replaced). Drained actions pass `fromQueue`
    // and keep the queue's click order intact.
    const dropQueuedOpposite = useCallback(
        (action: TraktPendingAction) => {
            const opposite: TraktPendingAction = action === "login" ? "switch" : "login";
            if (!pendingQueueRef.current.includes(opposite)) return;
            replacePendingQueue(pendingQueueRef.current.filter((a) => a !== opposite));
            addToast(
                t("trakt_queued_dropped", {
                    action: queuedActionLabel(opposite),
                }),
                true,
            );
        },
        [addToast, queuedActionLabel, replacePendingQueue, t],
    );

    const startLogin = useCallback(
        async (fromQueue = false) => {
            if (awaiting || starting) return;
            if (
                switching ||
                savingClientId ||
                isSharedGateBlocked(traktCredentialGate) ||
                isSharedGateBlocked(configFileGate)
            ) {
                enqueuePendingAction("login");
                return;
            }
            // Hold the auth gate for the whole device flow (see the
            // registry comment): restore/reset refuse behind it, and
            // a remount mid-flow cannot start a second flow. A busy
            // gate here means a flow is already running (its waiting
            // UI is about to render from pending_auth), so this
            // click is a duplicate, not a queue candidate. Released
            // by the terminal device-auth event / cancel / status
            // recovery, not here, on success; released here only
            // when the start itself fails, or when the flow was
            // superseded mid-start (below).
            if (!tryAcquireSharedGate(traktAuthGate, { owner: gateOwner })) return;
            const flow = beginTraktAuthFlow(traktAuthGate.generation, "starting");
            if (!fromQueue) dropQueuedOpposite("login");
            const gen = ++authGenRef.current;
            drainGuardRef.current.starting = true;
            setStarting(true);
            setDeviceCode(null);
            setInvalidClient(false);
            let flowStarted = false;
            try {
                const start = await invoke<TraktDeviceAuthStart>(
                    "start_trakt_device_auth",
                );
                flowStarted = true;
                flow.epoch = start.epoch ?? null;
                flow.expiresAtMs = Date.now() + start.expires_in * 1000;
                if (flow.superseded || gen !== authGenRef.current) {
                    // Cancelled/displaced while the start invoke was
                    // in flight: the backend may have registered the
                    // flow after the cancel landed, so cancel again
                    // now that it exists, then release. The gate was
                    // held throughout — no newer flow could have
                    // started, so this cancel cannot hit one. Any
                    // terminal verdict buffered during `starting`
                    // is discarded with the flow: the cancel owns
                    // the UI now, and the next status read shows
                    // whatever the backend actually persisted.
                    traktTerminalBuffer.clear();
                    try {
                        await invoke("cancel_trakt_device_auth");
                    } catch {
                        /* ignore: status recovery releases the gate */
                    }
                    releaseTraktAuthFlow(flow, false);
                    return;
                }
                // The backend spawned the poll before returning,
                // so this flow's terminal verdict may already
                // have been emitted and buffered during
                // `starting`. Replay it now that the epoch is
                // known — promoted to awaiting first, so the
                // shared terminal path applies it (gate release
                // included) exactly as a direct event — instead
                // of entering a waiting state nothing will ever
                // settle. A buffered event for another epoch is
                // a superseded flow's and is discarded by `take`.
                const bufferedTerminal = traktTerminalBuffer.take(flow.epoch);
                flow.phase = "awaiting";
                if (bufferedTerminal) {
                    applyTraktTerminal(bufferedTerminal);
                    return;
                }
                setDeviceCode(start.user_code);
                setAwaiting(true);
                // If this mount is already gone, the live mount
                // learns the flow entered awaiting from here.
                notifyTraktAuthSettlement();
                addToast(t("trakt_login_opened"));
            } catch (e) {
                if (flow.superseded || gen !== authGenRef.current) return;
                const msg = String(e);
                if (msg.includes("trakt_auth_cancelled")) return;
                if (msg.includes("invalid_client")) {
                    setInvalidClient(true);
                    setAdvancedOpen(true);
                    addToast(invalidClientToast(), true);
                } else {
                    addToast(`${t("trakt_login_failed")}: ${msg}`, true);
                }
            } finally {
                if (!flowStarted) {
                    // The start never registered a poll, so
                    // anything buffered during `starting` belongs
                    // to a dead flow; drop it with the release.
                    traktTerminalBuffer.clear();
                    releaseTraktAuthFlow(flow, false);
                }
                if (gen === authGenRef.current) setStarting(false);
            }
        },
        [
            awaiting,
            starting,
            switching,
            savingClientId,
            enqueuePendingAction,
            dropQueuedOpposite,
            applyTraktTerminal,
            addToast,
            t,
            invalidClientToast,
            gateOwner,
        ],
    );

    const cancelLogin = useCallback(async () => {
        authGenRef.current += 1;
        setStarting(false);
        setAwaiting(false);
        setDeviceCode(null);
        const flow = traktAuthFlow;
        if (flow && flow.phase !== "testing") flow.superseded = true;
        const barrier = (async () => {
            try {
                await invoke("cancel_trakt_device_auth");
            } catch {
                /* ignore: a later refresh shows the backend truth */
            }
        })();
        cancelBarrierRef.current = barrier;
        try {
            await barrier;
            // Release only an awaiting flow here. A starting
            // flow's start invoke may still register it after
            // this cancel landed; its settlement cancels again
            // and releases (see startLogin), so the gate never
            // frees while a live flow exists. A testing holder
            // is not a device flow and is left alone.
            if (flow && flow.phase === "awaiting") {
                releaseTraktAuthFlow(flow);
            }
        } finally {
            if (cancelBarrierRef.current === barrier) {
                cancelBarrierRef.current = null;
            }
        }
    }, []);

    // Credential writes and the auth gate exclude each other in
    // both directions (testAuth already refuses behind the
    // credential gate). Called with the credential gate held:
    // a live device flow is cancelled and waited out — the
    // semantics a Client ID change always had via backend
    // reconciliation, now ordered before the write instead of
    // racing it — while a connection test (ensure_auth may
    // rotate/write the token) is never displaced: the writer
    // refuses/queues and the user retries. Returns whether the
    // write may proceed.
    const settleAuthFlowForCredentialWrite = useCallback(async (): Promise<boolean> => {
        const flow = traktAuthFlow;
        if (!flow) return !isSharedGateBlocked(traktAuthGate);
        if (flow.phase === "testing") return false;
        await cancelLogin();
        // A starting flow releases only at its start settlement;
        // wait for exactly that acquisition to settle.
        await flow.settled;
        return true;
    }, [cancelLogin]);

    const copyCode = useCallback(async () => {
        if (!deviceCode) return;
        try {
            await navigator.clipboard.writeText(deviceCode);
            addToast(t("trakt_code_copied"));
        } catch {
            addToast(t("sys_trakt_setup_copy_failed"), true);
        }
    }, [deviceCode, addToast, t]);

    const switchToBuiltin = useCallback(
        async (fromQueue = false) => {
            if (switching || awaiting || starting) return;
            // A connection test holding the auth gate is never
            // displaced: queue behind it (the drain waits the auth
            // gate). Checked synchronously with the credential
            // acquisition below, so no test can start in between —
            // testAuth refuses behind a held credential gate.
            if (traktAuthFlow?.phase === "testing") {
                enqueuePendingAction("switch");
                return;
            }
            // Acquire synchronously: a credential write started by a
            // previous mount (navigation roundtrip) still holds the
            // gate, so this switch queues behind it instead of racing.
            if (savingClientId || !tryAcquireCredentialGate()) {
                enqueuePendingAction("switch");
                return;
            }
            const credentialGeneration = traktCredentialGate.generation;
            drainGuardRef.current.switching = true;
            setSwitching(true);
            // Supersede a login queued before this manual switch
            // began, synchronously with the acquisition — the
            // same point startLogin drops a queued switch.
            // Dropping after the settle await below would also
            // drop a login clicked *during* the switch, which
            // was queued for the built-in credentials and must
            // drain after it.
            if (!fromQueue) dropQueuedOpposite("switch");
            let succeeded = false;
            try {
                // A device flow a previous mount started (this
                // mount's awaiting state not yet restored) is
                // cancelled and waited out before the switch.
                await settleAuthFlowForCredentialWrite();
                // The switch intent predates the settle wait: a
                // hand edit landing during it (and its reload
                // clearing staleness) must not be overwritten by
                // clearing the credentials it just set. Same
                // derivation-generation check `update` applies
                // to the client_id save; this write bypasses
                // `update`, so it checks here, before invoking.
                const derivationGen = gateDerivationGeneration(traktCredentialGate);
                if (derivationGen !== undefined && !isDerivationCurrent(derivationGen)) {
                    addToast(t("cfg_write_in_progress"), true);
                } else {
                    await invoke("switch_trakt_to_builtin");
                    succeeded = true;
                    addToast(t("trakt_switched_builtin"));
                }
            } catch (e) {
                addToast(mapBackendError(e, t), true);
            } finally {
                authGenRef.current += 1;
                accountReqRef.current += 1;
                // The switch may have cleared the token: refreshes
                // captured before it must not write the old name
                // back over the resync below.
                traktUsernameCacheGuard.invalidate();
                setStarting(false);
                if (succeeded) {
                    setAwaiting(false);
                    setDeviceCode(null);
                    setInvalidClient(false);
                }
                // The backend may have cleared the fields/cancelled the poll even
                // when token cleanup returned an error; resync both views.
                try {
                    await Promise.all([reloadConfig(), refreshAccount()]);
                } finally {
                    // A login queued behind this switch was clicked for the
                    // built-in Client ID; if the switch failed it must not
                    // run under the old custom ID. Drop it (with the dropped
                    // notice) after the resync — so actions queued during
                    // the resync are invalidated too — but before releasing
                    // the busy gate, so the drain effect cannot run it.
                    // Symmetric with the Client ID save failure below.
                    if (!succeeded) dropPendingQueue(true);
                    releaseSharedGateIfGeneration(
                        traktCredentialGate,
                        credentialGeneration,
                        succeeded,
                    );
                    setSwitching(false);
                }
            }
        },
        [
            switching,
            awaiting,
            starting,
            savingClientId,
            enqueuePendingAction,
            dropPendingQueue,
            dropQueuedOpposite,
            settleAuthFlowForCredentialWrite,
            reloadConfig,
            addToast,
            t,
            refreshAccount,
            tryAcquireCredentialGate,
        ],
    );

    const commitClientId = useCallback(
        async (v: string) => {
            // Never displace a connection test rotating the
            // token; the input is retained for a retry. (Same
            // synchronous check/acquire pairing as the switch.)
            if (traktAuthFlow?.phase === "testing") {
                addToast(t("cfg_write_in_progress"), true);
                return;
            }
            if (savingClientId || switching || !tryAcquireCredentialGate()) {
                return;
            }
            const credentialGeneration = traktCredentialGate.generation;
            setSavingClientId(true);
            let saved = false;
            try {
                // Cancel/wait out a live device flow first: its
                // poll must not save a token minted under the
                // old Client ID after this write lands.
                await settleAuthFlowForCredentialWrite();
                saved = await update("trakt", "client_id", v);
                authGenRef.current += 1;
                accountReqRef.current += 1;
                // Same identity change as the built-in switch:
                // pre-change refreshes lose their cache ticket.
                traktUsernameCacheGuard.invalidate();
                setStarting(false);
                if (saved) {
                    setAwaiting(false);
                    setDeviceCode(null);
                    setInvalidClient(false);
                }
                // Re-read both views: backend may have cleared client_secret and
                // removed the token (success), or applied config then reported a
                // cleanup failure.
                await Promise.all([reloadConfig(), refreshAccount()]);
            } finally {
                if (!saved) {
                    // Save failed (disk still holds the old Client ID): drop any
                    // Login/Switch queued while the save was in flight instead
                    // of running it against the stale ID, with the dropped
                    // notice as feedback alongside the save error toast.
                    dropPendingQueue(true);
                }
                releaseSharedGateIfGeneration(
                    traktCredentialGate,
                    credentialGeneration,
                    saved,
                );
                setSavingClientId(false);
            }
        },
        [
            savingClientId,
            switching,
            update,
            reloadConfig,
            refreshAccount,
            dropPendingQueue,
            settleAuthFlowForCredentialWrite,
            addToast,
            t,
            tryAcquireCredentialGate,
        ],
    );

    // The client_secret is a credential write like the Client ID, so
    // it takes the same gate: without it, a slow secret save could
    // land after a switch to the built-in ID (or a Client ID change)
    // cleared the secret, resurrecting the custom secret under
    // credentials it does not belong to. Login/Switch clicked while
    // it saves queue behind it via the credential gate and run — or,
    // on failure, drop with the notice — exactly as behind a Client
    // ID save. Unlike a Client ID change it does not invalidate the
    // device flow or the stored token, so no generation bump here.
    const commitClientSecret = useCallback(
        async (v: string) => {
            if (traktAuthFlow?.phase === "testing") {
                addToast(t("cfg_write_in_progress"), true);
                return;
            }
            if (
                savingClientSecret ||
                savingClientId ||
                switching ||
                !tryAcquireCredentialGate()
            ) {
                return;
            }
            const credentialGeneration = traktCredentialGate.generation;
            setSavingClientSecret(true);
            let saved = false;
            try {
                // No settleAuthFlowForCredentialWrite here: a
                // secret change does not change the device
                // flow's identity, so a live flow keeps running
                // (only a connection test, checked above, must
                // not race the save's token effects).
                saved = await update("trakt", "client_secret", v);
                // Re-read the authoritative config before releasing
                // the gate: a queued switch/login must observe the
                // settled secret, and a failed save may still have
                // persisted before reporting its error.
                await reloadConfig();
            } finally {
                if (!saved) {
                    dropPendingQueue(true);
                }
                releaseSharedGateIfGeneration(
                    traktCredentialGate,
                    credentialGeneration,
                    saved,
                );
                setSavingClientSecret(false);
            }
        },
        [
            savingClientSecret,
            savingClientId,
            switching,
            update,
            reloadConfig,
            dropPendingQueue,
            addToast,
            t,
            tryAcquireCredentialGate,
        ],
    );

    // Actions clicked while a client_id/client_secret save or built-in
    // switch was in flight run in click order once the write settles.
    // A queued action also waits out an active device flow and the
    // config-file gate instead of being dropped by startLogin /
    // switchToBuiltin guards. The auth-gate wait covers a flow a
    // previous mount started whose awaiting state this mount has
    // not restored (or whose status read failed): popping a login
    // into the busy auth gate would swallow it silently. The
    // config-file wait is load-bearing:
    // backup/delete hold only that gate, and startLogin /
    // switchToBuiltin re-enqueue while it is blocked, so a drain
    // that ignored it would pop and requeue the head every
    // macrotask, churning renders until the gate released. It sits
    // after the failed-generation invalidation below (that check
    // only depends on the credential gate) so a doomed queue still
    // drops immediately instead of waiting out an unrelated hold.
    useEffect(() => {
        if (savingClientId || savingClientSecret || switching || credentialBusy) {
            return;
        }
        // A queue formed behind a write started by a previous mount
        // (navigation roundtrip mid-write) is invalidated when that
        // write failed, exactly as the starting mount drops its own
        // queue: the actions were clicked for the credential state
        // the write was meant to produce. (Same-mount queues are
        // already dropped before the gate releases, so this only
        // fires for the cross-mount case.)
        if (
            pendingQueue.length > 0 &&
            queuedDuringGenerationRef.current !== null &&
            traktCredentialGate.failedGeneration === queuedDuringGenerationRef.current
        ) {
            dropPendingQueue(true);
            return;
        }
        const [head] = pendingQueue;
        if (!head) return;
        if (awaiting || starting || configFileBusy || authBusy) return;
        // Defer to a macrotask: any state change before it fires re-runs
        // this effect and clears the timer, so the head is only popped
        // against fresh conditions.
        const id = window.setTimeout(() => {
            // A new credential write or config-file hold may have
            // taken its gate since this effect ran; leave the queue
            // intact — releasing that gate re-runs this effect
            // through `credentialBusy` / `configFileBusy`.
            if (
                isSharedGateBlocked(traktCredentialGate) ||
                isSharedGateBlocked(configFileGate) ||
                isSharedGateBlocked(traktAuthGate)
            ) {
                return;
            }
            // A manual login/switch/save may have started after
            // this effect ran, before its cleanup rendered: the
            // synchronous guard mirror sees it, and the head
            // stays queued instead of being popped into a handler
            // guard that would silently swallow it. The state
            // change re-runs this effect, which reschedules the
            // drain for when the guard clears.
            const guard = drainGuardRef.current;
            if (guard.starting || guard.awaiting || guard.switching || guard.saving) {
                return;
            }
            // Pop from the synchronous mirror: an action enqueued after
            // this effect ran (before its render) is preserved in the
            // rest, and a queue that was dropped meanwhile never runs.
            const [currentHead, ...currentRest] = pendingQueueRef.current;
            if (currentHead !== head) return;
            // A focus regain since the queue formed condemns the
            // queued intent (see queuedDerivationGenRef): drop it
            // with the usual notice instead of draining a switch/
            // login clicked against the pre-edit credentials.
            const queuedGen = queuedDerivationGenRef.current;
            if (queuedGen !== null && !isDerivationCurrent(queuedGen)) {
                dropPendingQueue(true);
                return;
            }
            replacePendingQueue(currentRest);
            if (head === "login") void startLogin(true);
            else void switchToBuiltin(true);
        }, 0);
        return () => window.clearTimeout(id);
    }, [
        pendingQueue,
        savingClientId,
        savingClientSecret,
        switching,
        credentialBusy,
        configFileBusy,
        authBusy,
        awaiting,
        starting,
        replacePendingQueue,
        dropPendingQueue,
        startLogin,
        switchToBuiltin,
    ]);

    const testAuth = useCallback(async () => {
        if (testing) return;
        // ensure_auth can rotate/write the token: same auth gate
        // as the device flow, so it cannot race a restore/reset
        // (or a live login) either.
        if (
            isSharedGateBlocked(configFileGate) ||
            isSharedGateBlocked(traktCredentialGate) ||
            !tryAcquireSharedGate(traktAuthGate, { owner: gateOwner })
        ) {
            addToast(t("cfg_write_in_progress"), true);
            return;
        }
        const flow = beginTraktAuthFlow(traktAuthGate.generation, "testing");
        setTesting(true);
        try {
            const ok = await invoke<boolean>("test_trakt_auth");
            addToast(ok ? t("sync_test_ok") : t("sync_test_fail"), !ok);
            // Explicit action: also refresh the account name. The token was
            // just validated, so this adds only the `/users/settings` read.
            if (ok) await refreshAccount(true);
        } catch (e) {
            const msg = String(e);
            if (msg.includes("NOT_CONFIGURED")) {
                addToast(t("sync_incomplete"), true);
            } else {
                addToast(mapBackendError(e, t), true);
            }
        } finally {
            releaseTraktAuthFlow(flow);
            setTesting(false);
        }
    }, [testing, addToast, t, refreshAccount, gateOwner]);

    // Until the local account status lands, trust the local token file
    // reported by `get_config` (plus the cached username) so an
    // already-connected user never sees the "登录 Trakt" button flash.
    // A cached username alone is not proof of connection: the
    // token may have been deleted since it was cached, and if
    // the status read then fails the UI would claim connected
    // forever. Only the stored-token flag (or the status read)
    // counts; the cache only supplies the name to display.
    const authorized =
        acct === null ? cfg.trakt_token_present === true : acct.authorized === true;
    const displayUsername = authorized ? (acct?.username ?? cachedUsername) : null;
    const connectedLabel = displayUsername
        ? t("trakt_connected_user", { username: displayUsername })
        : t("trakt_connected");
    // Derive the custom-credential row from local config immediately so it
    // never waits on the account-status command.
    const usingCustomClientId = cfg.trakt_client_id.trim() !== "";
    const waiting = starting || awaiting;

    return (
        <>
            <div className="settings-group">
                <ToggleRow
                    label={t("sys_trakt_enabled")}
                    desc={t("sys_trakt_enabled_desc")}
                    checked={cfg.trakt_enabled}
                    onChange={(v) => update("trakt", "enabled", v)}
                />
                {/* One-click Trakt connection */}
                <div className="row trakt-login-row">
                    <div className="row-label">
                        <div>{t("sys_trakt_connection")}</div>
                        <div className="row-desc">
                            {authorized ? connectedLabel : t("trakt_not_connected_title")}
                        </div>
                    </div>
                    <div className="row-control">
                        {waiting ? (
                            <>
                                <button type="button" className="btn" disabled>
                                    {t("trakt_login_waiting")}
                                </button>
                                <button
                                    type="button"
                                    className="btn-text"
                                    disabled={switching || savingClientId}
                                    onClick={() => void cancelLogin()}
                                >
                                    {t("trakt_login_cancel")}
                                </button>
                            </>
                        ) : authorized ? (
                            <>
                                <button
                                    type="button"
                                    className="btn-text"
                                    disabled={starting || pendingQueue.includes("login")}
                                    onClick={() => void startLogin()}
                                >
                                    {t("trakt_reauth")}
                                </button>
                                <button
                                    type="button"
                                    className="btn-text"
                                    disabled={testing}
                                    onClick={() => void testAuth()}
                                >
                                    {testing ? t("sync_testing") : t("test_connection")}
                                </button>
                            </>
                        ) : (
                            <span
                                className="tip-wrap"
                                data-tip={t("trakt_not_connected_desc")}
                            >
                                <button
                                    type="button"
                                    className="btn btn-ink"
                                    disabled={starting || pendingQueue.includes("login")}
                                    onClick={() => void startLogin()}
                                >
                                    {t("trakt_login")}
                                </button>
                            </span>
                        )}
                    </div>
                </div>

                {pendingQueue.length > 0 && (
                    <div className="settings-note trakt-queued-note" role="status">
                        <span>
                            {t("trakt_queued", {
                                action: pendingQueue.map(queuedActionLabel).join(" → "),
                            })}
                        </span>
                        <button
                            type="button"
                            className="btn-text"
                            onClick={cancelPendingQueue}
                        >
                            {t("trakt_queued_cancel")}
                        </button>
                    </div>
                )}

                <HostScopeRow
                    gateKey="trakt.enable_host"
                    label={t("sync_host_scope")}
                    desc={t("sync_host_scope_desc")}
                    customLabel={t("sys_trakt_host")}
                    customDesc={t("sys_trakt_host_desc")}
                    rawHost={cfg.trakt_enable_host}
                    placeholder={t("sys_trakt_host_placeholder")}
                    onCommit={(next) => update("trakt", "enable_host", next)}
                />

                {awaiting && deviceCode && (
                    <div className="trakt-await-meta">
                        <button
                            type="button"
                            className="btn-text dim trakt-code-hint"
                            onClick={() => void copyCode()}
                        >
                            {t("trakt_login_code_hint", { code: deviceCode })}
                        </button>
                        <div className="settings-note trakt-limit-note">
                            {t("trakt_limit_hint")}
                        </div>
                    </div>
                )}

                {usingCustomClientId && (
                    <div className="row">
                        <div className="row-label">
                            <div>
                                {t("sys_trakt_credentials")}
                                <span className="inline-tag">
                                    {t("trakt_custom_client_tag")}
                                </span>
                            </div>
                            <div className="row-desc">
                                {t("sys_trakt_custom_client_desc")}
                            </div>
                        </div>
                        {acct?.has_builtin_client_id && (
                            <div className="row-control">
                                <button
                                    type="button"
                                    className="btn-text"
                                    disabled={
                                        switching ||
                                        awaiting ||
                                        starting ||
                                        pendingQueue.includes("switch")
                                    }
                                    onClick={() => void switchToBuiltin()}
                                >
                                    {t("trakt_switch_builtin")}
                                </button>
                            </div>
                        )}
                    </div>
                )}

                {(invalidClient || acct?.has_effective_client_id === false) && (
                    <div className="settings-note trakt-hint">
                        {invalidClient
                            ? acct?.has_builtin_client_id === false
                                ? t("trakt_invalid_client_custom")
                                : t("trakt_invalid_client")
                            : t("trakt_no_client")}
                    </div>
                )}

                <ToggleRow
                    label={t("sys_trakt_dup")}
                    desc={t("sys_trakt_dup_desc")}
                    checked={cfg.trakt_allow_duplicate}
                    onChange={(v) => update("trakt", "allow_duplicate", v)}
                />
                {cfg.trakt_allow_duplicate && (
                    <NumberRow
                        label={t("sys_trakt_dup_throttle")}
                        desc={t("sys_trakt_dup_throttle_desc")}
                        value={cfg.trakt_duplicate_throttle_secs}
                        min={DUP_THROTTLE_MIN}
                        max={DUP_THROTTLE_MAX}
                        unit="s"
                        onCommit={(v) => update("trakt", "duplicate_throttle_secs", v)}
                        onClamp={() =>
                            addToast(t("sys_trakt_dup_throttle_invalid"), true)
                        }
                    />
                )}
            </div>

            {/* Advanced: custom Trakt API application */}
            <div className="settings-group">
                <div
                    className="row"
                    role="button"
                    tabIndex={0}
                    aria-expanded={advancedOpen}
                    style={{ cursor: "pointer" }}
                    onClick={() => setAdvancedOpen((v) => !v)}
                    onKeyDown={(e) => {
                        if (isImeComposing(e)) return;
                        if (e.key === "Enter" || e.key === " ") {
                            e.preventDefault();
                            setAdvancedOpen((v) => !v);
                        }
                    }}
                >
                    <div className="row-label">
                        <div>{t("trakt_advanced_title")}</div>
                        <div className="row-desc">{t("trakt_advanced_desc")}</div>
                    </div>
                    <div className="row-control">
                        <ChevronIcon open={advancedOpen} />
                    </div>
                </div>
                {advancedOpen && (
                    <>
                        <InputRow
                            label={t("sys_trakt_id")}
                            desc={t("sys_trakt_id_desc")}
                            value={cfg.trakt_client_id}
                            placeholder={t("sys_trakt_id_placeholder")}
                            mono
                            disabled={
                                savingClientId ||
                                savingClientSecret ||
                                switching ||
                                credentialBusy
                            }
                            onCommit={(v) => void commitClientId(v)}
                        />
                        <InputRow
                            label={t("sys_trakt_secret")}
                            desc={t("sys_trakt_secret_desc")}
                            value={cfg.trakt_client_secret}
                            placeholder={t("sys_trakt_secret_placeholder")}
                            mono
                            disabled={
                                savingClientId ||
                                savingClientSecret ||
                                switching ||
                                credentialBusy
                            }
                            onCommit={(v) => void commitClientSecret(v)}
                        />
                    </>
                )}
            </div>

            <div className="settings-note trakt-attribution">
                {t("trakt_attribution")}
            </div>
        </>
    );
}

export default TraktSection;
