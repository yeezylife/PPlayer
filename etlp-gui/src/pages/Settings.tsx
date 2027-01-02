import { useCallback, useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { DisplaySettings } from "../display";
import { useI18n } from "../i18n";
import type { MappingJumpIntent, UpdateInstallState } from "../App";
import { useWindowActivity } from "../hooks/useWindowActivity";
import {
    createKeyedSerialQueue,
    createWaitLatestLoad,
    observeGateSettleReload,
    releaseSharedHold,
    sharedGateSettleEpoch,
    tryAcquireSharedHold,
} from "./sharedGateLogic";
import { configFileGate, configGateRegistry } from "./configGates";
import { mapBackendError, patch, type ConfigDto } from "./settings/types";
import {
    ConfigGateOwnerContext,
    clearConfigSnapshotStale,
    configSnapshotGeneration,
    gateDerivationGeneration,
    isConfigSnapshotStale,
} from "./settings/gatePlumbing";
import AppearanceSection from "./settings/AppearanceSection";
import ConfigSection from "./settings/ConfigSection";
import PlayerSection from "./settings/PlayerSection";
import VersionPreferSection from "./settings/VersionPreferSection";
import NetworkSection from "./settings/NetworkSection";
import BangumiSection from "./settings/BangumiSection";
import TraktSection from "./settings/TraktSection";
import SyncRecordsSection from "./settings/SyncRecordsSection";
import LogSettingsSection from "./settings/LogSettingsSection";
import SystemSection from "./settings/SystemSection";

// The config-write gate registry and its named gates live in
// `configGates.ts`: the service start/stop toggle in `App` holds
// one of them, so both sides share the same registry instance.
// The sections live in `./settings/`; this shell owns the config
// snapshot, the scalar-write serialization, and the gate
// settle-reload observer every section writes through.

/**
 * Per-field serial chain for scalar `update()` writes (and the
 * autostart toggle, the same controlled-checkbox shape outside
 * the config file), module-level like the gates: a write started
 * by a previous Settings mount is still in flight when the
 * remounted section toggles the same field, and the two must
 * land — backend and snapshot alike — in click order, not
 * completion order. Different fields co-run as before.
 */
const scalarWriteQueue = createKeyedSerialQueue();

export type SectionTab =
    | "player"
    | "version-prefer"
    | "bangumi"
    | "trakt"
    | "sync-records"
    | "log-settings"
    | "appearance"
    | "system"
    | "network"
    | "config";

interface Props {
    section: SectionTab;
    addToast: (msg: string, err?: boolean) => void;
    display: DisplaySettings;
    onDisplayChange: (patch: Partial<DisplaySettings>) => void;
    // Local deviation: portable custom app icon (Appearance).
    customIconUrl?: string | null;
    onCustomIconChange?: (url: string | null) => void;
    onAbout: () => void;
    updateInstall: UpdateInstallState;
    pendingMappingJump?: MappingJumpIntent | null;
    onConsumeMappingJump?: (seq: number) => void;
    pendingSyncNotifyJump?: { seq: number } | null;
    onConsumeSyncNotifyJump?: (seq: number) => void;
    staticMotion?: boolean;
}

/**
 * Persistent get_config failure state (Local deviation): shows the
 * backend error verbatim (it names the invalid file/field) and a retry
 * that re-runs loadConfig, e.g. after fixing the file via ConfigSection.
 * Reuses the existing "Refresh" label; no dedicated i18n key exists.
 */
function ConfigErrorState({
    message,
    onRetry,
}: {
    message: string;
    onRetry: () => Promise<boolean | void>;
}) {
    const t = useI18n();
    return (
        <div style={{ padding: 40, textAlign: "center" }}>
            <div className="field-status err" style={{ fontSize: 13, marginBottom: 16 }}>
                {message}
            </div>
            <button className="btn btn-primary" onClick={() => void onRetry()}>
                {t("sync_refresh_confirm_ok")}
            </button>
        </div>
    );
}

export default function Settings({
    section,
    addToast,
    display,
    onDisplayChange,
    customIconUrl = null,
    onCustomIconChange = () => {},
    onAbout,
    updateInstall,
    pendingMappingJump,
    onConsumeMappingJump,
    pendingSyncNotifyJump,
    onConsumeSyncNotifyJump,
    staticMotion = false,
}: Props) {
    const t = useI18n();
    const [cfg, setCfg] = useState<ConfigDto | null>(null);
    // Local deviation: a failed get_config (e.g. hand-edited invalid
    // config) is a persistent error state, not eternal loading, so the
    // user can reach ConfigSection (edit/backup/reset) and fix it.
    const [cfgError, setCfgError] = useState<string | null>(null);
    const [autostart, setAutostart] = useState(false);
    // Loads wait out supersession (see createWaitLatestLoad):
    // every `await loadConfig()` — update failure, restore/reset,
    // Trakt resync, the settle observer — resolves only once a
    // load at least as new has applied, so a gate released right
    // after the await never re-enables writers against a snapshot
    // the superseding load has not refreshed yet.
    const [configLoader] = useState(createWaitLatestLoad);
    // Upstream IA caching: the snapshot is loaded once when first
    // entering a config-backed section and reused across section
    // switches; it reloads on window refocus (deferred while on
    // Appearance, below), after a failed load, and via the gate
    // settle-reload observer below.
    const loadedRef = useRef(false);
    // A focus regain means the file may have been hand-edited
    // while the window was away, so the cached snapshot is stale
    // until a load that started after the regain lands. Writers
    // refuse while stale: a whole-table value (subject map, tag
    // list, version preferences) built from the pre-edit snapshot
    // would silently swallow the hand edit. The generation also
    // condemns writes queued before the regain but executing
    // after it — their values were captured from the same
    // pre-edit snapshot, and a reload landing first does not
    // re-derive them. The state itself is module-level (see
    // gatePlumbing) and the regain is recorded by the resident
    // `AppInner`, not here: a gated derivation started by a
    // previous mount must be condemned even by a regain that
    // happens while Settings is unmounted (on Overview), and its
    // `update` closure must read the same generation.
    // Not React state: no render depends on staleness (sections
    // stay mounted with their drafts; only writes refuse), and
    // `update` must see it synchronously.
    // This mount's gate-ownership token, plus the gates already
    // busy at first render (a previous mount's writes still in
    // flight). The snapshot is taken during render, not in the
    // observer effect below, so a write settling in the
    // render→effect gap is still caught as foreign.
    const [gateOwner] = useState<object>(() => ({}));
    const [initialBusyGates] = useState(
        () =>
            new Map(
                [...configGateRegistry.gates.values()]
                    .filter((gate) => gate.busy)
                    .map((gate) => [gate, gate.generation] as const),
            ),
    );
    const initialBusyConsumedRef = useRef(false);
    // Same render-time snapshot for scalar patches shared-holding
    // the config-file gate (all a previous mount's — this mount
    // has taken none yet), so one settling in the render→effect
    // gap still reloads the snapshot its setCfg never reached.
    const [initialSharedHolds] = useState(
        () =>
            new Map(
                [...configGateRegistry.gates.values()]
                    .filter((gate) => gate.sharedHolders > 0)
                    .map(
                        (gate) =>
                            [
                                gate,
                                {
                                    holders: gate.sharedHolders,
                                    generation: gate.sharedGeneration,
                                },
                            ] as const,
                    ),
            ),
    );

    const loadConfig = useCallback(
        () =>
            configLoader.load(async (isCurrent) => {
                const staleGenAtStart = configSnapshotGeneration();
                for (;;) {
                    const settleEpoch = sharedGateSettleEpoch();
                    // Local deviation: get_config and get_autostart are decoupled
                    // (allSettled, not Promise.all) so one failure cannot drop the
                    // other's result — an invalid config must not lose autostart,
                    // and an autostart query failure must not blank Settings.
                    const [cfgResult, autostartResult] = await Promise.allSettled([
                        invoke<ConfigDto>("get_config"),
                        invoke<boolean>("get_autostart"),
                    ]);
                    // A newer load (section/language change, retry,
                    // restore/reset) supersedes this one; its result
                    // must not be overwritten by this older completion.
                    // Resolving `false` hands the wait to that newer
                    // load (createWaitLatestLoad): this caller still
                    // resolves only after an applied snapshot lands,
                    // so no gate releases into the gap.
                    if (!isCurrent()) return false;
                    // A gated write settled while this load was reading: the
                    // snapshot may predate it, and applying it now would
                    // clobber the write's own setCfg (same mount) or resurrect
                    // the pre-write table (previous mount, whose settle reload
                    // this may be racing). Re-read instead of applying; the
                    // loop only repeats while writes keep settling.
                    if (settleEpoch !== sharedGateSettleEpoch()) continue;
                    // A focus regain during this load may have
                    // hand-edited the file after this read started:
                    // the snapshot still applies (it is the newest
                    // read available), but staleness survives it,
                    // so writers keep refusing and the deferred /
                    // superseding reload still runs. Only a load
                    // that started after the last regain clears it.
                    clearConfigSnapshotStale(staleGenAtStart);
                    if (cfgResult.status === "fulfilled") {
                        setCfg(cfgResult.value);
                        setCfgError(null);
                        loadedRef.current = true;
                    } else {
                        setCfg(null);
                        setCfgError(mapBackendError(cfgResult.reason, t));
                        loadedRef.current = false;
                    }
                    if (autostartResult.status === "fulfilled") {
                        setAutostart(autostartResult.value);
                    } else {
                        addToast(mapBackendError(autostartResult.reason, t), true);
                    }
                    return true;
                }
            }),
        [addToast, t, configLoader],
    );

    useEffect(() => {
        // Appearance only reads local display preferences (and the
        // custom-icon file); skip config loading while on
        // Appearance so a broken config never blocks or toasts
        // there. Config is the recovery path and loads too, so
        // its error banner can show.
        if (section === "appearance") return;
        if (loadedRef.current && !isConfigSnapshotStale()) return;
        const init = setTimeout(loadConfig, 0);
        return () => clearTimeout(init);
    }, [loadConfig, section]);

    // A previous Settings mount's gated write (subject-map import,
    // Trakt credential save, tag save, restore/reset) settles
    // against a snapshot this mount loaded before it landed: its
    // own setCfg went to the unmounted mount. Reload before
    // writers re-enable — the observer holds each settled gate's
    // reloadPending until the reload lands, so no writer can
    // build a whole-table write on the stale snapshot and swallow
    // the landed one. This mount's own writes refreshed cfg
    // before releasing and trigger nothing. Registered here, not
    // in the sections, so it also covers a write settling while
    // the initial load is still in flight and no section has
    // mounted yet. Latest loadConfig rides a ref so a language
    // change does not re-register (and re-consume the initial
    // busy snapshot).
    const loadConfigRef = useRef(loadConfig);
    useEffect(() => {
        loadConfigRef.current = loadConfig;
    }, [loadConfig]);
    useEffect(() => {
        const initialBusyGenerations = initialBusyConsumedRef.current
            ? undefined
            : initialBusyGates;
        initialBusyConsumedRef.current = true;
        const observer = observeGateSettleReload(configGateRegistry, {
            owner: gateOwner,
            reload: () => loadConfigRef.current(),
            initialBusyGenerations,
            initialSharedHolds: initialBusyGenerations ? initialSharedHolds : undefined,
        });
        return () => observer.dispose();
    }, [gateOwner, initialBusyGates, initialSharedHolds]);

    // One scalar write, executed through the per-field chain in
    // `update` below. The config-file shared hold is taken by
    // `update` when the write is queued and released in the
    // `finally` here, after the snapshot update (or failure
    // reload): its settlement advances the settle epoch, so a
    // loadConfig that read before the patch landed re-reads
    // instead of overwriting the patch's snapshot update with
    // its pre-patch snapshot.
    const writeScalarField = useCallback(
        async (
            sec: string,
            key: string,
            value: unknown,
            staleGenAtQueue: number,
        ): Promise<boolean> => {
            try {
                // Queued before a focus regain, executing after
                // it: the value was captured from the pre-edit
                // snapshot, so landing it now could swallow the
                // hand edit even if the reload already refreshed
                // the snapshot. Refuse; the caller re-derives
                // against the fresh snapshot on retry.
                if (staleGenAtQueue !== configSnapshotGeneration()) {
                    addToast(t("cfg_write_in_progress"), true);
                    return false;
                }
                await patch(sec, key, value);
                // The ConfigDto flattens some sections with a `${section}_`
                // prefix (trakt_, bangumi_, gui_) and others without one. Set
                // both shapes so optimistic UI (e.g. toggles bound directly to
                // cfg) reflects immediately regardless of the field's naming.
                const flat = key.replace(/\./g, "_");
                const direct =
                    sec === "server" && flat === "listen_port"
                        ? { listen_port: value }
                        : {};
                // A `null` patch clears an optional config value
                // (player_path, download_dir), but the DTO
                // represents "absent" as `""`, never `null`.
                // Snapshotting the raw `null` left the path rows
                // comparing local `""` against `null`, so every
                // blur re-committed the clear (and fed `null`
                // into a controlled input).
                const snapshotValue = value ?? "";
                setCfg((prev) =>
                    prev
                        ? ({
                              ...prev,
                              ...direct,
                              [flat]: snapshotValue,
                              [`${sec}_${flat}`]: snapshotValue,
                          } as ConfigDto)
                        : prev,
                );
                return true;
            } catch (e) {
                addToast(mapBackendError(e, t), true);
                // A save can fail after the backend already persisted the
                // field (e.g. Trakt token cleanup failed). Reload the
                // authoritative config so the UI never keeps stale
                // state — awaited, not fired and forgotten: a gated
                // caller releases its gate when this resolves, and
                // releasing before the reload lands would let the
                // next whole-table write build on the pre-failure
                // snapshot and swallow whatever did persist. (The
                // settle observer cannot cover this: the write is
                // this mount's own, so it triggers no reload.)
                await loadConfig();
                return false;
            } finally {
                releaseSharedHold(configFileGate, { owner: gateOwner });
            }
        },
        [addToast, t, loadConfig, gateOwner],
    );

    // Same-field writes serialize on the module-level chain: a
    // rapid double toggle issues two opposite values before the
    // first patch lands (the checkbox DOM state flips ahead of
    // the snapshot), and concurrent invokes completing out of
    // order would leave the file and `cfg` showing the earlier
    // click. Queued behind its predecessor, the second write
    // patches after the first settles — snapshot update or
    // failure reload included — so both end at the latest
    // click. Different fields co-run. A gated writer awaiting
    // its write simply waits out a plain write to the same
    // field queued ahead of it; the plain write waits on no
    // gate, so the chain cannot deadlock against the field gate
    // the writer holds.
    const update = useCallback(
        (sec: string, key: string, value: unknown): Promise<boolean> => {
            // Scalar writers take no field gate, so they shared-
            // hold the config-file gate from the moment the
            // write is queued until its patch settles: a
            // whole-file restore/reset (the exclusive side, via
            // acquire-all) refuses while any patch is
            // in flight instead of letting it land after — and
            // overwrite fields of — the restored file, and a
            // patch starting during a restore (or its settle
            // reload) refuses instead of patching the file being
            // replaced. Shared holds never exclude each other,
            // so patches to different fields co-run (same-field
            // writes are serialized by the chain in `update`),
            // and a gated writer — already excluding restore
            // through its field gate — patches through here
            // without self-rejecting. Refusing returns `false` without
            // the optimistic setCfg, so the control keeps
            // showing the authoritative value. Taking the hold
            // at queue time, not when the chain reaches the
            // write, is load-bearing: a predecessor settling
            // (a previous mount's write to this field) triggers
            // the settle reload, and a queued write that only
            // then tried to acquire would refuse against that
            // `reloadPending` and drop the user's latest click.
            // Already holding, it patches after its predecessor
            // and the reload's epoch check re-reads past it.
            //
            // One exception to the settle-reload refusal: a patch
            // issued by a gated writer for this very field (this
            // mount holds its field gate — a subject-map import
            // still fetching, a tag save, a credential save)
            // proceeds through `reloadPending`. That pending
            // reload can only be a previous mount's scalar patch
            // settling (a restore/reset could not have run while
            // the field gate was held), it refreshes a field the
            // writer's whole-table value does not build on, and
            // the epoch makes it re-read past this patch — so
            // refusing would fail a safe write for a reload that
            // was never about its field. A plain scalar patch
            // still refuses: its value may derive from the stale
            // snapshot the reload is replacing.
            // Known-stale snapshot (focus regain, reload not yet
            // landed — deferred while on Appearance): refuse
            // before taking any hold, so no whole-table value
            // built from the pre-edit snapshot can land.
            if (isConfigSnapshotStale()) {
                addToast(t("cfg_write_in_progress"), true);
                return Promise.resolve(false);
            }
            const field = `${sec}.${key}`;
            const gatedWriterPatch = [...configGateRegistry.gates.entries()].find(
                ([gateKey, gate]) =>
                    gate.busy &&
                    gate.owner === gateOwner &&
                    (gateKey === `tag:${field}` ||
                        (gateKey === "subject-map" && field === "bangumi.subject_map") ||
                        (gateKey === "trakt-credentials" &&
                            (field === "trakt.client_id" ||
                                field === "trakt.client_secret"))),
            )?.[1];
            // A gated writer's value was derived when it took its
            // gate — before the import fetch / mapping validation
            // / tag-commit queue / credential settle wait — not
            // now. If a focus regain (hand edit) intervened, the
            // reload it triggered may already have cleared the
            // stale flag above, but it cannot re-derive this
            // whole-table value: landing it would overwrite the
            // hand edit with the pre-edit table. Refuse against
            // the derivation generation stamped at gate
            // acquisition (see gatePlumbing); the caller retains
            // its input / can retry against the fresh snapshot.
            // The same generation rides the scalar queue below,
            // so a regain between enqueue and execution refuses
            // there too. Ungated scalar values are derived at
            // this call, so they capture the current generation.
            const derivationGen = gatedWriterPatch
                ? gateDerivationGeneration(gatedWriterPatch)
                : undefined;
            if (
                derivationGen !== undefined &&
                derivationGen !== configSnapshotGeneration()
            ) {
                addToast(t("cfg_write_in_progress"), true);
                return Promise.resolve(false);
            }
            if (
                !tryAcquireSharedHold(configFileGate, {
                    owner: gateOwner,
                    allowReloadPending: gatedWriterPatch !== undefined,
                })
            ) {
                addToast(t("cfg_write_in_progress"), true);
                return Promise.resolve(false);
            }
            const staleGenAtQueue = derivationGen ?? configSnapshotGeneration();
            return scalarWriteQueue.run(field, () =>
                writeScalarField(sec, key, value, staleGenAtQueue),
            );
        },
        [addToast, t, gateOwner, writeScalarField],
    );

    // Same controlled-checkbox double-toggle shape as a scalar
    // field, outside the config file: serialize on the same
    // chain (a dotless key cannot collide with a `sec.key`
    // field) so the OS registration and the snapshot end at the
    // latest click, not the last invoke to complete.
    const handleAutostart = useCallback(
        (enabled: boolean) =>
            scalarWriteQueue.run("autostart", async () => {
                try {
                    await invoke("set_autostart", { enabled });
                    setAutostart(enabled);
                    addToast(enabled ? t("autostart_on") : t("autostart_off"));
                } catch (e) {
                    addToast(mapBackendError(e, t), true);
                }
            }),
        [addToast, t],
    );

    // Local deviation: ConfigSection needs no cfg (edit/backup/reset
    // act on the file directly), so it renders even while loading or
    // when the config is invalid — it is the recovery path. The error
    // banner stays visible above it until a reload succeeds.

    // Unified proxy commit: same gate discipline as a scalar
    // `update()` — shared-hold the config-file gate from queue
    // time (refusing, with feedback, while a restore/reset or
    // its settle reload owns the file) and serialize on the
    // per-field chain so two commits land in click order across
    // remounts. The backend writes both proxy fields atomically
    // via `update_proxy_url`; the snapshot mirrors that.
    const commitUnifiedProxy = useCallback(
        (proxyUrl: string | null): Promise<boolean> => {
            if (isConfigSnapshotStale()) {
                addToast(t("cfg_write_in_progress"), true);
                return Promise.resolve(false);
            }
            if (!tryAcquireSharedHold(configFileGate, { owner: gateOwner })) {
                addToast(t("cfg_write_in_progress"), true);
                return Promise.resolve(false);
            }
            const staleGenAtQueue = configSnapshotGeneration();
            return scalarWriteQueue.run("proxy_url", async () => {
                try {
                    if (staleGenAtQueue !== configSnapshotGeneration()) {
                        addToast(t("cfg_write_in_progress"), true);
                        return false;
                    }
                    await invoke("update_proxy_url", { proxyUrl });
                    const next = proxyUrl ?? "";
                    setCfg((prev) =>
                        prev ? { ...prev, proxy_http: next, proxy_https: next } : prev,
                    );
                    return true;
                } catch (e) {
                    addToast(mapBackendError(e, t), true);
                    // Awaited like scalar writes: releasing the
                    // hold before the reload lands would let the
                    // next writer build on the pre-failure
                    // snapshot.
                    await loadConfig();
                    return false;
                } finally {
                    releaseSharedHold(configFileGate, { owner: gateOwner });
                }
            });
        },
        [addToast, t, gateOwner, loadConfig],
    );

    // The cached cfg is reused across section switches; when the
    // window regains focus (e.g. returning from "edit config" in
    // an external editor) the snapshot is stale until re-read, so
    // hand edits to config.toml show up without leaving Settings
    // and no writer can build on the pre-edit table. Recording
    // the regain is the resident `AppInner`'s job (it must also
    // happen while Settings is unmounted, on Overview); this
    // effect is only the reload half, and its passive timing
    // runs after the recorder's layout effect, so the reload
    // captures the post-regain generation. On Appearance the
    // re-read defers until a config-backed section is entered (a
    // broken config must not toast or block there) — staleness
    // is still recorded by `AppInner`, so switching sections
    // afterwards reloads instead of reusing the pre-edit
    // snapshot. A remount after a regain recorded while
    // unmounted likewise loads fresh (loadedRef starts false)
    // and that load clears staleness.
    const { focused } = useWindowActivity();
    const prevFocusedRef = useRef(focused);
    useEffect(() => {
        const wasFocused = prevFocusedRef.current;
        prevFocusedRef.current = focused;
        // Reload even with no snapshot yet: a load still in
        // flight started before the hand edit, and its result
        // must not clear staleness it predates (generation check
        // in loadConfig); the reload below supersedes it, and an
        // error state retries.
        if (focused && !wasFocused && section !== "appearance") {
            void loadConfigRef.current();
        }
    }, [focused, section]);

    // Appearance depends solely on local display preferences, so
    // it renders before the config loading/error gate (never
    // flashes loading or blocks on a broken config).
    let content: ReactNode;
    if (section === "appearance")
        content = (
            <AppearanceSection
                display={display}
                onDisplayChange={onDisplayChange}
                staticMotion={staticMotion}
                customIconUrl={customIconUrl}
                onCustomIconChange={onCustomIconChange}
                addToast={addToast}
            />
        );
    // Local deviation: ConfigSection needs no cfg (edit/backup/reset
    // act on the file directly), so it renders even while loading or
    // when the config is invalid — it is the recovery path. The error
    // banner stays visible above it until a reload succeeds.
    else if (section === "config")
        content = (
            <>
                {cfgError && <ConfigErrorState message={cfgError} onRetry={loadConfig} />}
                <ConfigSection addToast={addToast} onConfigRestored={loadConfig} />
            </>
        );
    else if (!cfg) {
        // Local deviation: sections that need cfg show the load error
        // (with retry) instead of loading forever when get_config failed.
        content = cfgError ? (
            <ConfigErrorState message={cfgError} onRetry={loadConfig} />
        ) : (
            <div style={{ color: "var(--text-3)", padding: 40, textAlign: "center" }}>
                {t("loading")}
            </div>
        );
    } else if (section === "player")
        content = <PlayerSection cfg={cfg} update={update} addToast={addToast} />;
    else if (section === "version-prefer")
        content = <VersionPreferSection cfg={cfg} update={update} />;
    else if (section === "network")
        content = (
            <NetworkSection
                cfg={cfg}
                update={update}
                onCommitUnifiedProxy={commitUnifiedProxy}
                addToast={addToast}
            />
        );
    else if (section === "bangumi")
        content = (
            <BangumiSection
                cfg={cfg}
                update={update}
                addToast={addToast}
                pendingMappingJump={pendingMappingJump}
                onConsumeMappingJump={onConsumeMappingJump}
            />
        );
    else if (section === "trakt")
        content = (
            <TraktSection
                cfg={cfg}
                update={update}
                addToast={addToast}
                reloadConfig={loadConfig}
            />
        );
    else if (section === "sync-records")
        content = (
            <SyncRecordsSection
                cfg={cfg}
                update={update}
                pendingSyncNotifyJump={pendingSyncNotifyJump}
                onConsumeSyncNotifyJump={onConsumeSyncNotifyJump}
                staticMotion={staticMotion}
            />
        );
    else if (section === "log-settings")
        content = <LogSettingsSection cfg={cfg} update={update} addToast={addToast} />;
    else if (section === "system")
        content = (
            <SystemSection
                cfg={cfg}
                update={update}
                autostart={autostart}
                onAutostart={handleAutostart}
                addToast={addToast}
                onAbout={onAbout}
                updateInstall={updateInstall}
            />
        );
    else content = null;
    return (
        <ConfigGateOwnerContext.Provider value={gateOwner}>
            {content}
        </ConfigGateOwnerContext.Provider>
    );
}
