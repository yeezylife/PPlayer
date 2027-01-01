import {
    createContext,
    useContext,
    useState,
    useEffect,
    useLayoutEffect,
    useCallback,
    useRef,
    useMemo,
    useSyncExternalStore,
} from "react";
import type { ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
    ACCENT_PRESETS,
    type LangMode,
    type ThemeMode,
    type DisplaySettings,
    type UiStyle,
} from "../display";
import {
    SelectMenu,
    SegmentedControl,
    type SelectOption,
} from "../components/SelectMenu";
import { useI18n } from "../i18n";
import type { I18nKey } from "../i18n";
import type { MappingJumpIntent, UpdateInstallState } from "../App";
import { mapUpdateError } from "../updateHelpers";
import {
    clearSavedCustomHosts,
    createSavedCustomHostStore,
    evaluateHostAdd,
    forgetSavedCustom,
    parseHostList,
    rememberSavedCustom,
    resolveSavedCustom,
    settleHostAdd,
} from "./hostScope";
import { isImeComposing } from "../keyboardLogic";
import {
    canStartMappingDrag,
    finishMappingMutation,
    fmtMappingEntry,
    mappingEntryIndex,
    parseMappingEntry,
    isMappingDragPointer,
    isMappingDragRelease,
    mappingDragMoveAction,
    tryStartMappingMutation,
    type MappingMutationKind,
} from "./subjectMapLogic";
import {
    createKeyedSerialQueue,
    createLatestRequestGuard,
    createSharedGate,
    createWaitLatestLoad,
    isSharedGateBlocked,
    isSharedGateOccupied,
    observeGateSettleReload,
    releaseAllSharedGates,
    releaseSharedGate,
    releaseSharedGateIfGeneration,
    releaseSharedHold,
    sharedGateFor,
    sharedGateSettleEpoch,
    subscribeSharedGate,
    subscribeSharedGateRegistry,
    tryAcquireAllSharedGates,
    tryAcquireGateIfRegistryIdle,
    tryAcquireSharedGate,
    tryAcquireSharedHold,
    type SharedGate,
} from "./sharedGateLogic";
import {
    canStartTagMutation,
    scopedTagIndex,
    type TagMutationKind,
} from "./tagListLogic";
import {
    enqueueTraktAction,
    settleTraktQueueAfterCredentialWrite,
    type TraktPendingAction,
} from "./traktPendingQueue";
import { createTraktTerminalBuffer } from "./traktTerminalBuffer";
import { createTraktUsernameCacheGuard } from "./traktUsernameCacheGuard";
import { useModalFocusTrap } from "../hooks/useModalFocusTrap";
import {
    bangumiAuthGate,
    configFileGate,
    configGateRegistry,
    subjectMapMutationGate,
    traktAuthGate,
    traktCredentialGate,
    updateGate,
} from "./configGates";

// The config-write gate registry and its named gates live in
// `configGates.ts`: the service start/stop toggle in `App` holds
// one of them, so both sides share the same registry instance.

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
 * HostScope switch-back targets, module-level for the same
 * reason as the gates: switching to "all servers" persists only
 * ".", so the custom list lives nowhere in the config, and
 * component memory lost it on navigation away and back.
 * Cleared when a restore/reset settles (the file it was
 * remembered against was replaced, possibly by an identical
 * "." the raw-value check cannot tell apart).
 */
const savedCustomHostStore = createSavedCustomHostStore();

/**
 * Token identifying the current Settings mount, recorded as the
 * owner of every gate acquisition it starts. The settle-reload
 * observer compares against it: a write owned by a previous
 * mount refreshed a snapshot that no longer exists, so its
 * settlement must reload the live one before writers re-enable;
 * this mount's own writes already refreshed it before releasing.
 */
const ConfigGateOwnerContext = createContext<object | null>(null);

function useConfigGateOwner(): object | null {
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
function useSharedGateBusy(gate: SharedGate): boolean {
    const subscribe = useCallback(
        (listener: () => void) => subscribeSharedGate(gate, listener),
        [gate],
    );
    return useSyncExternalStore(subscribe, () => isSharedGateBlocked(gate));
}

/** Whether any registered config-write gate blocks writers. */
function useAnyConfigGateBusy(): boolean {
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

// ── Types ──────────────────────────────────────────────────────────────────────

interface ConfigDto {
    listen_port: number;
    player: string;
    fullscreen: boolean;
    disable_audio: boolean;
    player_path: string;
    version_prefer: string[];
    subtitle_priority: string[];
    sub_extract_priority: string[];
    pretty_title: boolean;
    kill_process_at_start: boolean;
    version_prefer_for_playlist: boolean;
    proxy_http: string;
    proxy_https: string;

    proxy_enabled: boolean;
    redirect_check_host: string[];
    skip_certificate_verify: boolean;
    log_level: string;
    log_max_size_mb: number;
    log_max_files: number;
    mix_log: boolean;
    item_limit: number;
    version_filter: string;
    speed_limit_mb: number;
    download_dir: string;
    silent_start: boolean;
    check_update: boolean;
    update_channel: string;
    sync_notify_mode: string;
    local_playback_history: boolean;
    disable_progress_report: boolean;
    completion_percent: number;
    resume_rewind_sec: number;
    chapters_priority: string;
    trakt_client_id: string;
    trakt_client_secret: string;
    trakt_user_name: string;
    /** Whether a stored Trakt token exists (no network call required). */
    trakt_token_present?: boolean;
    trakt_enabled: boolean;
    trakt_enable_host: string;
    trakt_allow_duplicate: boolean;
    trakt_duplicate_throttle_secs: number;
    bangumi_access_token: string;
    bangumi_enabled: boolean;
    bangumi_enable_host: string;
    bangumi_username: string;
    bangumi_private: boolean;
    bangumi_genres: string;
    bangumi_subject_map: string[];
    bangumi_mark_watching: boolean;
    bangumi_auto_mark_subject_watched: boolean;
    bangumi_history_follow_media_server: boolean;
    bangumi_allow_duplicate: boolean;
    bangumi_duplicate_throttle_secs: number;
    bangumi_date_preference: string;
    tmdb_api_key: string;
    config_path: string;
}

export type SectionTab =
    | "player"
    | "version-prefer"
    | "network"
    | "download"
    | "config"
    | "system"
    | "bangumi"
    | "trakt";

interface Props {
    section: SectionTab;
    addToast: (msg: string, err?: boolean) => void;
    display: DisplaySettings;
    onDisplayChange: (patch: Partial<DisplaySettings>) => void;
    customIconUrl: string | null;
    onCustomIconChange: (url: string | null) => void;
    onAbout: () => void;
    updateInstall: UpdateInstallState;
    pendingMappingJump?: MappingJumpIntent | null;
    onConsumeMappingJump?: (seq: number) => void;
}

interface CustomIconInfo {
    data_url: string;
}

// ── Delta patch ────────────────────────────────────────────────────────────────

async function patch(section: string, key: string, value: unknown): Promise<void> {
    await invoke("update_config_field", { section, key, value });
}

type UpdateFn = (section: string, key: string, value: unknown) => Promise<boolean>;

// ── Helpers ────────────────────────────────────────────────────────────────────

/**
 * Map a backend error to a localized message.
 *
 * Backend commands return English strings or sentinels; known sentinels are
 * translated, anything else falls back to the raw message (kept verbose for
 * diagnosing unexpected failures).
 */
function mapBackendError(e: unknown, t: ReturnType<typeof useI18n>): string {
    const msg = String(e);
    if (msg.includes("NOT_CONFIGURED")) return t("sync_not_configured");
    if (msg.includes("SERVICE_NOT_RUNNING")) return t("sync_start_service_first");
    if (msg.includes("SERVICE_RUNNING")) return t("cache_stop_first");
    return msg;
}

/** Format a byte count as a human-readable string (B / KB / MB / GB). */
function formatBytes(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    const units = ["KB", "MB", "GB", "TB"];
    let value = bytes / 1024;
    let i = 0;
    while (value >= 1024 && i < units.length - 1) {
        value /= 1024;
        i += 1;
    }
    return `${value.toFixed(value < 10 ? 2 : 1)} ${units[i]}`;
}

function delay(ms: number): Promise<void> {
    return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function randomBetween(min: number, max: number): number {
    return min + Math.random() * (max - min);
}

function mapRestoreError(e: unknown, t: ReturnType<typeof useI18n>): string {
    const msg = String(e);
    if (msg.includes("open zip")) return t("cfg_restore_error_read");
    if (msg.includes("read zip")) return t("cfg_restore_error_zip");
    if (msg.includes("backup is missing")) return t("cfg_restore_error_missing_config");
    if (msg.includes("not valid TOML")) return t("cfg_restore_error_invalid_config");
    if (msg.includes("write config")) return t("cfg_restore_error_write");
    if (msg.includes("apply restored config")) return t("cfg_restore_error_apply");
    if (msg.includes("restore task panicked")) return t("cfg_restore_error_internal");
    return t("cfg_restore_error_generic");
}

// ── Confirm modal (theme-aware) ──────────────────────────────────────────────────

function ConfirmModal({
    title,
    message,
    confirmLabel,
    cancelLabel,
    danger,
    onConfirm,
    onCancel,
}: {
    title: string;
    message: string;
    confirmLabel: string;
    cancelLabel: string;
    danger?: boolean;
    onConfirm: () => void;
    onCancel: () => void;
}) {
    // Focus starts on Cancel (first control), Tab cycles inside, the
    // page behind is inert, Escape cancels, focus returns on close.
    const cardRef = useModalFocusTrap<HTMLDivElement>({ onEscape: onCancel });
    return (
        <div className="modal-overlay" onClick={onCancel}>
            <div
                ref={cardRef}
                className="modal-card confirm-card"
                role="dialog"
                aria-modal="true"
                aria-label={title}
                tabIndex={-1}
                onClick={(e) => e.stopPropagation()}
            >
                <div className="confirm-title">{title}</div>
                <div className="confirm-message">{message}</div>
                <div className="confirm-actions">
                    <button className="btn" onClick={onCancel}>
                        {cancelLabel}
                    </button>
                    <button
                        className={`btn ${danger ? "btn-danger" : "btn-primary"}`}
                        onClick={onConfirm}
                    >
                        {confirmLabel}
                    </button>
                </div>
            </div>
        </div>
    );
}

type RestoreProgressStatus = "running" | "waiting" | "failed";

interface RestoreProgressState {
    status: RestoreProgressStatus;
    progress: number;
    error?: string;
}

function RestoreProgressModal({
    state,
    onDismiss,
}: {
    state: RestoreProgressState;
    onDismiss: () => void;
}) {
    const t = useI18n();
    const failed = state.status === "failed";
    // While running/waiting the card itself holds focus and Escape is
    // swallowed: Tab+Enter must not reach reset/delete behind the
    // overlay. On failure the acknowledgement button takes focus and
    // Escape dismisses like clicking it.
    const cardRef = useModalFocusTrap<HTMLDivElement>({
        onEscape: failed ? onDismiss : undefined,
        refocusKey: failed,
    });
    return (
        <div className="modal-overlay restore-progress-overlay">
            <div
                ref={cardRef}
                className={`modal-card restore-progress-card${
                    failed ? " restore-progress-card-error" : ""
                }`}
                role="dialog"
                aria-modal="true"
                aria-label={
                    failed
                        ? t("cfg_restore_failed_title")
                        : t("cfg_restore_progress_title")
                }
                tabIndex={-1}
                onClick={(e) => e.stopPropagation()}
            >
                <div className="confirm-title">
                    {failed
                        ? t("cfg_restore_failed_title")
                        : t("cfg_restore_progress_title")}
                </div>
                <div className="confirm-message restore-progress-message">
                    {failed ? state.error : t("cfg_restore_progress_message")}
                </div>

                {failed ? (
                    <button className="btn btn-primary" onClick={onDismiss}>
                        {t("cfg_restore_error_ack")}
                    </button>
                ) : (
                    <div className="restore-progress-body">
                        <span className="update-progress-label">
                            {state.status === "waiting"
                                ? t("cfg_restore_progress_waiting")
                                : t("cfg_restore_progress_label", {
                                      progress: Math.round(state.progress),
                                  })}
                        </span>
                        <div
                            className={`update-progress-track${
                                state.status === "waiting" ? " indeterminate" : ""
                            }`}
                        >
                            <div
                                className="update-progress-fill"
                                style={
                                    state.status === "running"
                                        ? { width: `${state.progress}%` }
                                        : undefined
                                }
                            />
                        </div>
                    </div>
                )}
            </div>
        </div>
    );
}

// ── Row components ─────────────────────────────────────────────────────────────

function ToggleRow({
    label,
    desc,
    checked,
    disabled,
    onChange,
}: {
    label: string;
    desc?: string;
    checked: boolean;
    disabled?: boolean;
    onChange: (v: boolean) => void;
}) {
    return (
        <div className={`row${disabled ? " row-disabled" : ""}`}>
            <div className="row-label">
                <div>{label}</div>
                {desc && <div className="row-desc">{desc}</div>}
            </div>
            <div className="row-control">
                <label className="toggle">
                    <input
                        type="checkbox"
                        checked={checked}
                        disabled={disabled}
                        onChange={(e) => onChange(e.target.checked)}
                    />
                    <span className="toggle-track">
                        <span className="toggle-thumb" />
                    </span>
                </label>
            </div>
        </div>
    );
}

function ButtonRow({
    label,
    desc,
    button,
    danger,
    disabled,
    onClick,
}: {
    label: string;
    desc?: string;
    button: string;
    danger?: boolean;
    disabled?: boolean;
    onClick: () => void;
}) {
    return (
        <div className="row">
            <div className="row-label">
                <div>{label}</div>
                {desc && <div className="row-desc">{desc}</div>}
            </div>
            <div className="row-control">
                <button
                    className={`btn ${danger ? "btn-danger" : "btn-primary"}`}
                    onClick={onClick}
                    disabled={disabled}
                >
                    {button}
                </button>
            </div>
        </div>
    );
}

function InputRow({
    label,
    desc,
    value,
    placeholder,
    mono,
    disabled,
    onCommit,
}: {
    label: string;
    desc?: ReactNode;
    value: string;
    placeholder?: string;
    mono?: boolean;
    disabled?: boolean;
    onCommit: (v: string) => void;
}) {
    const [local, setLocal] = useState(value);
    const [prevStrValue, setPrevStrValue] = useState(value);
    // Recorded residual (2026-12-31): an external value change
    // landing mid-edit overwrites the typed text. Accepted —
    // fixing it means a controlled/dirty-aware row redesign
    // across every input row; DownloadSettings (where blur
    // would commit the stale value back over a restore) got
    // the dirty check, this generic row did not.
    if (prevStrValue !== value) {
        setPrevStrValue(value);
        setLocal(value);
    }
    return (
        <div className="row">
            <div className="row-label">
                <div>{label}</div>
                {desc && <div className="row-desc">{desc}</div>}
            </div>
            <div className="row-control">
                <input
                    className={`input${mono ? " code" : ""}`}
                    value={local}
                    placeholder={placeholder ?? ""}
                    disabled={disabled}
                    onChange={(e) => setLocal(e.target.value)}
                    onBlur={() => {
                        if (local !== value) onCommit(local);
                    }}
                    onKeyDown={(e) => {
                        // IME composing: Enter/Escape belong to the IME.
                        if (isImeComposing(e)) return;
                        if (e.key === "Enter") (e.target as HTMLInputElement).blur();
                    }}
                />
            </div>
        </div>
    );
}

// Log-rotation bounds, mirroring etlp_logging::rotate (the backend clamps to
// the same range as a defensive backstop for a hand-edited config).
const DUP_THROTTLE_MIN = 0;
const DUP_THROTTLE_MAX = 2_592_000;
const LISTEN_PORT_MIN = 1;
const LISTEN_PORT_MAX = 65535;
const LOG_MAX_SIZE_MIN = 20;
const LOG_MAX_SIZE_MAX = 200;
const LOG_MAX_FILES_MAX = 14;

function NumberRow({
    label,
    desc,
    value,
    min,
    max,
    unit,
    disabled,
    onCommit,
    onClamp,
}: {
    label: string;
    desc?: string;
    value: number;
    min?: number;
    max?: number;
    unit?: string | ((count: number) => string);
    disabled?: boolean;
    onCommit: (v: number) => void;
    /** Called when out-of-range input is corrected, so the caller can warn. */
    onClamp?: (bound: "min" | "max") => void;
}) {
    const [local, setLocal] = useState(String(value));
    const [prevNumValue, setPrevNumValue] = useState(value);
    if (prevNumValue !== value) {
        setPrevNumValue(value);
        setLocal(String(value));
    }
    const shownCount = Number.isFinite(parseInt(local, 10)) ? parseInt(local, 10) : value;
    const unitText = typeof unit === "function" ? unit(shownCount) : unit;
    return (
        <div className={`row${disabled ? " row-disabled" : ""}`}>
            <div className="row-label">
                <div>{label}</div>
                {desc && <div className="row-desc">{desc}</div>}
            </div>
            <div className="row-control">
                <div className={`num-input-wrap${unitText ? " has-unit" : ""}`}>
                    <input
                        className="input narrow num-input"
                        type="number"
                        value={local}
                        min={min}
                        max={max}
                        disabled={disabled}
                        onChange={(e) => setLocal(e.target.value)}
                        onBlur={() => {
                            let n = parseInt(local, 10);
                            if (isNaN(n)) {
                                setLocal(String(value));
                                return;
                            }
                            if (min !== undefined && n < min) {
                                n = min;
                                onClamp?.("min");
                            } else if (max !== undefined && n > max) {
                                n = max;
                                onClamp?.("max");
                            }
                            setLocal(String(n));
                            if (n !== value) onCommit(n);
                        }}
                        onKeyDown={(e) => {
                            // IME composing: Enter/Escape belong to the IME.
                            if (isImeComposing(e)) return;
                            if (e.key === "Enter") (e.target as HTMLInputElement).blur();
                        }}
                    />
                    {unitText && <span className="num-unit">{unitText}</span>}
                </div>
            </div>
        </div>
    );
}

function SelectRow({
    label,
    desc,
    value,
    options,
    minWidth,
    onChange,
}: {
    label: string;
    desc?: string;
    value: string;
    options: readonly SelectOption<string>[];
    minWidth?: number;
    onChange: (v: string) => void;
}) {
    return (
        <div className="row">
            <div className="row-label">
                <div>{label}</div>
                {desc && <div className="row-desc">{desc}</div>}
            </div>
            <div className="row-control">
                <SelectMenu
                    value={value}
                    options={options}
                    ariaLabel={label}
                    minWidth={minWidth}
                    onChange={onChange}
                />
            </div>
        </div>
    );
}

function SegmentedRow({
    label,
    desc,
    value,
    options,
    disabled = false,
    onChange,
}: {
    label: string;
    desc?: string;
    value: string;
    options: { value: string; label: string }[];
    disabled?: boolean;
    onChange: (v: string) => void;
}) {
    return (
        <div className={`row${disabled ? " row-disabled" : ""}`}>
            <div className="row-label">
                <div>{label}</div>
                {desc && <div className="row-desc">{desc}</div>}
            </div>
            <div className="row-control">
                <SegmentedControl
                    value={value}
                    options={options}
                    disabled={disabled}
                    ariaLabel={label}
                    onChange={onChange}
                />
            </div>
        </div>
    );
}

/**
 * Modern server-scope control replacing legacy `.` wildcard tag chips.
 * Stores `"."` in `config.toml` for "All servers" and a comma-separated host
 * list (or explicit `""`) for "Specific domains", 100% backwards-compatible.
 */
function HostScopeRow({
    gateKey,
    label,
    desc,
    customLabel,
    customDesc,
    rawHost,
    placeholder,
    onCommit,
}: {
    // Stable config-field identity for the shared mutation gate
    // (e.g. "bangumi.enable_host"): the scope switch and the
    // custom-domain TagListRow serialize on the same module-level
    // gate, so a remount mid-save observes the write instead of
    // starting from a fresh, empty component-local gate.
    gateKey: string;
    label: string;
    desc?: string;
    customLabel: string;
    customDesc?: string;
    rawHost: string;
    placeholder?: string;
    onCommit: (nextRaw: string) => Promise<boolean>;
}) {
    const t = useI18n();
    const [pendingCustom, setPendingCustom] = useState(false);
    const [optimisticRaw, setOptimisticRaw] = useState<string | null>(null);
    const effectiveRaw = optimisticRaw ?? rawHost;
    const parsed = parseHostList(effectiveRaw);
    // A standalone "." token anywhere in the list means "all servers" on the
    // backend; never render the wildcard as a domain tag or treat mixed lists
    // as custom-only.
    const isAllInConfig = parsed.includes(".");
    const customHosts = parsed.filter((host) => host !== ".");
    const showCustom = !isAllInConfig || pendingCustom;
    // Switch-back target from the module-level store, so it
    // survives navigation: resolving against the persisted raw
    // value honours the remembered list only while the config
    // still holds the value it was remembered for, and
    // re-derives it after an external change instead of
    // resurrecting a list the config no longer holds. Lazy
    // initialisation: resolving on every render would clobber
    // the entry mid-commit, while the persisted value has not
    // caught up with the commit's remembered raw value yet.
    const [savedCustomRef] = useState(() => ({
        current: resolveSavedCustom(savedCustomHostStore, gateKey, rawHost),
    }));
    const commitInFlightRef = useRef(0);
    const commitSeqRef = useRef(0);
    const commitQueueRef = useRef<Promise<void>>(Promise.resolve());
    // One shared gate for the scope switch and the custom-domain
    // TagListRow, so neither can bypass the other: switching to
    // "all" mid-save would unmount the row and supersede its
    // commit, resurrecting a just-deleted host on switch-back
    // (savedCustomRef never saw the delete) or dropping an add's
    // retained input with the row. The gate object itself guards
    // the change handler, before the disabled state has rendered,
    // and survives navigation: a remount mid-save observes it
    // busy (and, for a previous Settings mount's write, stays
    // disabled through the settle reload). `configFileGate` joins
    // the rendered twin for a restore/reset that started before
    // this row's gate existed.
    const gate = useMemo(
        () => sharedGateFor(configGateRegistry, `tag:${gateKey}`),
        [gateKey],
    );
    const gateOwner = useConfigGateOwner();
    const ownGateBusy = useSharedGateBusy(gate);
    const configFileBusy = useSharedGateBusy(configFileGate);
    const tagMutationBusy = ownGateBusy || configFileBusy;

    // External persisted change (hand edit + reload, another
    // writer): re-resolve the switch-back target against it.
    // Skipped while an own commit is in flight — the persisted
    // value is mid-transition to the commit's remembered raw
    // value, and resolving against the in-between value would
    // re-derive (and lose) the target; the commit's own
    // settlement syncs the ref. `tagMutationBusy` is a
    // dependency so the effect also re-runs when a previous
    // mount's commit settles after this mount resolved against
    // its pending entry: a failed commit restores the prior
    // entry without the persisted value ever changing, so no
    // rawHost change would otherwise correct the ref this mount
    // initialised from the pending target.
    useEffect(() => {
        if (commitInFlightRef.current > 0) return;
        savedCustomRef.current = resolveSavedCustom(
            savedCustomHostStore,
            gateKey,
            rawHost,
        );
    }, [gateKey, rawHost, savedCustomRef, tagMutationBusy]);

    // Resolves to whether the submitted value was consumed: the write
    // landed, or a newer user action superseded it and now owns the
    // list state. Only a plain failure of the newest write resolves
    // false, so an add caller can retain its typed input for a retry
    // instead of losing it to the optimistic rollback.
    const commit = useCallback(
        async (nextRaw: string, keepCustomOnFailure = false): Promise<boolean> => {
            const seq = ++commitSeqRef.current;
            // Remember the switch-back target against the value
            // being committed before the write starts, so a
            // render/effect flush between the persisted value
            // landing and this commit's settlement resolves
            // against the matching raw value instead of
            // re-deriving (and losing) the list. A failed commit
            // restores the prior entry below, so the target
            // survives the failure (and a remount after it)
            // exactly as if the commit never started.
            // A wildcard list means "all servers"; remember only
            // its custom hosts (or, for a bare ".", the list
            // being switched away from). Storing a mixed list
            // such as "a.com, ." would keep `isAllInConfig` true
            // forever and make "Specific domains" unreachable.
            const parsedNext = parseHostList(nextRaw);
            const customTarget = parsedNext.includes(".")
                ? parsedNext.filter((host) => host !== ".").join(", ") ||
                  savedCustomRef.current
                : nextRaw;
            const priorEntry = savedCustomHostStore.entries.get(gateKey);
            // Pending until settlement confirms or restores it: a
            // remount resolving against the not-yet-updated
            // persisted value must not re-derive over this entry
            // and lose the switch-back list (see hostScope.ts).
            rememberSavedCustom(
                savedCustomHostStore,
                gateKey,
                customTarget,
                nextRaw,
                true,
            );
            commitInFlightRef.current += 1;
            setOptimisticRaw(nextRaw);
            let consumed = true;
            const run = async () => {
                // Async wrapper: a synchronous throw from onCommit
                // settles as a failed commit (restoring the prior
                // entry) instead of wedging the pending entry.
                const ok = await (async () => onCommit(nextRaw))().catch(() => false);
                // Only the newest queued write may update the saved switch-back
                // target or clear the optimistic state; an older commit's
                // rawHost prop update must not flash over a newer selection.
                if (seq !== commitSeqRef.current) return;
                if (!ok) {
                    consumed = false;
                    if (priorEntry) {
                        rememberSavedCustom(
                            savedCustomHostStore,
                            gateKey,
                            priorEntry.custom,
                            priorEntry.raw,
                        );
                    } else {
                        forgetSavedCustom(savedCustomHostStore, gateKey);
                    }
                    setOptimisticRaw(null);
                    if (keepCustomOnFailure) setPendingCustom(true);
                    return;
                }
                // Confirm the pending entry: raw-value checking
                // resumes against the value just persisted.
                rememberSavedCustom(savedCustomHostStore, gateKey, customTarget, nextRaw);
                savedCustomRef.current = customTarget;
                setOptimisticRaw(null);
            };
            const queued = commitQueueRef.current.catch(() => {}).then(run);
            commitQueueRef.current = queued.catch(() => {});
            try {
                await queued;
            } finally {
                commitInFlightRef.current -= 1;
            }
            return consumed;
        },
        [gateKey, onCommit, savedCustomRef],
    );

    return (
        <>
            <SegmentedRow
                label={label}
                desc={desc}
                value={showCustom ? "custom" : "all"}
                options={[
                    { value: "all", label: t("sync_host_scope_all") },
                    { value: "custom", label: t("sync_host_scope_custom") },
                ]}
                disabled={tagMutationBusy}
                onChange={(mode) => {
                    // Authority behind the disabled state: a tag
                    // save, a restore/reset, or a previous mount's
                    // settle reload in flight refuses the switch
                    // outright (the segmented value re-derives from
                    // the persisted scope, so nothing half-applies).
                    if (isSharedGateBlocked(gate) || isSharedGateBlocked(configFileGate))
                        return;
                    const commitBehindGate = (nextRaw: string) => {
                        if (!tryAcquireSharedGate(gate, { owner: gateOwner })) return;
                        void commit(nextRaw).finally(() => releaseSharedGate(gate));
                    };
                    if (mode === "all") {
                        setPendingCustom(false);
                        if (!isAllInConfig) commitBehindGate(".");
                    } else if (!isAllInConfig) {
                        setPendingCustom(false);
                    } else if (savedCustomRef.current.trim()) {
                        commitBehindGate(savedCustomRef.current);
                    } else {
                        // Reveal the domain editor without immediately writing
                        // `enable_host = ""` (which would silently disable sync
                        // before the user adds their first domain).
                        setPendingCustom(true);
                    }
                }}
            />
            {showCustom && (
                <TagListRow
                    gateKey={gateKey}
                    label={customLabel}
                    desc={customDesc}
                    tags={customHosts}
                    placeholder={placeholder}
                    onAdd={async (tag) => {
                        // Rejected input (standalone `.` wildcard, all
                        // duplicates, no host tokens) keeps the typed text
                        // and explains itself instead of vanishing silently.
                        // A commit that fails to save settles the same way:
                        // the input is only cleared once the write lands
                        // (or a newer action supersedes it).
                        const result = evaluateHostAdd(tag, customHosts);
                        if (result.kind === "reject") {
                            return {
                                accepted: false,
                                message:
                                    result.reason === "wildcard"
                                        ? t("sync_host_scope_wildcard")
                                        : result.reason === "duplicate"
                                          ? t("tag_add_duplicate")
                                          : t("tag_add_invalid"),
                            };
                        }
                        setPendingCustom(false);
                        const consumed = await commit(result.hosts.join(", "), true);
                        const settled = settleHostAdd(result, consumed);
                        return settled.accepted
                            ? {
                                  accepted: true,
                                  message: settled.skippedDuplicates
                                      ? t("tag_add_duplicate")
                                      : undefined,
                              }
                            : { accepted: false, message: t("tag_add_failed") };
                    }}
                    onRemove={(i) => {
                        const next = customHosts.filter((_, j) => j !== i).join(", ");
                        setPendingCustom(false);
                        // Returned so TagListRow's mutation gate stays
                        // closed until the queued commit settles.
                        return commit(next);
                    }}
                />
            )}
        </>
    );
}

// ── Proxy row ─────────────────────────────────────────────────────────────────

type ProxyScheme = "http" | "https";

function parseProxyUrl(full: string, def: ProxyScheme): [ProxyScheme, string] {
    // A cleared proxy round-trips back as null/"" (proxy_http is Option<String>
    // on the backend), so guard against non-string input before calling match().
    if (typeof full !== "string" || full.length === 0) {
        return [def, ""];
    }
    const m = full.match(/^(https?):\/\/(.+)$/i);
    if (m) {
        const s = m[1].toLowerCase() as ProxyScheme;
        return [s, m[2]];
    }
    return [def, full];
}

function ProxyRow({
    label,
    desc,
    value,
    defaultScheme,
    onCommit,
}: {
    label: string;
    desc?: string;
    value: string;
    defaultScheme: ProxyScheme;
    onCommit: (v: string | null) => void;
}) {
    const [prevValue, setPrevValue] = useState(value);
    const [scheme, setScheme] = useState<ProxyScheme>(
        () => parseProxyUrl(value, defaultScheme)[0],
    );
    const [hostPort, setHostPort] = useState(
        () => parseProxyUrl(value, defaultScheme)[1],
    );

    if (prevValue !== value) {
        setPrevValue(value);
        const [s, hp] = parseProxyUrl(value, defaultScheme);
        setScheme(s);
        setHostPort(hp);
    }

    const handleInput = (raw: string) => {
        const m = raw.match(/^(https?):\/\/(.+)$/i);
        if (m) {
            setScheme(m[1].toLowerCase() as ProxyScheme);
            setHostPort(m[2]);
        } else {
            setHostPort(raw);
        }
    };

    const commit = (hp: string, sc: ProxyScheme) => {
        const trimmed = hp.trim();
        onCommit(trimmed ? `${sc}://${trimmed}` : null);
    };

    return (
        <div className="row">
            <div className="row-label">
                <div>{label}</div>
                {desc && <div className="row-desc">{desc}</div>}
            </div>
            <div className="row-control">
                <div className="proxy-input">
                    <SelectMenu
                        value={scheme}
                        options={[
                            { value: "http", label: "http://" },
                            { value: "https", label: "https://" },
                        ]}
                        minWidth={96}
                        className="proxy-scheme-select"
                        onChange={(v) => {
                            const s = v as ProxyScheme;
                            setScheme(s);
                            if (hostPort.trim()) commit(hostPort, s);
                        }}
                    />
                    <input
                        className="input code"
                        value={hostPort}
                        placeholder="127.0.0.1:6152"
                        onChange={(e) => handleInput(e.target.value)}
                        onBlur={() => {
                            // Only write when the canonical URL actually changed,
                            // mirroring the other rows. Blurring an untouched
                            // (empty) field must not round-trip a null back into
                            // the config and re-render with a non-string value.
                            const trimmed = hostPort.trim();
                            const next = trimmed ? `${scheme}://${trimmed}` : "";
                            if (next !== (value ?? "")) commit(hostPort, scheme);
                        }}
                        onKeyDown={(e) => {
                            // IME composing: Enter/Escape belong to the IME.
                            if (isImeComposing(e)) return;
                            if (e.key === "Enter") (e.target as HTMLInputElement).blur();
                        }}
                    />
                </div>
            </div>
        </div>
    );
}

/** Return a copy of `list` with the item at `from` moved to index `to`. */
function reorder<T>(list: T[], from: number, to: number): T[] {
    const next = [...list];
    const [moved] = next.splice(from, 1);
    next.splice(to, 0, moved);
    return next;
}

/**
 * Index of the tag under a screen point within `ownList`, or
 * null. The dragged tag carries `pointer-events: none`, so this
 * hit-tests through to the tag beneath it. Scoped to the owning
 * list: every reorderable row stamps `data-tag-index`, and
 * dragging over an adjacent row must not reorder by that row's
 * index.
 */
function tagIndexAtPoint(
    x: number,
    y: number,
    ownList: HTMLElement | null,
): number | null {
    const el = document.elementFromPoint(x, y)?.closest<HTMLElement>("[data-tag-index]");
    return scopedTagIndex(
        el ? { index: el.dataset.tagIndex, owned: ownList?.contains(el) ?? false } : null,
    );
}

/** Chips rendered inline on the row before a long list collapses to a drawer. */
const TAG_ROW_PREVIEW = 4;

/**
 * Outcome of a tag add: rejected input is retained with feedback.
 * Async outcomes keep the typed input (disabled) until they settle, so
 * a save failure retains it exactly like a synchronous rejection; the
 * input is cleared only on an accepted outcome.
 */
type TagAddOutcome =
    | { accepted: boolean; message?: string }
    | void
    | Promise<{ accepted: boolean; message?: string } | void>;

function TagListRow({
    gateKey,
    label,
    desc,
    tags,
    placeholder,
    onAdd,
    onRemove,
    onReorder,
}: {
    // Stable config-field identity for the shared mutation gate
    // (e.g. "dev.version_prefer"): the gate is module-level, so a
    // row remounted mid-save observes the in-flight write — and,
    // for a previous Settings mount's write, stays disabled
    // through the settle reload — instead of racing it with a
    // fresh component-local gate. HostScopeRow passes its own
    // gateKey so its scope switch shares this row's gate.
    gateKey: string;
    label: string;
    desc?: string;
    tags: string[];
    placeholder?: string;
    onAdd: (tag: string) => TagAddOutcome;
    // Remove/reorder return their save promise so the mutation gate
    // below stays closed until the write settles; callers build the
    // whole next list from their rendered config snapshot, so a
    // second mutation starting mid-save would race it
    // last-writer-wins and swallow or resurrect a tag.
    onRemove: (index: number) => void | Promise<unknown>;
    onReorder?: (from: number, to: number) => void | Promise<unknown>;
}) {
    const t = useI18n();
    const [input, setInput] = useState("");
    const [addFeedback, setAddFeedback] = useState<string | null>(null);
    const gate = useMemo(
        () => sharedGateFor(configGateRegistry, `tag:${gateKey}`),
        [gateKey],
    );
    const gateOwner = useConfigGateOwner();
    const ownGateBusy = useSharedGateBusy(gate);
    const configFileBusy = useSharedGateBusy(configFileGate);
    const mutationBusy = ownGateBusy || configFileBusy;
    const inputRef = useRef<HTMLInputElement>(null);
    const listRef = useRef<HTMLDivElement>(null);
    const prevRects = useRef<Map<string, DOMRect>>(new Map());
    // Live state of an in-flight drag, read by the window listeners.
    // pointerId is the drag's owner: only that pointer may steer or
    // end it (a second touch, or a pen/mouse pair — isPrimary is per
    // pointer type, so it alone cannot exclude those).
    const dragRef = useRef<{
        key: string;
        pointerId: number;
        startX: number;
        startY: number;
        el: HTMLElement;
    } | null>(null);

    // The gate object is the synchronous authority (a same-tick
    // second mutation must not start before the disabled state
    // renders); `mutationBusy` above is only its rendered twin.
    // `configFileGate` counts too: a restore/reset that started
    // before this row's gate existed holds it, and this row must
    // not write the file back from its pre-restore snapshot.
    const mutationGate = useCallback(
        (kind: TagMutationKind) =>
            canStartTagMutation(kind, {
                mutationBusy:
                    isSharedGateBlocked(gate) || isSharedGateBlocked(configFileGate),
                dragging: dragRef.current !== null,
            }),
        [gate],
    );
    const tryAcquireMutation = useCallback(
        (kind: TagMutationKind) =>
            mutationGate(kind) && tryAcquireSharedGate(gate, { owner: gateOwner }),
        [gate, gateOwner, mutationGate],
    );

    // Run a remove/reorder behind the shared gate. Failure feedback
    // is the caller's job (toast / optimistic rollback); the gate
    // only guarantees the next mutation bases itself on the settled
    // snapshot, so a throw still releases it.
    const runListMutation = useCallback(
        (kind: TagMutationKind, mutate: () => void | Promise<unknown>) => {
            if (!tryAcquireMutation(kind)) return;
            void (async () => {
                try {
                    await mutate();
                } catch {
                    /* caller reports; gate release is in finally */
                } finally {
                    releaseSharedGate(gate);
                }
            })();
        },
        [gate, tryAcquireMutation],
    );
    // Long lists show a handful of preview chips on the row and unfold the full
    // drag-to-reorder list in a drawer; short lists just swap "+" for an input.
    const [expanded, setExpanded] = useState(false);
    const [adding, setAdding] = useState(false);
    // Pointer-driven reordering instead of HTML5 drag-and-drop: Tauri's WebView
    // intercepts native drag-and-drop at the OS level, so `dragstart`/`drop`
    // never reach the document. The dragged tag follows the cursor live and
    // the order commits on release.
    const [dragIndex, setDragIndex] = useState<number | null>(null);
    const [overIndex, setOverIndex] = useState<number | null>(null);
    const [dragDelta, setDragDelta] = useState({ x: 0, y: 0 });
    // Drag-to-reorder is opt-in: only ordered priority lists pass onReorder.
    const reorderable = Boolean(onReorder);
    const collapsible = tags.length > TAG_ROW_PREVIEW;
    const drawerOpen = collapsible && expanded;
    // A list that grew past the preview threshold while the inline field was
    // open switches to the drawer mode, so drop the stale inline-add state.
    if (collapsible && adding) setAdding(false);
    const handleAdd = async () => {
        // Busy (another mutation saving) or mid-drag: retain the
        // input untouched instead of racing that mutation's snapshot.
        if (!mutationGate("add")) return;
        const tag = input.trim();
        if (!tag) return;
        if (tags.includes(tag)) {
            // Retain the input and say why nothing happened.
            setAddFeedback(t("tag_add_duplicate"));
            return;
        }
        // Failure returns the list to its pre-add shape, so restore the
        // editor the user submitted from (inline vs drawer), even if the
        // optimistic tag briefly crossed the collapse threshold or the
        // drawer was collapsed while the save was in flight.
        const submittedFromDrawer = drawerOpen;
        const retainInput = (message: string) => {
            setInput(tag);
            setAddFeedback(message);
            if (submittedFromDrawer) setExpanded(true);
            else setAdding(true);
            requestAnimationFrame(() => {
                const el = inputRef.current;
                if (!el) return;
                // Refocus for an immediate retry, but never steal focus
                // from another field the user moved to during the save.
                const active = document.activeElement;
                if (active && active !== document.body && active !== el) return;
                el.focus();
                el.setSelectionRange(el.value.length, el.value.length);
            });
        };
        if (!tryAcquireMutation("add")) return;
        try {
            const outcome = await onAdd(tag);
            if (outcome && !outcome.accepted) {
                retainInput(outcome.message ?? t("tag_add_invalid"));
                return;
            }
            setInput("");
            setAddFeedback(outcome?.message ?? null);
        } catch {
            // onAdd should report failure as an outcome; a throw gets the
            // same retention instead of silently eating the input.
            retainInput(t("tag_add_failed"));
        } finally {
            releaseSharedGate(gate);
        }
    };

    const startDrag = (e: React.PointerEvent, i: number) => {
        // Let the remove button keep its click.
        if ((e.target as HTMLElement).closest(".tag-remove")) return;
        // Primary button of a primary pointer only, as with the
        // curtain drag: a right-click or a non-primary touch must
        // not start a reorder. (A second pointer while a drag is
        // live is already refused by the mutation gate.)
        if (!e.isPrimary || e.button !== 0) return;
        if (!mutationGate("reorder-start")) return;
        e.preventDefault();
        dragRef.current = {
            key: tags[i],
            pointerId: e.pointerId,
            startX: e.clientX,
            startY: e.clientY,
            el: e.currentTarget as HTMLElement,
        };
        setDragIndex(i);
        setOverIndex(i);
        setDragDelta({ x: 0, y: 0 });
    };

    // While a drag is active, track the pointer on the window so it keeps
    // working past the tag's bounds and in both directions.
    useEffect(() => {
        if (dragIndex === null) return;
        // Abandon the drag without committing: the mutation gate
        // trusts `dragging`, so a zombie drag (button released
        // outside the window or during Alt-Tab, pointerup never
        // delivered — this drag takes no pointer capture) must not
        // block add/remove/collapse forever or steer on hover.
        const cancelDrag = () => {
            dragRef.current = null;
            setDragIndex(null);
            setOverIndex(null);
            setDragDelta({ x: 0, y: 0 });
        };
        const onMove = (e: PointerEvent) => {
            const d = dragRef.current;
            // Only the owning pointer steers — or, with its primary
            // button already released, cancels — the drag. Another
            // pointer's move must do neither.
            if (!d || e.pointerId !== d.pointerId) return;
            if ((e.buttons & 1) === 0) {
                cancelDrag();
                return;
            }
            setDragDelta({ x: e.clientX - d.startX, y: e.clientY - d.startY });
            setOverIndex(tagIndexAtPoint(e.clientX, e.clientY, listRef.current));
        };
        const onUp = (e: PointerEvent) => {
            const d = dragRef.current;
            // Owner's primary-button release only: a mouse shares one
            // pointerId across buttons, so releasing a secondary
            // button mid-drag must not drop the tag.
            if (!d || e.pointerId !== d.pointerId || e.button !== 0) return;
            const target = tagIndexAtPoint(e.clientX, e.clientY, listRef.current);
            // Seed the FLIP with the release position so the tag settles from
            // where it was dropped instead of snapping back to its old slot.
            prevRects.current.set(d.key, d.el.getBoundingClientRect());
            // Resolve the source by tag identity, not the
            // drag-start index: the list can change mid-drag
            // (external reload/restore), and the stale index
            // would reorder a different tag. Gone tag abandons.
            const from = tags.indexOf(d.key);
            dragRef.current = null;
            setDragIndex(null);
            setOverIndex(null);
            setDragDelta({ x: 0, y: 0 });
            if (target !== null && from >= 0 && target !== from) {
                // Gated like every mutation: if a save somehow started
                // mid-drag, the drop snaps back instead of persisting
                // an order built from the pre-save snapshot.
                runListMutation("reorder-commit", () => onReorder?.(from, target));
            }
        };
        // pointercancel (browser claimed the gesture, pen left
        // range, …) abandons the drag like blur — it is not a drop,
        // so it must never commit the hovered order.
        const onCancel = (e: PointerEvent) => {
            if (dragRef.current?.pointerId === e.pointerId) cancelDrag();
        };
        window.addEventListener("pointermove", onMove);
        window.addEventListener("pointerup", onUp);
        window.addEventListener("pointercancel", onCancel);
        window.addEventListener("blur", cancelDrag);
        return () => {
            window.removeEventListener("pointermove", onMove);
            window.removeEventListener("pointerup", onUp);
            window.removeEventListener("pointercancel", onCancel);
            window.removeEventListener("blur", cancelDrag);
        };
    }, [dragIndex, tags, onReorder, runListMutation]);

    // FLIP animation: when the order changes, slide each tag from its previous
    // position to its new one so a dropped tag visibly pushes the others aside
    // instead of snapping. Keyed by tag text since React reuses the DOM node
    // across reorders.
    useLayoutEffect(() => {
        const list = listRef.current;
        if (!list) return;
        const reduce = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
        const nodes = Array.from(list.querySelectorAll<HTMLElement>("[data-tag-key]"));
        for (const node of nodes) {
            const key = node.dataset.tagKey;
            if (!key) continue;
            const next = node.getBoundingClientRect();
            const prev = prevRects.current.get(key);
            prevRects.current.set(key, next);
            if (reduce || !prev) continue;
            const dx = prev.left - next.left;
            const dy = prev.top - next.top;
            if (dx === 0 && dy === 0) continue;
            // Invert to the old spot, then play back to the new one next frame.
            node.style.transition = "none";
            node.style.transform = `translate(${dx}px, ${dy}px)`;
            requestAnimationFrame(() => {
                node.style.transition = "transform 0.22s cubic-bezier(0.2, 0, 0, 1)";
                node.style.transform = "";
            });
        }
    }, [tags]);

    // One chip renderer for both the inline preview and the drawer list; only
    // drawer chips carry the drag hit-testing data attributes.
    const renderChip = (tag: string, i: number, draggable: boolean) => {
        const dragging = draggable && dragIndex === i;
        const over =
            draggable && dragIndex !== null && dragIndex !== i && overIndex === i;
        return (
            <span
                key={tag}
                data-tag-index={draggable ? i : undefined}
                data-tag-key={draggable ? tag : undefined}
                className={`tag${draggable && reorderable ? " tag-draggable" : ""}${
                    dragging ? " tag-dragging" : ""
                }${over ? " tag-over" : ""}`}
                style={
                    dragging
                        ? {
                              transform: `translate(${dragDelta.x}px, ${dragDelta.y}px)`,
                              pointerEvents: "none",
                              position: "relative",
                              zIndex: 20,
                          }
                        : undefined
                }
                onPointerDown={
                    draggable && reorderable ? (e) => startDrag(e, i) : undefined
                }
            >
                {tag}
                <button
                    type="button"
                    className="tag-remove"
                    data-tip={t("map_remove")}
                    aria-label={`${t("map_remove")} ${tag}`}
                    disabled={mutationBusy}
                    onClick={() => runListMutation("remove", () => onRemove(i))}
                >
                    ×
                </button>
            </span>
        );
    };

    const collapse = () => {
        // Collapse clears the input, so it must not run while an add
        // is saving (its retained input would vanish) or mid-drag
        // (the dragged chip would unmount under the pointer).
        if (!mutationGate("toggle-drawer")) return;
        setExpanded(false);
        setInput("");
        setAddFeedback(null);
    };

    return (
        <>
            <div className={`row tag-row${drawerOpen ? " tag-row-open" : ""}`}>
                <div className="row-label">
                    <div>{label}</div>
                    {desc && <div className="row-desc">{desc}</div>}
                </div>
                <div
                    className={`row-control tag-row-control${
                        !collapsible && dragIndex !== null ? " dragging" : ""
                    }`}
                    ref={!collapsible ? listRef : undefined}
                >
                    {collapsible ? (
                        <>
                            {!drawerOpen &&
                                tags
                                    .slice(0, TAG_ROW_PREVIEW)
                                    .map((tag, i) => renderChip(tag, i, false))}
                            <button
                                type="button"
                                className="tag-toggle"
                                aria-expanded={drawerOpen}
                                disabled={mutationBusy}
                                onClick={() => {
                                    if (drawerOpen) collapse();
                                    else if (mutationGate("toggle-drawer"))
                                        setExpanded(true);
                                }}
                            >
                                {drawerOpen
                                    ? t("tag_collapse")
                                    : t("tag_expand_more", {
                                          count: tags.length - TAG_ROW_PREVIEW,
                                      })}
                            </button>
                        </>
                    ) : (
                        <>
                            {tags.map((tag, i) => renderChip(tag, i, reorderable))}
                            {adding ? (
                                <input
                                    ref={inputRef}
                                    className="tag-inline-input"
                                    value={input}
                                    disabled={mutationBusy}
                                    placeholder={placeholder ?? t("add_placeholder")}
                                    autoFocus
                                    onChange={(e) => {
                                        setInput(e.target.value);
                                        setAddFeedback(null);
                                    }}
                                    onBlur={() => {
                                        if (!input.trim()) {
                                            setInput("");
                                            setAdding(false);
                                        }
                                    }}
                                    onKeyDown={(e) => {
                                        // IME composing: Enter/Escape belong to the IME.
                                        if (isImeComposing(e)) return;
                                        if (e.key === "Enter") void handleAdd();
                                        else if (e.key === "Escape") {
                                            setInput("");
                                            setAddFeedback(null);
                                            setAdding(false);
                                        }
                                    }}
                                />
                            ) : (
                                <button
                                    type="button"
                                    className="tag-add-btn"
                                    data-tip={t("add")}
                                    aria-label={t("add")}
                                    disabled={mutationBusy}
                                    onClick={() => setAdding(true)}
                                >
                                    +
                                </button>
                            )}
                        </>
                    )}
                </div>
            </div>
            {addFeedback && (
                <div className="tag-add-feedback" role="alert">
                    {addFeedback}
                </div>
            )}
            {drawerOpen && (
                <div className="tag-drawer">
                    <div
                        className={`tag-list${dragIndex !== null ? " dragging" : ""}`}
                        ref={listRef}
                    >
                        {tags.map((tag, i) => renderChip(tag, i, true))}
                    </div>
                    <div className="tag-drawer-footer">
                        <div className="tag-add-row">
                            <input
                                ref={inputRef}
                                className="tag-input"
                                value={input}
                                disabled={mutationBusy}
                                placeholder={placeholder ?? t("add_placeholder")}
                                onChange={(e) => {
                                    setInput(e.target.value);
                                    setAddFeedback(null);
                                }}
                                onKeyDown={(e) => {
                                    // IME composing: Enter/Escape belong to the IME.
                                    if (isImeComposing(e)) return;
                                    if (e.key === "Enter") void handleAdd();
                                    else if (e.key === "Escape") collapse();
                                }}
                            />
                            <button
                                type="button"
                                className="btn"
                                disabled={mutationBusy}
                                onClick={() => void handleAdd()}
                            >
                                {t("add")}
                            </button>
                        </div>
                    </div>
                </div>
            )}
        </>
    );
}

interface FieldStatus {
    ok: boolean;
    text: string;
}

function TextareaRow({
    label,
    desc,
    value,
    placeholder,
    collapsible = false,
    onCommit,
    validate,
}: {
    label: string;
    desc?: string;
    value: string;
    placeholder?: string;
    collapsible?: boolean;
    onCommit: (v: string) => void;
    /** Optional async validator; returns a status to show, or null to clear. */
    validate?: (v: string) => Promise<FieldStatus | null>;
}) {
    const t = useI18n();
    const [local, setLocal] = useState(value);
    const [prevTextValue, setPrevTextValue] = useState(value);
    const [status, setStatus] = useState<FieldStatus | null>(null);
    const [open, setOpen] = useState(!collapsible);
    if (prevTextValue !== value) {
        setPrevTextValue(value);
        setLocal(value);
    }

    // Debounce validation so it runs as the user pauses, not on every keystroke.
    useEffect(() => {
        if (!validate) return;
        let cancelled = false;
        const handle = setTimeout(() => {
            void validate(local).then((s) => {
                if (!cancelled) setStatus(s);
            });
        }, 300);
        return () => {
            cancelled = true;
            clearTimeout(handle);
        };
    }, [local, validate]);

    if (collapsible) {
        const hasPattern = local.trim().length > 0;
        const dotClass = !hasPattern
            ? "empty"
            : status === null
              ? "empty"
              : status.ok
                ? "ok"
                : "err";
        const summaryText = !hasPattern
            ? t("vp_filter_empty")
            : status
              ? status.text
              : t("vp_filter_checking");
        return (
            <div className="regex-collapse-row">
                <div className="row">
                    <div className="row-label">
                        <div>{label}</div>
                        {desc && <div className="row-desc">{desc}</div>}
                    </div>
                    <div className="row-control">
                        <span
                            className={`regex-status-pill ${dotClass}`}
                            data-tip={summaryText}
                        >
                            <span className="regex-status-dot" aria-hidden="true" />
                            <span>{summaryText}</span>
                        </span>
                        <button
                            type="button"
                            className="btn"
                            aria-expanded={open}
                            onClick={() => setOpen((v) => !v)}
                        >
                            {open ? t("tag_collapse") : t("vp_filter_edit")}
                        </button>
                    </div>
                </div>
                {open && (
                    <div className="regex-editor-drawer">
                        <textarea
                            className="regex-textarea"
                            value={local}
                            placeholder={placeholder}
                            onChange={(e) => setLocal(e.target.value)}
                            onBlur={() => {
                                if (local !== value) onCommit(local);
                            }}
                        />
                    </div>
                )}
            </div>
        );
    }

    return (
        <div
            className="row"
            style={{ flexDirection: "column", alignItems: "flex-start", gap: 10 }}
        >
            <div className="row-label">
                <div>{label}</div>
                {desc && <div className="row-desc">{desc}</div>}
            </div>
            <textarea
                className="regex-textarea"
                value={local}
                placeholder={placeholder}
                onChange={(e) => setLocal(e.target.value)}
                onBlur={() => {
                    if (local !== value) onCommit(local);
                }}
            />
            {status && (
                <div className={`field-status${status.ok ? " ok" : " err"}`}>
                    {status.text}
                </div>
            )}
        </div>
    );
}

// ── Player path row ────────────────────────────────────────────────────────────

function PlayerPathRow({
    value,
    onCommit,
}: {
    value: string;
    onCommit: (v: string) => void;
}) {
    const t = useI18n();
    const [local, setLocal] = useState(value);
    // The check result is keyed by the text it checked: a
    // result for older text — typed over, picked over, or
    // replaced by an external value change (restore/reset)
    // while its path_exists read was in flight — never marks
    // the current text, whatever order reads resolve in.
    const [pathCheck, setPathCheck] = useState<{
        path: string;
        valid: boolean;
    } | null>(null);
    const pathValid = pathCheck?.path === local ? pathCheck.valid : null;
    const debounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const validateSeqRef = useRef(createLatestRequestGuard());
    const [prevPathValue, setPrevPathValue] = useState(value);
    if (prevPathValue !== value) {
        setPrevPathValue(value);
        setLocal(value);
    }

    const validatePath = useCallback(async (p: string) => {
        const seq = validateSeqRef.current.next();
        if (!p.trim()) {
            setPathCheck(null);
            return;
        }
        try {
            const exists = await invoke<boolean>("path_exists", { path: p });
            if (validateSeqRef.current.isCurrent(seq)) {
                setPathCheck({ path: p, valid: exists });
            }
        } catch {
            // A failed probe says nothing about the path; clear
            // the mark instead of leaving an unhandled rejection.
            if (validateSeqRef.current.isCurrent(seq)) setPathCheck(null);
        }
    }, []);

    const handleChange = (p: string) => {
        setLocal(p);
        validateSeqRef.current.invalidate();
        if (debounceRef.current) clearTimeout(debounceRef.current);
        debounceRef.current = setTimeout(() => void validatePath(p), 400);
    };

    const handlePick = async () => {
        const picked = await invoke<string | null>("pick_player_path");
        if (picked) {
            validateSeqRef.current.invalidate();
            setLocal(picked);
            setPathCheck({ path: picked, valid: true });
            onCommit(picked);
        }
    };

    return (
        <div
            className="row"
            style={{ flexDirection: "column", alignItems: "stretch", gap: 0 }}
        >
            <div
                style={{ display: "flex", alignItems: "center", gap: 12, minHeight: 54 }}
            >
                <div className="row-label">
                    <div>{t("pl_path")}</div>
                    <div className="row-desc">{t("pl_path_desc")}</div>
                </div>
                <div
                    className="row-control"
                    style={{ flexShrink: 1, minWidth: 0, gap: 6 }}
                >
                    <input
                        className={`input code${pathValid === false ? " error" : ""}`}
                        style={{ flex: 1, minWidth: 140 }}
                        value={local}
                        placeholder="/opt/homebrew/bin/mpv"
                        onChange={(e) => handleChange(e.target.value)}
                        onBlur={() => {
                            if (local !== value) onCommit(local);
                        }}
                        onKeyDown={(e) => {
                            // IME composing: Enter/Escape belong to the IME.
                            if (isImeComposing(e)) return;
                            if (e.key === "Enter") (e.target as HTMLInputElement).blur();
                        }}
                    />
                    <button
                        className="btn"
                        style={{ whiteSpace: "nowrap", flexShrink: 0 }}
                        onClick={() => void handlePick()}
                    >
                        {t("pl_browse")}
                    </button>
                </div>
            </div>
            {pathValid === false && (
                <div
                    className="path-error-hint"
                    style={{ paddingLeft: 16, paddingBottom: 8 }}
                >
                    {t("pl_path_error")}
                </div>
            )}
        </div>
    );
}

/**
 * Pick/reset exclusion for the custom icon, module-level like
 * the config gates: the file dialog can stay open across
 * navigation away and back, and the remounted row must not
 * start a reset (or second pick) racing the first pick's
 * write — the two invokes would land in completion order, not
 * click order, and the loser's `onChange` would leave the
 * topbar showing an icon the file no longer holds (or the
 * reverse). Not a registered config gate: the icon file is
 * outside the config/backup surface, so a restore/reset owes
 * it no exclusion and its settlement no snapshot reload.
 */
const customIconGate = createSharedGate();

/**
 * Custom app icon picker. The backend owns the portable
 * `data/custom-app-icon.png` (topbar brand icon); picking or
 * resetting here is the only GUI surface for it, so it must stay wired.
 */
function CustomIconRow({
    iconUrl,
    onChange,
    addToast,
}: {
    iconUrl: string | null;
    onChange: (url: string | null) => void;
    addToast: (msg: string, err?: boolean) => void;
}) {
    const t = useI18n();
    // Rendered twin of the module gate: busy while a pick/reset
    // from this or a previous mount is still in flight.
    const busy = useSharedGateBusy(customIconGate);

    const mapIconError = (e: unknown) => {
        const msg = String(e);
        if (msg.startsWith("ICON_TOO_SMALL:")) {
            const size = msg.slice("ICON_TOO_SMALL:".length);
            return t("sys_app_icon_too_small", { size });
        }
        if (msg.startsWith("ICON_INVALID:")) return t("sys_app_icon_invalid");
        return mapBackendError(e, t);
    };

    const chooseIcon = async () => {
        // Synchronous acquisition is the authority; the disabled
        // twin alone would let a same-tick double click (or a
        // remount that has not rendered busy yet) start two.
        if (!tryAcquireSharedGate(customIconGate, { reloadOnSettle: false })) {
            return;
        }
        try {
            const info = await invoke<CustomIconInfo | null>("pick_custom_app_icon");
            if (!info) return;
            onChange(info.data_url);
            addToast(t("sys_app_icon_saved"));
        } catch (e) {
            addToast(mapIconError(e), true);
        } finally {
            // Always release as success: no queue reads this
            // gate's failed generation.
            releaseSharedGate(customIconGate);
        }
    };

    const resetIcon = async () => {
        if (!iconUrl) return;
        if (!tryAcquireSharedGate(customIconGate, { reloadOnSettle: false })) {
            return;
        }
        try {
            await invoke("reset_custom_app_icon");
            onChange(null);
            addToast(t("sys_app_icon_reset_done"));
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        } finally {
            releaseSharedGate(customIconGate);
        }
    };

    return (
        <div className="row">
            <div className="row-label">
                <div>{t("sys_app_icon")}</div>
                <div className="row-desc">{t("sys_app_icon_desc")}</div>
            </div>
            <div className="row-control icon-picker-control">
                <img
                    className="icon-picker-preview"
                    src={iconUrl ?? "/app-icon.png"}
                    alt=""
                />
                <button
                    type="button"
                    className="btn"
                    disabled={busy}
                    onClick={() => void chooseIcon()}
                >
                    {t("sys_app_icon_choose")}
                </button>
                <button
                    type="button"
                    className="btn"
                    disabled={busy || !iconUrl}
                    onClick={() => void resetIcon()}
                >
                    {t("sys_app_icon_reset")}
                </button>
            </div>
        </div>
    );
}

// ── Font picker row (custom popover dropdown) ──────────────────────────────────

// Module-level cache: the backend already memoizes the scan, but caching the
// resolved list here also skips the IPC round-trip and the empty-list flash when
// the System tab is reopened (the row remounts on every visit).
let cachedFonts: string[] | null = null;
// The in-flight scan, shared across mounts: two overlapping
// fetches (StrictMode double-mount, a quick tab roundtrip) must
// not resolve out of order and let a failure's fallback list
// overwrite the real one. Cleared once settled — a failure is
// not cached, so the next mount retries the scan.
let pendingFonts: Promise<string[]> | null = null;

function loadSystemFonts(): Promise<string[]> {
    if (cachedFonts) return Promise.resolve(cachedFonts);
    if (!pendingFonts) {
        const promise = invoke<string[]>("list_system_fonts").then(
            (list) => {
                cachedFonts = list;
                return list;
            },
            () => ["SF Pro Text", "Helvetica Neue", "Arial", "Roboto"],
        );
        pendingFonts = promise;
        void promise.then(() => {
            if (pendingFonts === promise) pendingFonts = null;
        });
    }
    return pendingFonts;
}

function FontPickerRow({
    value,
    onChange,
}: {
    value: string;
    onChange: (v: string) => void;
}) {
    const t = useI18n();
    const [fonts, setFonts] = useState<string[]>(cachedFonts ?? []);

    useEffect(() => {
        if (cachedFonts) return;
        let cancelled = false;
        void loadSystemFonts().then((list) => {
            if (!cancelled) setFonts(list);
        });
        return () => {
            cancelled = true;
        };
    }, []);

    // Build deduplicated option list: default sentinel + system fonts. Keep
    // the saved value selectable before the font list loads so the trigger
    // never misreports a saved custom font as "Default".
    // The backend scan can report a family once per face/style;
    // dedupe (first occurrence wins) so SelectMenu keys stay
    // unique and the list has no repeated rows.
    const fontOptions = [...new Set(fonts.filter((f) => f.trim()))].map((f) => ({
        value: f,
        label: f,
    }));
    const options = [{ value: "", label: t("sys_font_default") }, ...fontOptions];
    if (value.trim() && !fontOptions.some((o) => o.value === value)) {
        options.splice(1, 0, { value, label: value });
    }

    return (
        <div className="row">
            <div className="row-label">
                <div>{t("sys_font")}</div>
                <div className="row-desc">{t("sys_font_desc")}</div>
            </div>
            <div className="row-control">
                <SelectMenu
                    value={value}
                    options={options}
                    ariaLabel={t("sys_font")}
                    minWidth={190}
                    onChange={onChange}
                />
            </div>
        </div>
    );
}

/** Curated accent swatch dots + custom color-wheel picker (default = mono). */
function AccentColorRow({
    value,
    onChange,
}: {
    value: string;
    onChange: (hex: string) => void;
}) {
    const t = useI18n();
    const normalized = value.trim().toLowerCase();
    const isCustom =
        normalized !== "" && !ACCENT_PRESETS.some((p) => p.hex === normalized);

    return (
        <div className="row">
            <div className="row-label">
                <div>{t("sys_accent_color")}</div>
                <div className="row-desc">{t("sys_accent_color_desc")}</div>
            </div>
            <div className="row-control accent-picker-row">
                {ACCENT_PRESETS.map((preset) => {
                    const active = normalized === preset.hex;
                    const label = t(preset.labelKey as I18nKey);
                    return (
                        <button
                            key={preset.id}
                            type="button"
                            className={`accent-dot${preset.hex === "" ? " is-mono" : ""}${active ? " active" : ""}`}
                            data-tip={label}
                            aria-label={label}
                            aria-pressed={active}
                            style={
                                preset.hex ? { backgroundColor: preset.hex } : undefined
                            }
                            onClick={() => onChange(preset.hex)}
                        />
                    );
                })}
                <label
                    className={`accent-dot accent-wheel${isCustom ? " active" : ""}`}
                    data-tip={t("accent_custom")}
                    style={isCustom ? { background: normalized } : undefined}
                >
                    <input
                        type="color"
                        value={normalized || "#9880d6"}
                        aria-label={t("accent_custom")}
                        onChange={(e) => onChange(e.target.value.toLowerCase())}
                    />
                </label>
            </div>
        </div>
    );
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

// ── Main component ─────────────────────────────────────────────────────────────

export default function Settings({
    section,
    addToast,
    display,
    onDisplayChange,
    customIconUrl,
    onCustomIconChange,
    onAbout,
    updateInstall,
    pendingMappingJump,
    onConsumeMappingJump,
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
                    if (cfgResult.status === "fulfilled") {
                        setCfg(cfgResult.value);
                        setCfgError(null);
                    } else {
                        setCfg(null);
                        setCfgError(mapBackendError(cfgResult.reason, t));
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
        async (sec: string, key: string, value: unknown): Promise<boolean> => {
            try {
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
                setCfg((prev) =>
                    prev
                        ? ({
                              ...prev,
                              ...direct,
                              [flat]: value,
                              [`${sec}_${flat}`]: value,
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
            const field = `${sec}.${key}`;
            const gatedWriterPatch = [...configGateRegistry.gates.entries()].some(
                ([gateKey, gate]) =>
                    gate.busy &&
                    gate.owner === gateOwner &&
                    (gateKey === `tag:${field}` ||
                        (gateKey === "subject-map" && field === "bangumi.subject_map") ||
                        (gateKey === "trakt-credentials" &&
                            (field === "trakt.client_id" ||
                                field === "trakt.client_secret"))),
            );
            if (
                !tryAcquireSharedHold(configFileGate, {
                    owner: gateOwner,
                    allowReloadPending: gatedWriterPatch,
                })
            ) {
                addToast(t("cfg_write_in_progress"), true);
                return Promise.resolve(false);
            }
            return scalarWriteQueue.run(field, () => writeScalarField(sec, key, value));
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
    let content: ReactNode;
    if (section === "config")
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
        content = <NetworkSection cfg={cfg} update={update} />;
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
    else if (section === "download")
        content = <DownloadSection cfg={cfg} update={update} />;
    else if (section === "system")
        content = (
            <SystemSection
                cfg={cfg}
                update={update}
                autostart={autostart}
                onAutostart={handleAutostart}
                display={display}
                onDisplayChange={onDisplayChange}
                customIconUrl={customIconUrl}
                onCustomIconChange={onCustomIconChange}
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

// ── Player ─────────────────────────────────────────────────────────────────────

function PlayerSection({
    cfg,
    update,
    addToast,
}: {
    cfg: ConfigDto;
    update: (s: string, k: string, v: unknown) => void;
    addToast: (msg: string, err?: boolean) => void;
}) {
    const t = useI18n();

    const PLAYERS = [
        { value: "mpv", label: "mpv" },
        { value: "iina", label: "IINA (macOS)" },
        { value: "vlc", label: "VLC" },
        { value: "mpc-hc", label: "MPC-HC (Windows)" },
        { value: "potplayer", label: "PotPlayer (Windows)" },
        { value: "dandanplay", label: "弹弹Play" },
    ];

    return (
        <>
            <div className="settings-group">
                <SelectRow
                    label={t("pl_type")}
                    desc={t("pl_type_desc")}
                    value={cfg.player}
                    options={PLAYERS}
                    onChange={(v) => update("emby", "player", v)}
                />
                <PlayerPathRow
                    value={cfg.player_path}
                    onCommit={(v) => update("dev", "player_path", v || null)}
                />
                <div className="settings-note">{t("pl_progress_support")}</div>
            </div>
            <div className="settings-group-title">{t("pl_startup")}</div>
            <div className="settings-group">
                <ToggleRow
                    label={t("pl_fullscreen")}
                    desc={t("pl_fullscreen_desc")}
                    checked={cfg.fullscreen}
                    onChange={(v) => update("emby", "fullscreen", v)}
                />
                <ToggleRow
                    label={t("pl_mute")}
                    desc={t("pl_mute_desc")}
                    checked={cfg.disable_audio}
                    onChange={(v) => update("emby", "disable_audio", v)}
                />
                <ToggleRow
                    label={t("pl_pretty_title")}
                    desc={t("pl_pretty_title_desc")}
                    checked={cfg.pretty_title}
                    onChange={(v) => update("dev", "pretty_title", v)}
                />
                <ToggleRow
                    label={t("pl_kill_start")}
                    desc={t("pl_kill_start_desc")}
                    checked={cfg.kill_process_at_start}
                    onChange={(v) => update("dev", "kill_process_at_start", v)}
                />
            </div>
            <div className="settings-group-title">{t("pl_playback")}</div>
            <div className="settings-group">
                <NumberRow
                    label={t("pl_completion_percent")}
                    desc={t("pl_completion_percent_desc")}
                    value={cfg.completion_percent ?? 90}
                    min={1}
                    max={100}
                    unit="%"
                    onCommit={(v) => update("dev", "completion_percent", v)}
                    onClamp={() => addToast(t("pl_completion_percent_invalid"), true)}
                />
                <NumberRow
                    label={t("pl_resume_rewind_sec")}
                    desc={t("pl_resume_rewind_sec_desc")}
                    value={cfg.resume_rewind_sec ?? 2}
                    min={0}
                    max={60}
                    unit="s"
                    onCommit={(v) => update("dev", "resume_rewind_sec", v)}
                    onClamp={() => addToast(t("pl_resume_rewind_sec_invalid"), true)}
                />
                <SegmentedRow
                    label={t("pl_chapters_priority")}
                    desc={t("pl_chapters_priority_desc")}
                    value={cfg.chapters_priority || "fallback"}
                    options={[
                        { value: "fallback", label: t("pl_chapters_priority_fallback") },
                        { value: "override", label: t("pl_chapters_priority_override") },
                        { value: "off", label: t("pl_chapters_priority_off") },
                    ]}
                    onChange={(v) => update("dev", "chapters_priority", v)}
                />
            </div>
        </>
    );
}

// ── Version prefer ─────────────────────────────────────────────────────────────

function VersionPreferSection({ cfg, update }: { cfg: ConfigDto; update: UpdateFn }) {
    const t = useI18n();
    return (
        <>
            <div className="settings-group-title" style={{ marginTop: 0 }}>
                {t("vp_priority")}
            </div>
            <div className="settings-group">
                <TagListRow
                    gateKey="dev.version_prefer"
                    label={t("vp_keywords")}
                    desc={t("vp_keywords_desc")}
                    tags={cfg.version_prefer}
                    placeholder={t("vp_keywords_placeholder")}
                    onAdd={async (tag) => {
                        const ok = await update("dev", "version_prefer", [
                            ...cfg.version_prefer,
                            tag,
                        ]);
                        return ok
                            ? { accepted: true }
                            : { accepted: false, message: t("tag_add_failed") };
                    }}
                    onRemove={(i) =>
                        update(
                            "dev",
                            "version_prefer",
                            cfg.version_prefer.filter((_, j) => j !== i),
                        )
                    }
                    onReorder={(from, to) =>
                        update(
                            "dev",
                            "version_prefer",
                            reorder(cfg.version_prefer, from, to),
                        )
                    }
                />
                <ToggleRow
                    label={t("vp_playlist")}
                    desc={t("vp_playlist_desc")}
                    checked={cfg.version_prefer_for_playlist}
                    onChange={(v) => update("dev", "version_prefer_for_playlist", v)}
                />
            </div>
            <div className="settings-group-title">{t("vp_subtitle")}</div>
            <div className="settings-group">
                <TagListRow
                    gateKey="dev.subtitle_priority"
                    label={t("vp_sub_priority")}
                    desc={t("vp_sub_priority_desc")}
                    tags={cfg.subtitle_priority}
                    placeholder={t("vp_sub_priority_placeholder")}
                    onAdd={async (tag) => {
                        const ok = await update("dev", "subtitle_priority", [
                            ...cfg.subtitle_priority,
                            tag,
                        ]);
                        return ok
                            ? { accepted: true }
                            : { accepted: false, message: t("tag_add_failed") };
                    }}
                    onRemove={(i) =>
                        update(
                            "dev",
                            "subtitle_priority",
                            cfg.subtitle_priority.filter((_, j) => j !== i),
                        )
                    }
                    onReorder={(from, to) =>
                        update(
                            "dev",
                            "subtitle_priority",
                            reorder(cfg.subtitle_priority, from, to),
                        )
                    }
                />
                <TagListRow
                    gateKey="dev.sub_extract_priority"
                    label={t("vp_sub_extract")}
                    desc={t("vp_sub_extract_desc")}
                    tags={cfg.sub_extract_priority}
                    placeholder={t("vp_sub_extract_placeholder")}
                    onAdd={async (tag) => {
                        const ok = await update("dev", "sub_extract_priority", [
                            ...cfg.sub_extract_priority,
                            tag,
                        ]);
                        return ok
                            ? { accepted: true }
                            : { accepted: false, message: t("tag_add_failed") };
                    }}
                    onRemove={(i) =>
                        update(
                            "dev",
                            "sub_extract_priority",
                            cfg.sub_extract_priority.filter((_, j) => j !== i),
                        )
                    }
                    onReorder={(from, to) =>
                        update(
                            "dev",
                            "sub_extract_priority",
                            reorder(cfg.sub_extract_priority, from, to),
                        )
                    }
                />
            </div>
            <div className="settings-group-title">{t("vp_limits")}</div>
            <div className="settings-group">
                <NumberRow
                    label={t("vp_max_eps")}
                    desc={t("vp_max_eps_desc")}
                    value={cfg.item_limit}
                    min={0}
                    unit={(count) => t("unit_eps", { count })}
                    onCommit={(v) => update("playlist", "item_limit", v)}
                />
                <TextareaRow
                    label={t("vp_filter")}
                    desc={t("vp_filter_desc")}
                    value={cfg.version_filter}
                    placeholder={t("vp_filter_placeholder")}
                    collapsible
                    onCommit={(v) => update("playlist", "version_filter", v)}
                    validate={async (v) => {
                        if (!v.trim()) return null;
                        try {
                            await invoke("validate_regex", { pattern: v });
                            return { ok: true, text: t("vp_filter_valid") };
                        } catch (e) {
                            const detail = typeof e === "string" ? e : "";
                            return {
                                ok: false,
                                text: detail
                                    ? `${t("vp_filter_invalid")}: ${detail}`
                                    : t("vp_filter_invalid"),
                            };
                        }
                    }}
                />
            </div>
        </>
    );
}

// ── Network ────────────────────────────────────────────────────────────────────

function NetworkSection({ cfg, update }: { cfg: ConfigDto; update: UpdateFn }) {
    const t = useI18n();
    return (
        <>
            <div className="settings-group-title" style={{ marginTop: 0 }}>
                {t("net_proxy_section")}
            </div>
            <div className="settings-group">
                <ProxyRow
                    label={t("net_proxy_http")}
                    desc={t("net_proxy_desc")}
                    value={cfg.proxy_http}
                    defaultScheme="http"
                    onCommit={(v) => update("dev", "proxy_http", v)}
                />
                <ProxyRow
                    label={t("net_proxy_https")}
                    desc={t("net_proxy_https_desc")}
                    value={cfg.proxy_https}
                    defaultScheme="http"
                    onCommit={(v) => update("dev", "proxy_https", v)}
                />
                <ToggleRow
                    label={t("net_proxy_enabled")}
                    desc={t("net_proxy_enabled_desc")}
                    checked={cfg.proxy_enabled}
                    onChange={(v) => update("dev", "proxy_enabled", v)}
                />
                <ToggleRow
                    label={t("net_skip_tls")}
                    desc={t("net_skip_tls_desc")}
                    checked={cfg.skip_certificate_verify}
                    onChange={(v) => update("dev", "skip_certificate_verify", v)}
                />
            </div>
            <div className="settings-group-title">{t("net_redirect")}</div>
            <div className="settings-group">
                <TagListRow
                    gateKey="dev.redirect_check_host"
                    label={t("net_redirect_hosts")}
                    desc={t("net_redirect_hosts_desc")}
                    tags={cfg.redirect_check_host}
                    placeholder="cdn.example.com"
                    onAdd={async (h) => {
                        const ok = await update("dev", "redirect_check_host", [
                            ...cfg.redirect_check_host,
                            h,
                        ]);
                        return ok
                            ? { accepted: true }
                            : { accepted: false, message: t("tag_add_failed") };
                    }}
                    onRemove={(i) =>
                        update(
                            "dev",
                            "redirect_check_host",
                            cfg.redirect_check_host.filter((_, j) => j !== i),
                        )
                    }
                />
            </div>
            <DownloadSettings cfg={cfg} update={update} />
        </>
    );
}

// ── System ─────────────────────────────────────────────────────────────────────

// ── Config (config file actions + backup / restore / reset / update) ──────────────

interface BackupEntry {
    name: string;
    path: string;
    size: number;
    created_ms: number;
}

interface UpdateInfo {
    current: string;
    latest: string;
    has_update: boolean;
    url: string;
    channel?: "stable" | "nightly";
}

/** Live progress frame emitted by the backend on the `update-progress` event. */
interface UpdateProgressEvent {
    phase: "download" | "extract" | "install";
    received: number;
    total: number;
}

/** Whole-number percent for a progress frame, or null when indeterminate. */
function progressPercent(p: UpdateProgressEvent | null): number | null {
    if (!p || p.total <= 0) return null;
    return Math.min(100, Math.round((p.received / p.total) * 100));
}

function ConfigSection({
    addToast,
    onConfigRestored,
}: {
    addToast: (msg: string, err?: boolean) => void;
    onConfigRestored: () => Promise<boolean | void>;
}) {
    const t = useI18n();
    const [busy, setBusy] = useState(false);
    // Restore/reset replace the whole config file, so they must
    // exclude every gated writer (subject-map, Trakt credentials,
    // tag lists) and vice versa: they acquire the entire gate
    // registry, which disables those writers for the duration,
    // and refuse while any of them — or a scalar patch shared-
    // holding the config-file gate — is in flight instead of
    // racing it last-writer-wins. Restart acquires the registry
    // the same way (it reloads the file into the server and
    // refreshes the snapshot), which also excludes the service
    // start/stop toggle holding its registered gate from `App`.
    // Backup/delete — and launching
    // the config editor, which seeds a missing file — take only
    // the config-file gate exclusively, but only while the whole
    // registry is idle (`tryAcquireGateIfRegistryIdle`): a gated
    // writer in its pre-patch phase (an import still fetching, a
    // queued HostScope commit, a Trakt switch) holds its field
    // gate, so either action refuses instead of inserting itself
    // ahead of the writer's patch — which would then fail
    // against the held config-file gate, or let a backup capture
    // the switch's intermediate state. Writers starting after
    // the acquisition check the config-file gate first, so
    // holding it alone excludes them; acquiring their field
    // gates too would clear a recorded credential failure a
    // queued Trakt action must still be invalidated by.
    // `configWriteBlocked` is the rendered twin (buttons
    // disabled, including for a previous mount's write this
    // section never saw start); the gate acquisitions in the
    // handlers are the authority.
    const gateOwner = useConfigGateOwner();
    const configWriteBlocked = useAnyConfigGateBusy();
    const [backups, setBackups] = useState<BackupEntry[]>([]);
    const [expanded, setExpanded] = useState(false);
    const [restoreProgress, setRestoreProgress] = useState<RestoreProgressState | null>(
        null,
    );
    // Pending destructive actions awaiting confirmation.
    const [restoreTarget, setRestoreTarget] = useState<BackupEntry | null>(null);
    const [importPath, setImportPath] = useState<string | null>(null);
    const [deleteTarget, setDeleteTarget] = useState<BackupEntry | null>(null);
    const [confirmReset, setConfirmReset] = useState(false);

    // Latest refresh wins: the mount read and a post-backup/
    // restore/delete re-read can overlap, and the older list
    // landing last must not resurrect a deleted backup (or hide
    // a fresh one).
    const backupsSeqRef = useRef(createLatestRequestGuard());
    const refreshBackups = useCallback(async () => {
        const seq = backupsSeqRef.current.next();
        try {
            const list = await invoke<BackupEntry[]>("list_config_backups");
            if (backupsSeqRef.current.isCurrent(seq)) setBackups(list);
        } catch {
            if (backupsSeqRef.current.isCurrent(seq)) setBackups([]);
        }
    }, []);

    useEffect(() => {
        const id = setTimeout(() => void refreshBackups(), 0);
        return () => clearTimeout(id);
    }, [refreshBackups]);

    const fmtTime = (ms: number) => (ms > 0 ? new Date(ms).toLocaleString() : "—");

    const handleOpenFolder = async () => {
        try {
            await invoke("open_config_folder");
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        }
    };

    const handleEditConfig = async () => {
        // Registry-idle config-file hold, like backup/delete:
        // `edit_config` seeds the file when it is missing, so
        // launching it must refuse while any writer — scalar
        // patch, gated writer in its pre-patch phase,
        // restore/reset — is in flight, and block writers for
        // the launch. The hold covers only the invoke (the
        // backend spawns the editor and returns); the user's
        // later hand-edit in that editor is outside any gate,
        // as it always was. Settlement reloads like a writer's:
        // a seeded file is a config change a remounted snapshot
        // must not miss.
        if (
            !tryAcquireGateIfRegistryIdle(configGateRegistry, configFileGate, {
                owner: gateOwner,
            })
        ) {
            addToast(t("cfg_write_in_progress"), true);
            return;
        }
        try {
            await invoke("edit_config");
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        } finally {
            releaseSharedGate(configFileGate);
        }
    };

    const handleRestart = async () => {
        // Gated like restore/reset: restarting while a patch or
        // gated write is in flight would load the pre-write file
        // into the server and refresh the snapshot under the
        // writer; a writer starting mid-restart would patch the
        // file the restart is loading. The registry includes the
        // service gate, so a start/stop toggle from the top bar
        // or Overview dial excludes — and is excluded by — this.
        const heldGates = tryAcquireAllSharedGates(configGateRegistry.gates.values(), {
            owner: gateOwner,
        });
        if (!heldGates) {
            addToast(t("cfg_write_in_progress"), true);
            return;
        }
        setBusy(true);
        try {
            const port = await invoke<number>("restart_server");
            addToast(t("toast_restarted", { port }));
            await onConfigRestored();
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        } finally {
            setBusy(false);
            releaseAllSharedGates(heldGates);
        }
    };

    const handleBackup = async () => {
        // Registry-idle config-file hold (see the section
        // comment): refuses while any writer — scalar patch,
        // gated writer in its pre-patch phase, restore/reset —
        // is in flight, and blocks all of them for the capture.
        // Read-only against the config, so its settlement owes
        // no reload.
        if (
            !tryAcquireGateIfRegistryIdle(configGateRegistry, configFileGate, {
                owner: gateOwner,
                reloadOnSettle: false,
            })
        ) {
            addToast(t("cfg_write_in_progress"), true);
            return;
        }
        setBusy(true);
        try {
            await invoke<BackupEntry>("backup_config");
            addToast(t("cfg_backup_done"));
            setExpanded(true);
            await refreshBackups();
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        } finally {
            setBusy(false);
            releaseSharedGate(configFileGate);
        }
    };

    const handleImport = async () => {
        setBusy(true);
        try {
            const selected = await openDialog({
                multiple: false,
                directory: false,
                filters: [{ name: "Backup", extensions: ["zip"] }],
            });
            if (typeof selected === "string") {
                setImportPath(selected);
            }
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        } finally {
            setBusy(false);
        }
    };

    // Recorded residual (2026-12-31): this progress is
    // simulated, and doRestore holds every gate until it
    // finishes even if the restore itself landed sooner; a
    // failure notice also dies with an unmount. Accepted as a
    // display-only cost — the gates are the correctness part.
    const runRestoreProgress = async (isCancelled: () => boolean) => {
        let progress = 0;
        setRestoreProgress({ status: "running", progress });

        while (progress < 100) {
            await delay(randomBetween(160, 360));
            if (isCancelled()) return;
            progress = Math.min(100, progress + randomBetween(4, 11));
            setRestoreProgress({ status: "running", progress });
        }

        if (isCancelled()) return;
        setRestoreProgress({ status: "waiting", progress: 100 });
    };

    const doRestore = async (path: string) => {
        // Whole-file write: exclude every gated writer, or refuse
        // with feedback while one is in flight (its write would
        // otherwise land on — or be overwritten by — the restored
        // file, and its snapshot would swallow the restore). The
        // gates stay held through the reload, so writers re-enable
        // only against the restored snapshot; a Trakt action
        // queued behind the held credential gate drains after.
        const heldGates = tryAcquireAllSharedGates(configGateRegistry.gates.values(), {
            owner: gateOwner,
        });
        if (!heldGates) {
            addToast(t("cfg_write_in_progress"), true);
            return;
        }
        setBusy(true);
        setRestoreProgress({ status: "running", progress: 0 });
        let progressCancelled = false;
        const restoreTask = invoke("restore_config", { path });
        const progressTask = runRestoreProgress(() => progressCancelled);

        try {
            await restoreTask;
            await progressTask;
            await onConfigRestored();
            addToast(t("cfg_restore_done"));
            await refreshBackups();
            setRestoreProgress(null);
        } catch (e) {
            progressCancelled = true;
            setRestoreProgress({
                status: "failed",
                progress: 100,
                error: mapRestoreError(e, t),
            });
            void progressTask;
            // A restore can fail after the file was already
            // replaced; reload before the gates release (finally)
            // so writers never re-enable against the pre-restore
            // snapshot. This mount's own settlement triggers no
            // observer reload.
            await onConfigRestored();
        } finally {
            setBusy(false);
            // The file may have been replaced even on failure
            // (write landed, apply failed): remembered HostScope
            // switch-back targets were keyed to the old file and
            // must not resurrect over the restored one.
            clearSavedCustomHosts(savedCustomHostStore);
            releaseAllSharedGates(heldGates);
        }
    };

    const doDelete = async (path: string) => {
        // Registry-idle config-file hold, like backup: deleting
        // the archive a restore is reading (or while any writer
        // is in flight, pre-patch phase included) must refuse
        // instead of racing it. The confirm modal outlives the
        // rendered disabled state, so this handler check — not
        // the button — is the authority.
        if (
            !tryAcquireGateIfRegistryIdle(configGateRegistry, configFileGate, {
                owner: gateOwner,
                reloadOnSettle: false,
            })
        ) {
            addToast(t("cfg_write_in_progress"), true);
            return;
        }
        setBusy(true);
        try {
            await invoke("delete_config_backup", { path });
            await refreshBackups();
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        } finally {
            setBusy(false);
            releaseSharedGate(configFileGate);
        }
    };

    const doReveal = async (path: string) => {
        try {
            await invoke("reveal_config_backup", { path });
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        }
    };

    const doReset = async () => {
        setConfirmReset(false);
        // Whole-file write, gated exactly like doRestore above.
        const heldGates = tryAcquireAllSharedGates(configGateRegistry.gates.values(), {
            owner: gateOwner,
        });
        if (!heldGates) {
            addToast(t("cfg_write_in_progress"), true);
            return;
        }
        setBusy(true);
        try {
            await invoke("reset_config");
            // Local deviation: reload like restore does, so resetting
            // from the invalid-config error state recovers Settings
            // instead of leaving cfg null until remount.
            await onConfigRestored();
            addToast(t("cfg_reset_done"));
        } catch (e) {
            addToast(mapBackendError(e, t), true);
            // Same as doRestore: a reset that failed after writing
            // must refresh the snapshot before the gates release.
            await onConfigRestored();
        } finally {
            setBusy(false);
            clearSavedCustomHosts(savedCustomHostStore);
            releaseAllSharedGates(heldGates);
        }
    };

    return (
        <>
            {/* Config file */}
            <div className="settings-group-title" style={{ marginTop: 0 }}>
                {t("cfg_file_title")}
            </div>
            <div className="settings-group">
                <div className="row">
                    <div className="row-label">
                        <div>{t("ov_config_file")}</div>
                        <div className="row-desc">{t("ov_config_file_desc")}</div>
                    </div>
                    <div className="row-control">
                        <button className="btn" onClick={() => void handleOpenFolder()}>
                            {t("open_dir")}
                        </button>
                        <button
                            className="btn"
                            disabled={busy || configWriteBlocked}
                            onClick={() => void handleEditConfig()}
                        >
                            {t("ov_edit_config")}
                        </button>
                    </div>
                </div>
                <ButtonRow
                    label={t("ov_restart")}
                    desc={t("ov_restart_desc")}
                    button={t("ov_restart")}
                    disabled={busy || configWriteBlocked}
                    onClick={() => void handleRestart()}
                />
            </div>

            {/* Backup & restore */}
            <div className="settings-group-title">{t("cfg_backup_title")}</div>
            <div className="settings-group">
                <ButtonRow
                    label={t("cfg_backup_now")}
                    desc={t("cfg_backup_now_desc")}
                    button={busy ? t("cfg_backup_busy") : t("cfg_backup_now")}
                    disabled={busy || configWriteBlocked}
                    onClick={() => void handleBackup()}
                />
                <div
                    className="row"
                    style={{ flexDirection: "column", alignItems: "stretch" }}
                >
                    <div
                        className="row-label"
                        role="button"
                        tabIndex={0}
                        aria-expanded={expanded}
                        style={{
                            display: "flex",
                            flexDirection: "row",
                            justifyContent: "space-between",
                            alignItems: "center",
                            cursor: "pointer",
                            width: "100%",
                        }}
                        onClick={() => setExpanded((v) => !v)}
                        onKeyDown={(e) => {
                            if (isImeComposing(e)) return;
                            if (e.key === "Enter" || e.key === " ") {
                                e.preventDefault();
                                setExpanded((v) => !v);
                            }
                        }}
                    >
                        <div>
                            <div>{t("cfg_backup_list")}</div>
                            <div className="row-desc">
                                {t("cfg_backup_list_desc", { count: backups.length })}
                            </div>
                        </div>
                        <span className="backup-chevron">
                            <ChevronIcon open={expanded} />
                        </span>
                    </div>
                    {expanded && (
                        <div className="backup-list">
                            {backups.length === 0 && (
                                <div className="row-desc">{t("cfg_backup_empty")}</div>
                            )}
                            {backups.map((b) => (
                                <div key={b.path} className="backup-item">
                                    <div style={{ minWidth: 0 }}>
                                        <div className="code backup-item-name">
                                            {b.name}
                                        </div>
                                        <div className="row-desc">
                                            {fmtTime(b.created_ms)} ·{" "}
                                            {formatBytes(b.size)}
                                        </div>
                                    </div>
                                    <div
                                        className="row-control"
                                        style={{ flexShrink: 0 }}
                                    >
                                        <button
                                            className="btn"
                                            onClick={() => void doReveal(b.path)}
                                        >
                                            {t("cfg_view")}
                                        </button>
                                        <button
                                            className="btn"
                                            disabled={busy || configWriteBlocked}
                                            onClick={() => setRestoreTarget(b)}
                                        >
                                            {t("cfg_restore")}
                                        </button>
                                        <button
                                            className="btn btn-danger"
                                            disabled={busy || configWriteBlocked}
                                            onClick={() => setDeleteTarget(b)}
                                        >
                                            {t("cfg_delete")}
                                        </button>
                                    </div>
                                </div>
                            ))}
                        </div>
                    )}
                </div>
                <ButtonRow
                    label={t("cfg_import")}
                    desc={t("cfg_import_desc")}
                    button={busy ? t("cfg_importing") : t("cfg_import")}
                    disabled={busy || configWriteBlocked}
                    onClick={() => void handleImport()}
                />
            </div>

            {/* Reset */}
            <div className="settings-group-title">{t("cfg_reset_title")}</div>
            <div className="settings-group">
                <ButtonRow
                    label={t("cfg_reset")}
                    desc={t("cfg_reset_desc")}
                    button={t("cfg_reset")}
                    danger
                    disabled={busy || configWriteBlocked}
                    onClick={() => setConfirmReset(true)}
                />
            </div>

            {restoreTarget && (
                <ConfirmModal
                    title={t("cfg_restore_confirm_title")}
                    message={t("cfg_restore_confirm_message", {
                        name: restoreTarget.name,
                    })}
                    confirmLabel={t("cfg_restore")}
                    cancelLabel={t("cache_confirm_cancel")}
                    onConfirm={() => {
                        const path = restoreTarget.path;
                        setRestoreTarget(null);
                        void doRestore(path);
                    }}
                    onCancel={() => setRestoreTarget(null)}
                />
            )}

            {importPath && (
                <ConfirmModal
                    title={t("cfg_import_confirm_title")}
                    message={t("cfg_import_confirm_message")}
                    confirmLabel={t("cfg_restore")}
                    cancelLabel={t("cache_confirm_cancel")}
                    onConfirm={() => {
                        const path = importPath;
                        setImportPath(null);
                        void doRestore(path);
                    }}
                    onCancel={() => setImportPath(null)}
                />
            )}

            {deleteTarget && (
                <ConfirmModal
                    title={t("cfg_delete_confirm_title")}
                    message={t("cfg_delete_confirm_message", {
                        name: deleteTarget.name,
                    })}
                    confirmLabel={t("cfg_delete")}
                    cancelLabel={t("cache_confirm_cancel")}
                    danger
                    onConfirm={() => {
                        const path = deleteTarget.path;
                        setDeleteTarget(null);
                        void doDelete(path);
                    }}
                    onCancel={() => setDeleteTarget(null)}
                />
            )}

            {confirmReset && (
                <ConfirmModal
                    title={t("cfg_reset_confirm_title")}
                    message={t("cfg_reset_confirm_message")}
                    confirmLabel={t("cfg_reset")}
                    cancelLabel={t("cache_confirm_cancel")}
                    danger
                    onConfirm={() => void doReset()}
                    onCancel={() => setConfirmReset(false)}
                />
            )}

            {restoreProgress && (
                <RestoreProgressModal
                    state={restoreProgress}
                    onDismiss={() => setRestoreProgress(null)}
                />
            )}
        </>
    );
}

// ── Download ───────────────────────────────────────────────────────────────────

/** Download folder + speed limit; rendered inside `网络与路径`. */
function DownloadSettings({
    cfg,
    update,
}: {
    cfg: ConfigDto;
    update: (s: string, k: string, v: unknown) => void;
}) {
    const t = useI18n();
    const [local, setLocal] = useState(cfg.download_dir);
    // Keyed by the checked text, like PlayerPathRow: an
    // in-flight result for text an external change replaced
    // never marks the current directory.
    const [pathCheck, setPathCheck] = useState<{
        path: string;
        valid: boolean;
    } | null>(cfg.download_dir ? { path: cfg.download_dir, valid: true } : null);
    const pathValid = pathCheck?.path === local ? pathCheck.valid : null;
    const [defaultDir, setDefaultDir] = useState("");
    const debounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const validateSeqRef = useRef(createLatestRequestGuard());
    // Follow external changes (restore/reset, another writer):
    // without this the row kept showing — and on blur committed
    // back — the pre-restore directory, silently undoing the
    // restore. Only when the field is not dirty: text the user
    // typed but has not committed is theirs to keep (the
    // recorded input-row residual), so a prop change landing
    // mid-edit does not overwrite it.
    const [prevDownloadDir, setPrevDownloadDir] = useState(cfg.download_dir);
    if (prevDownloadDir !== cfg.download_dir) {
        const wasDirty = local !== prevDownloadDir;
        setPrevDownloadDir(cfg.download_dir);
        if (!wasDirty) {
            setLocal(cfg.download_dir);
            setPathCheck(
                cfg.download_dir ? { path: cfg.download_dir, valid: true } : null,
            );
        }
    }

    useEffect(() => {
        void invoke<string>("default_download_dir").then(setDefaultDir);
    }, []);

    const validatePath = useCallback(async (p: string) => {
        const seq = validateSeqRef.current.next();
        if (!p.trim()) {
            setPathCheck(null);
            return;
        }
        try {
            const exists = await invoke<boolean>("path_exists", { path: p });
            if (validateSeqRef.current.isCurrent(seq)) {
                setPathCheck({ path: p, valid: exists });
            }
        } catch {
            if (validateSeqRef.current.isCurrent(seq)) setPathCheck(null);
        }
    }, []);

    const handleChange = (p: string) => {
        setLocal(p);
        validateSeqRef.current.invalidate();
        if (debounceRef.current) clearTimeout(debounceRef.current);
        debounceRef.current = setTimeout(() => void validatePath(p), 400);
    };

    const commit = (val: string) => {
        update("gui", "download_dir", val || null);
    };

    const handlePick = async () => {
        const picked = await invoke<string | null>("pick_folder");
        if (picked) {
            validateSeqRef.current.invalidate();
            setLocal(picked);
            setPathCheck({ path: picked, valid: true });
            commit(picked);
        }
    };

    return (
        <>
            <div className="settings-group-title">{t("net_download_section")}</div>
            <div className="settings-group">
                <div
                    className="row"
                    style={{
                        flexDirection: "column",
                        alignItems: "stretch",
                        gap: 0,
                    }}
                >
                    <div
                        style={{
                            display: "flex",
                            alignItems: "center",
                            gap: 12,
                            minHeight: 54,
                        }}
                    >
                        <div className="row-label">
                            <div>{t("dl_folder")}</div>
                            <div className="row-desc">{t("dl_folder_desc")}</div>
                        </div>
                        <div
                            className="row-control"
                            style={{ flexShrink: 1, minWidth: 0, gap: 6 }}
                        >
                            <input
                                className={`input code${
                                    pathValid === false ? " error" : ""
                                }`}
                                style={{ flex: 1, minWidth: 140 }}
                                value={local}
                                placeholder={defaultDir || t("dl_placeholder")}
                                onChange={(e) => handleChange(e.target.value)}
                                onBlur={() => {
                                    if (local !== cfg.download_dir) commit(local);
                                }}
                                onKeyDown={(e) => {
                                    // IME composing: Enter/Escape belong to the IME.
                                    if (isImeComposing(e)) return;
                                    if (e.key === "Enter")
                                        (e.target as HTMLInputElement).blur();
                                }}
                            />
                            <button
                                className="btn"
                                style={{ whiteSpace: "nowrap", flexShrink: 0 }}
                                onClick={() => void handlePick()}
                            >
                                {t("dl_browse")}
                            </button>
                        </div>
                    </div>
                    {pathValid === false && (
                        <div
                            className="path-error-hint"
                            style={{ paddingLeft: 16, paddingBottom: 8 }}
                        >
                            {t("dl_path_error")}
                        </div>
                    )}
                </div>
                <NumberRow
                    label={t("sys_speed_limit")}
                    desc={t("sys_speed_limit_desc")}
                    value={cfg.speed_limit_mb}
                    min={0}
                    unit="MB/s"
                    onCommit={(v) => update("gui", "speed_limit_mb", v)}
                />
                <div className="settings-note">{t("sys_download_note")}</div>
            </div>
        </>
    );
}

/** Standalone download route (kept for the legacy `SectionTab` union). */
function DownloadSection({
    cfg,
    update,
}: {
    cfg: ConfigDto;
    update: (s: string, k: string, v: unknown) => void;
}) {
    return <DownloadSettings cfg={cfg} update={update} />;
}

function SystemSection({
    cfg,
    update,
    autostart,
    onAutostart,
    display,
    onDisplayChange,
    customIconUrl,
    onCustomIconChange,
    addToast,
    onAbout,
    updateInstall,
}: {
    cfg: ConfigDto;
    update: (s: string, k: string, v: unknown) => void;
    autostart: boolean;
    onAutostart: (v: boolean) => void;
    display: DisplaySettings;
    onDisplayChange: (patch: Partial<DisplaySettings>) => void;
    customIconUrl: string | null;
    onCustomIconChange: (url: string | null) => void;
    addToast: (msg: string, err?: boolean) => void;
    onAbout: () => void;
    updateInstall: UpdateInstallState;
}) {
    const t = useI18n();

    const dpr =
        typeof window !== "undefined" ? window.devicePixelRatio.toFixed(1) : "1.0";

    // ── Cache ────────────────────────────────────────────────────────────────
    const [cacheSize, setCacheSize] = useState<number | null>(null);
    const [confirmClear, setConfirmClear] = useState(false);

    // Latest refresh wins (mount read vs. post-clear re-read).
    const cacheSizeSeqRef = useRef(createLatestRequestGuard());
    const refreshCacheSize = useCallback(async () => {
        const seq = cacheSizeSeqRef.current.next();
        try {
            const size = await invoke<number>("get_cache_size");
            if (cacheSizeSeqRef.current.isCurrent(seq)) setCacheSize(size);
        } catch {
            if (cacheSizeSeqRef.current.isCurrent(seq)) setCacheSize(null);
        }
    }, []);

    useEffect(() => {
        // Defer to a macrotask so the setState in refreshCacheSize does not run
        // synchronously inside the effect body (avoids cascading renders).
        const id = setTimeout(() => void refreshCacheSize(), 0);
        return () => clearTimeout(id);
    }, [refreshCacheSize]);

    const doClearCache = async () => {
        setConfirmClear(false);
        try {
            // Recorded residual (2026-12-31): the stopped check
            // and the clear are two invokes (TOCTOU — the service
            // can start between them; the backend re-checks and
            // refuses), and busy state here is component-local,
            // so a remount can re-enter. Consequence is a refused
            // or repeated clear, not corruption. Accepted.
            // Guard: clearing is only safe while the service is stopped.
            const status = await invoke<{ running: boolean }>("get_server_status");
            if (status.running) {
                addToast(t("cache_stop_first"), true);
                return;
            }
            const freed = await invoke<number>("clear_cache");
            addToast(t("cache_cleared").replace("{size}", formatBytes(freed)));
            await refreshCacheSize();
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        }
    };

    // ── Update ─────────────────────────────────────────────────────────────────
    const [checking, setChecking] = useState(false);
    const [updateResult, setUpdateResult] = useState<UpdateInfo | null>(null);
    const {
        downloading: downloadingUpdate,
        progress: updateProgress,
        startInstall: startInstallUpdate,
    } = updateInstall;
    // Rendered twin of the registered update-install gate: the
    // install button disables while a whole-registry holder
    // (restart/restore/reset) excludes an install. App's
    // synchronous acquisition stays the authority — a refusal
    // there toasts instead of installing.
    const updateGateBusy = useSharedGateBusy(updateGate);

    // Latest check wins: the button disables while checking,
    // but two clicks in one tick (or a channel switch mid-check,
    // which invalidates below) can still overlap invokes, and
    // the older verdict must not land over the newer state.
    const checkUpdateSeqRef = useRef(createLatestRequestGuard());
    const doCheckUpdate = async () => {
        const seq = checkUpdateSeqRef.current.next();
        setChecking(true);
        setUpdateResult(null);
        try {
            // The automatic-check cooldown lives in the backend
            // (startup check + persisted stamp); a manual check here
            // is a plain invoke.
            const info = await invoke<UpdateInfo>("check_update");
            if (checkUpdateSeqRef.current.isCurrent(seq)) setUpdateResult(info);
        } catch (e) {
            if (checkUpdateSeqRef.current.isCurrent(seq)) {
                addToast(mapUpdateError(e, t) ?? t("cfg_update_check_failed"), true);
            }
        } finally {
            if (checkUpdateSeqRef.current.isCurrent(seq)) setChecking(false);
        }
    };

    const doInstallUpdate = async () => {
        if (!updateResult?.has_update || downloadingUpdate) return;
        await startInstallUpdate(updateResult.latest, updateResult.channel ?? null);
    };

    const LANG_OPTIONS = [
        { value: "system", label: t("sys_lang_system") },
        { value: "zh-CN", label: "简体中文" },
        { value: "zh-TW", label: "繁體中文" },
        { value: "en", label: "English" },
        { value: "ja", label: "日本語" },
        { value: "ko", label: "한국어" },
        { value: "de", label: "Deutsch" },
        { value: "it", label: "Italiano" },
        { value: "fr", label: "Français" },
        { value: "es", label: "Español" },
        { value: "pt", label: "Português" },
        { value: "ru", label: "Русский" },
        { value: "uk", label: "Українська" },
        { value: "pl", label: "Polski" },
        { value: "sk", label: "Slovenčina" },
        { value: "sr", label: "Српски" },
        { value: "tr", label: "Türkçe" },
        { value: "th", label: "ไทย" },
        { value: "id", label: "Indonesia" },
        { value: "ar", label: "العربية" },
        { value: "he", label: "עברית" },
    ];

    const FONT_SIZE_OPTIONS = [
        { value: "12", label: t("font_12") },
        { value: "13", label: t("font_13") },
        { value: "14", label: t("font_14") },
        { value: "15", label: t("font_15") },
        { value: "16", label: t("font_16") },
    ];

    const ZOOM_OPTIONS = [
        { value: "0.8", label: "80%" },
        { value: "0.9", label: "90%" },
        { value: "1", label: "100%" },
        { value: "1.1", label: "110%" },
        { value: "1.25", label: "125%" },
        { value: "1.5", label: "150%" },
        { value: "1.75", label: "175%" },
        { value: "2", label: "200%" },
    ];

    const LOG_LEVELS = [
        { value: "error", label: t("log_error") },
        { value: "warn", label: t("log_warn") },
        { value: "info", label: t("log_info") },
        { value: "debug", label: t("log_debug") },
        { value: "trace", label: t("log_trace") },
    ];

    return (
        <>
            {/* Appearance */}
            <div className="settings-group-title" style={{ marginTop: 0 }}>
                {t("sys_appearance")}
            </div>
            <div className="settings-group">
                <SegmentedRow
                    label={t("sys_theme")}
                    desc={t("sys_theme_desc")}
                    value={display.theme}
                    options={[
                        { value: "system", label: t("sys_theme_system") },
                        { value: "dark", label: t("sys_theme_dark") },
                        { value: "light", label: t("sys_theme_light") },
                    ]}
                    onChange={(v) => onDisplayChange({ theme: v as ThemeMode })}
                />
                <SelectRow
                    label={t("sys_ui_style")}
                    desc={t("sys_ui_style_desc")}
                    value={display.uiStyle ?? "kiseki"}
                    minWidth={195}
                    options={[
                        {
                            value: "kiseki",
                            label: t("sys_ui_style_kiseki"),
                            swatch: ["#10100f", "#f7f6f1"],
                        },
                        {
                            value: "classic",
                            label: t("sys_ui_style_classic"),
                            swatch: ["#0d0d0f", "#f8f8f8"],
                        },
                        {
                            value: "charcoal",
                            label: t("sys_ui_style_charcoal"),
                            swatch: ["#18181b", "#f4f4f3"],
                        },
                        {
                            value: "slate",
                            label: t("sys_ui_style_slate"),
                            swatch: ["#191d26", "#f3f5f8"],
                        },
                        {
                            value: "vesper",
                            label: "Vesper",
                            swatch: ["#101010", "#f8f6f2"],
                        },
                        {
                            value: "github-dark",
                            label: "GitHub",
                            swatch: ["#0d1117", "#ffffff"],
                        },
                        {
                            value: "vscode",
                            label: "VS Code",
                            swatch: ["#1e1e1e", "#f8f8f8"],
                        },
                        {
                            value: "one-dark",
                            label: "One Dark Pro",
                            swatch: ["#282c34", "#f8f9fb"],
                        },
                        {
                            value: "tokyo-night",
                            label: "Tokyo Night",
                            swatch: ["#1a1b26", "#f3f4f8"],
                        },
                        {
                            value: "catppuccin",
                            label: "Catppuccin",
                            swatch: ["#1e1e2e", "#eff1f5"],
                        },
                        {
                            value: "dracula",
                            label: "Dracula",
                            swatch: ["#282a36", "#f8f7fb"],
                        },
                        {
                            value: "everforest",
                            label: "Everforest",
                            swatch: ["#2d353b", "#f7f4e8"],
                        },
                        {
                            value: "nord",
                            label: "Nord",
                            swatch: ["#2e3440", "#eceff4"],
                        },
                    ]}
                    onChange={(v) => onDisplayChange({ uiStyle: v as UiStyle })}
                />
                <AccentColorRow
                    value={display.accentColor ?? ""}
                    onChange={(hex) => onDisplayChange({ accentColor: hex })}
                />
                <SegmentedRow
                    label={t("sys_nav_style")}
                    desc={t("sys_nav_style_desc")}
                    value={display.navStyle ?? "boxed"}
                    disabled={(display.navLayout ?? "topbar") === "console"}
                    options={[
                        { value: "boxed", label: t("sys_nav_style_boxed") },
                        { value: "flat", label: t("sys_nav_style_flat") },
                    ]}
                    onChange={(v) =>
                        onDisplayChange({ navStyle: v as DisplaySettings["navStyle"] })
                    }
                />
                <SegmentedRow
                    label={t("sys_nav_layout")}
                    desc={t("sys_nav_layout_desc")}
                    value={display.navLayout ?? "topbar"}
                    options={[
                        { value: "topbar", label: t("sys_nav_layout_topbar") },
                        { value: "console", label: t("sys_nav_layout_console") },
                    ]}
                    onChange={(v) =>
                        onDisplayChange({
                            navLayout: v as DisplaySettings["navLayout"],
                        })
                    }
                />
                <ToggleRow
                    label={t("sys_air_depth")}
                    desc={t("sys_air_depth_desc")}
                    checked={display.airDepth ?? true}
                    onChange={(v) => onDisplayChange({ airDepth: v })}
                />
                <SegmentedRow
                    label={t("sys_platform_columns")}
                    desc={t("sys_platform_columns_desc")}
                    value={display.platformColumns ?? "compact"}
                    options={[
                        { value: "compact", label: t("sys_platform_columns_compact") },
                        { value: "equal", label: t("sys_platform_columns_equal") },
                    ]}
                    onChange={(v) =>
                        onDisplayChange({
                            platformColumns: v as DisplaySettings["platformColumns"],
                        })
                    }
                />
                <SegmentedRow
                    label={t("sys_bg_atmos")}
                    desc={t("sys_bg_atmos_desc")}
                    value={display.bgAtmos ?? "none"}
                    options={[
                        { value: "none", label: t("sys_bg_atmos_none") },
                        { value: "corners", label: t("sys_bg_atmos_corners") },
                        { value: "mist", label: t("sys_bg_atmos_mist") },
                    ]}
                    onChange={(v) =>
                        onDisplayChange({ bgAtmos: v as DisplaySettings["bgAtmos"] })
                    }
                />
                <SegmentedRow
                    label={t("sys_motion_level")}
                    desc={t("sys_motion_level_desc")}
                    value={display.motionLevel ?? "flow10"}
                    options={[
                        { value: "flow10", label: t("sys_motion_level_flow10") },
                        { value: "instant", label: t("sys_motion_level_instant") },
                        { value: "static", label: t("sys_motion_level_static") },
                    ]}
                    onChange={(v) =>
                        onDisplayChange({
                            motionLevel: v as DisplaySettings["motionLevel"],
                        })
                    }
                />
                <ToggleRow
                    label={t("sys_topbar_status")}
                    desc={t("sys_topbar_status_desc")}
                    checked={display.showTopbarStatus ?? false}
                    disabled={(display.navLayout ?? "topbar") === "console"}
                    onChange={(v) => onDisplayChange({ showTopbarStatus: v })}
                />
                <SelectRow
                    label={t("sys_lang")}
                    desc={t("sys_lang_desc")}
                    value={display.lang}
                    options={LANG_OPTIONS}
                    onChange={(v) => onDisplayChange({ lang: v as LangMode })}
                />
                <ToggleRow
                    label={t("sys_brand_logo")}
                    desc={t("sys_brand_logo_desc")}
                    checked={display.showBrandLogo ?? true}
                    onChange={(v) => onDisplayChange({ showBrandLogo: v })}
                />
                <CustomIconRow
                    iconUrl={customIconUrl}
                    onChange={onCustomIconChange}
                    addToast={addToast}
                />
                <InputRow
                    label={t("sys_brand_name")}
                    desc={t("sys_brand_name_desc")}
                    value={display.customBrandName ?? ""}
                    placeholder={t("app_name")}
                    onCommit={(v) => onDisplayChange({ customBrandName: v.trim() })}
                />
            </div>

            {/* Display */}
            <div className="settings-group-title">{t("sys_display")}</div>
            <div className="settings-group">
                <SelectRow
                    label={t("sys_font_size")}
                    desc={t("sys_font_size_desc")}
                    value={String(display.fontSize)}
                    options={FONT_SIZE_OPTIONS}
                    onChange={(v) => onDisplayChange({ fontSize: parseInt(v, 10) })}
                />
                <SelectRow
                    label={t("sys_zoom")}
                    desc={t("sys_zoom_desc", { dpr })}
                    value={String(display.zoom)}
                    options={ZOOM_OPTIONS}
                    onChange={(v) => onDisplayChange({ zoom: parseFloat(v) })}
                />
                <FontPickerRow
                    value={display.fontFamily}
                    onChange={(v) => onDisplayChange({ fontFamily: v })}
                />
            </div>

            {/* Startup */}
            <div className="settings-group-title">{t("sys_startup")}</div>
            <div className="settings-group">
                <ToggleRow
                    label={t("sys_autostart")}
                    desc={t("sys_autostart_desc")}
                    checked={autostart}
                    onChange={onAutostart}
                />
                <ToggleRow
                    label={t("sys_silent_start")}
                    desc={t("sys_silent_start_desc")}
                    checked={cfg.silent_start}
                    onChange={(v) => update("gui", "silent_start", v)}
                />
            </div>

            {/* Notifications */}
            <div className="settings-group-title">{t("sys_notifications")}</div>
            <div className="settings-group">
                <SegmentedRow
                    label={t("sys_sync_notify_mode")}
                    desc={t("sys_sync_notify_mode_desc")}
                    value={cfg.sync_notify_mode || "failure_only"}
                    options={[
                        { value: "off", label: t("sys_sync_notify_off") },
                        {
                            value: "failure_only",
                            label: t("sys_sync_notify_failure_only"),
                        },
                        { value: "all", label: t("sys_sync_notify_all") },
                    ]}
                    onChange={(v) => void update("gui", "sync_notify_mode", v)}
                />
                <ToggleRow
                    label={t("sys_local_playback_history")}
                    desc={t("sys_local_playback_history_desc")}
                    checked={cfg.local_playback_history}
                    onChange={(v) => update("gui", "local_playback_history", v)}
                />
            </div>

            {/* Local service */}
            <div className="settings-group-title">{t("sys_service")}</div>
            <div className="settings-group">
                <NumberRow
                    label={t("sys_listen_port")}
                    desc={t("sys_listen_port_desc")}
                    value={cfg.listen_port}
                    min={LISTEN_PORT_MIN}
                    max={LISTEN_PORT_MAX}
                    onCommit={(v) => update("server", "listen_port", v)}
                    onClamp={() => addToast(t("sys_listen_port_invalid"), true)}
                />
            </div>

            {/* Update */}
            <div className="settings-group-title">{t("cfg_update_title")}</div>
            <div className="settings-group">
                <ToggleRow
                    label={t("cfg_update_auto")}
                    desc={t("cfg_update_auto_desc")}
                    checked={cfg.check_update}
                    onChange={(v) => update("gui", "check_update", v)}
                />
                <SegmentedRow
                    label={t("cfg_update_channel")}
                    desc={t("cfg_update_channel_desc")}
                    value={cfg.update_channel || "stable"}
                    options={[
                        { value: "stable", label: t("cfg_update_channel_stable") },
                        { value: "nightly", label: t("cfg_update_channel_nightly") },
                    ]}
                    onChange={(v) => {
                        // A check in flight describes the old
                        // channel; its verdict must not land as
                        // the new channel's. Invalidating also
                        // strands its `finally`, so clear the
                        // checking state here.
                        checkUpdateSeqRef.current.invalidate();
                        setChecking(false);
                        setUpdateResult(null);
                        void update("gui", "update_channel", v);
                    }}
                />
                <ButtonRow
                    label={t("cfg_update_check")}
                    desc={t("cfg_update_check_desc")}
                    button={checking ? t("cfg_update_checking") : t("cfg_update_check")}
                    onClick={() => void doCheckUpdate()}
                    disabled={checking}
                />
                {downloadingUpdate ? (
                    <div className="update-result-row update-result-progress">
                        <span className="update-progress-label">
                            {(() => {
                                const phase = updateProgress?.phase ?? "download";
                                const pct = progressPercent(updateProgress);
                                const label =
                                    phase === "install"
                                        ? t("ov_update_installing")
                                        : phase === "extract"
                                          ? t("ov_update_extracting")
                                          : t("ov_update_downloading");
                                return pct !== null && phase !== "install"
                                    ? `${label} ${pct}%`
                                    : label;
                            })()}
                        </span>
                        <div
                            className={`update-progress-track${
                                progressPercent(updateProgress) === null
                                    ? " indeterminate"
                                    : ""
                            }`}
                        >
                            <div
                                className="update-progress-fill"
                                style={
                                    progressPercent(updateProgress) !== null
                                        ? {
                                              width: `${progressPercent(updateProgress)}%`,
                                          }
                                        : undefined
                                }
                            />
                        </div>
                    </div>
                ) : updateResult ? (
                    <div className="update-result-row">
                        <div className="update-result-info">
                            <span className="update-result-label">
                                {t("cfg_update_current_ver")}
                            </span>
                            <span
                                className={
                                    !updateResult.has_update &&
                                    updateResult.channel !== "nightly" &&
                                    updateResult.current !== updateResult.latest
                                        ? "update-result-ver update-result-ver-ahead"
                                        : "update-result-ver"
                                }
                            >
                                {updateResult.current}
                            </span>
                            <span className="update-result-label">
                                {t("cfg_update_latest_ver")}
                            </span>
                            <span
                                className={
                                    updateResult.has_update
                                        ? "update-result-ver update-result-ver-new"
                                        : "update-result-ver"
                                }
                            >
                                {updateResult.latest}
                            </span>
                        </div>
                        <div className="update-result-actions">
                            {updateResult.has_update && (
                                <button
                                    className="update-result-install"
                                    disabled={updateGateBusy}
                                    onClick={() => void doInstallUpdate()}
                                >
                                    {t("cfg_update_install")}
                                </button>
                            )}
                            <button
                                className="update-result-close"
                                data-tip={t("close_label")}
                                aria-label={t("close_label")}
                                onClick={() => setUpdateResult(null)}
                            >
                                ×
                            </button>
                        </div>
                    </div>
                ) : null}
            </div>

            {/* Logs */}
            <div className="settings-group-title">{t("sys_logs_title")}</div>
            <div className="settings-group">
                <SelectRow
                    label={t("sys_log_level")}
                    desc={t("sys_log_level_desc")}
                    value={cfg.log_level}
                    options={LOG_LEVELS}
                    onChange={(v) => update("dev", "log_level", v)}
                />
                <NumberRow
                    label={t("sys_log_max_size")}
                    desc={t("sys_log_max_size_desc")}
                    value={cfg.log_max_size_mb}
                    min={LOG_MAX_SIZE_MIN}
                    max={LOG_MAX_SIZE_MAX}
                    unit="MB"
                    onCommit={(v) => update("dev", "log_max_size_mb", v)}
                    onClamp={(bound) =>
                        addToast(
                            bound === "max"
                                ? t("sys_log_max_size_capped")
                                : t("sys_log_max_size_floored"),
                        )
                    }
                />
                <NumberRow
                    label={t("sys_log_max_files")}
                    desc={t("sys_log_max_files_desc")}
                    value={cfg.log_max_files}
                    min={1}
                    max={LOG_MAX_FILES_MAX}
                    unit={(count) => t("unit_files", { count })}
                    onCommit={(v) => update("dev", "log_max_files", v)}
                    onClamp={(bound) => {
                        if (bound === "max") addToast(t("sys_log_max_files_capped"));
                    }}
                />
                <ToggleRow
                    label={t("sys_log_mask")}
                    desc={t("sys_log_mask_desc")}
                    checked={cfg.mix_log}
                    onChange={(v) => update("dev", "mix_log", v)}
                />
            </div>

            {/* Privacy */}
            <div className="settings-group-title">{t("sys_privacy")}</div>
            <div className="settings-group">
                <ToggleRow
                    label={t("sys_no_progress")}
                    desc={t("sys_no_progress_desc")}
                    checked={cfg.disable_progress_report}
                    onChange={(v) => update("dev", "disable_progress_report", v)}
                />
            </div>

            {/* Cache */}
            <div className="settings-group-title">{t("sys_cache")}</div>
            <div className="settings-group">
                <div className="row">
                    <div className="row-label">
                        <div>{t("sys_cache_size")}</div>
                        <div className="row-desc">{t("sys_cache_size_desc")}</div>
                    </div>
                    <div className="row-control">
                        <span className="cache-size">
                            {cacheSize === null ? "—" : formatBytes(cacheSize)}
                        </span>
                    </div>
                </div>
                <ButtonRow
                    label={t("sys_cache_clear")}
                    desc={t("sys_cache_clear_desc")}
                    button={t("sys_cache_clear")}
                    danger
                    onClick={() => setConfirmClear(true)}
                />
            </div>

            {/* General — kept last in the System tab. */}
            <div className="settings-group-title">{t("sys_general")}</div>
            <div className="settings-group">
                <ButtonRow
                    label={t("sys_about")}
                    desc={t("sys_about_desc")}
                    button={t("ov_view")}
                    onClick={onAbout}
                />
            </div>

            {confirmClear && (
                <ConfirmModal
                    title={t("cache_confirm_title")}
                    message={t("cache_confirm_message")}
                    confirmLabel={t("cache_confirm_ok")}
                    cancelLabel={t("cache_confirm_cancel")}
                    danger
                    onConfirm={() => void doClearCache()}
                    onCancel={() => setConfirmClear(false)}
                />
            )}
        </>
    );
}

// ── Bangumi ────────────────────────────────────────────────────────────────────

// Refresh (↻) glyph for the sync tab headers; spins via the `.spin` class.
function IconRefresh({ spinning }: { spinning?: boolean }) {
    // Single circular-arrow glyph (centered in its 1024 viewBox); the `.spin`
    // class rotates it about its own center.
    return (
        <svg
            className={spinning ? "spin" : ""}
            viewBox="0 0 1024 1024"
            fill="currentColor"
            width="16"
            height="16"
        >
            <path d="M512 176a336 336 0 1 0 237.568 573.568 48 48 0 0 1 67.904 67.904 432 432 0 1 1 0-610.944c8.512 8.512 19.2 19.712 30.528 31.872V170.688a48 48 0 0 1 96 0v192a48 48 0 0 1-48 48h-192a48 48 0 0 1 0-96h83.84a1558.016 1558.016 0 0 0-38.272-40.32A334.784 334.784 0 0 0 512 176z" />
        </svg>
    );
}

/// Shared header + auth actions for the Bangumi / Trakt sync tabs.
///
/// `refreshCmd` / `testCmd` are the backend command names; the title carries a
/// refresh button that (a) demands a running service, (b) confirms, then
/// (c) spins while the refresh resolves. A separate "test" action probes
/// whether authorization currently works.
function useSyncAuth(
    refreshCmd: string,
    testCmd: string,
    addToast: (msg: string, err?: boolean) => void,
    t: ReturnType<typeof useI18n>,
    isComplete: boolean,
    gate: SharedGate,
) {
    const [busyLocal, setBusy] = useState(false);
    const [testingLocal, setTesting] = useState(false);
    const [confirmRefresh, setConfirmRefresh] = useState(false);
    const gateOwner = useConfigGateOwner();
    // Rendered twin of the module-level auth gate: a flow started
    // by a previous mount (navigation roundtrip) still disables
    // this mount's buttons, and restore/reset refuse behind it
    // via acquire-all.
    const gateBusy = useSharedGateBusy(gate);
    const busy = busyLocal || gateBusy;
    const testing = testingLocal || gateBusy;
    // Acquire synchronously before the invoke; refuses while a
    // restore/reset holds the config file (the auth write would
    // land on the file being replaced), while any scalar patch
    // is still shared-holding it (the probe reads the stored
    // token/username, so a credential commit still in flight —
    // including a previous mount's, whose pending promise this
    // mount cannot await — would make the verdict describe the
    // pre-commit values), or another flow holds this gate.
    // Returns the gate generation acquired, or null on refusal:
    // releases are generation-checked so a late finally cannot
    // free a later flow's hold on the same gate.
    const tryAcquireAuthGate = (): number | null =>
        !isSharedGateOccupied(configFileGate) &&
        tryAcquireSharedGate(gate, { owner: gateOwner })
            ? gate.generation
            : null;

    const onRefreshClick = async () => {
        try {
            const status = await invoke<{ running: boolean }>("get_server_status");
            if (!status.running) {
                addToast(t("sync_start_service_first"), true);
                return;
            }
            setConfirmRefresh(true);
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        }
    };

    const doRefresh = async () => {
        setConfirmRefresh(false);
        const generation = tryAcquireAuthGate();
        if (generation === null) {
            addToast(t("cfg_write_in_progress"), true);
            return;
        }
        setBusy(true);
        try {
            // Verify/open only — no token lands after this
            // invoke returns (see the gate registry comment), so
            // releasing here does not reopen a restore race: the
            // pasted token commits through scalar update().
            const result = await invoke<string>(refreshCmd);
            addToast(
                result === "AUTH_OPENED"
                    ? t("sync_authorize_opened")
                    : t("sync_auth_valid"),
            );
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        } finally {
            releaseSharedGateIfGeneration(gate, generation);
            setBusy(false);
        }
    };

    const doTest = async (completeOverride?: boolean) => {
        // Incomplete config: point the user at the missing fields before any
        // network round-trip. The override carries completeness
        // recomputed after awaiting credential commits that were
        // still in flight at click time (see BangumiSection):
        // this closure's `isComplete` predates their landing.
        if (!(completeOverride ?? isComplete)) {
            addToast(t("sync_incomplete"), true);
            return;
        }
        // The probe reads the stored token, so it takes the
        // same gate as the refresh flow: a token edit or restore
        // mid-probe would make its verdict describe a token that
        // is no longer stored.
        const generation = tryAcquireAuthGate();
        if (generation === null) {
            addToast(t("cfg_write_in_progress"), true);
            return;
        }
        setTesting(true);
        try {
            const ok = await invoke<boolean>(testCmd);
            // A complete config that still fails is either wrong or unauthorized;
            // steer the user to the refresh-authorization button.
            addToast(ok ? t("sync_test_ok") : t("sync_test_fail"), !ok);
        } catch (e) {
            const msg = String(e);
            if (msg.includes("NOT_CONFIGURED")) {
                addToast(t("sync_incomplete"), true);
            } else {
                addToast(mapBackendError(e, t), true);
            }
        } finally {
            releaseSharedGateIfGeneration(gate, generation);
            setTesting(false);
        }
    };

    return {
        busy,
        testing,
        confirmRefresh,
        setConfirmRefresh,
        onRefreshClick,
        doRefresh,
        doTest,
    };
}

/** Eye / eye-with-slash glyph for the masked token field. */
function EyeIcon({ open }: { open: boolean }) {
    return (
        <svg
            viewBox="0 0 16 16"
            width="14"
            height="14"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.3"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
            focusable="false"
        >
            <path d="M1.5 8s2.4-4 6.5-4 6.5 4 6.5 4-2.4 4-6.5 4S1.5 8 1.5 8z" />
            <circle cx="8" cy="8" r="1.8" />
            {open && <path d="M2.5 13.5l11-11" />}
        </svg>
    );
}

/**
 * Access Token row: password-masked mono input with an inline reveal toggle,
 * the compact `测试` authorization probe right beside it, and the refresh-auth
 * icon button that keeps the browser authorization flow one click away.
 */
function BangumiTokenRow({
    label,
    desc,
    value,
    placeholder,
    testing,
    busy,
    onCommit,
    onTest,
    onRefresh,
}: {
    label: string;
    desc?: ReactNode;
    value: string;
    placeholder?: string;
    testing: boolean;
    busy: boolean;
    onCommit: (v: string) => void;
    onTest: () => void;
    onRefresh: () => void;
}) {
    const t = useI18n();
    const [local, setLocal] = useState(value);
    const [prevValue, setPrevValue] = useState(value);
    const [reveal, setReveal] = useState(false);
    if (prevValue !== value) {
        setPrevValue(value);
        setLocal(value);
    }
    return (
        <div className="row">
            <div className="row-label">
                <div>{label}</div>
                {desc && <div className="row-desc">{desc}</div>}
            </div>
            <div className="row-control token-control">
                <div className="token-field">
                    <input
                        className="input code token-input"
                        type={reveal ? "text" : "password"}
                        disabled={busy || testing}
                        value={local}
                        placeholder={placeholder ?? ""}
                        autoComplete="off"
                        spellCheck={false}
                        onChange={(e) => setLocal(e.target.value)}
                        onBlur={() => {
                            if (local !== value) onCommit(local);
                        }}
                        onKeyDown={(e) => {
                            // IME composing: Enter/Escape belong to the IME.
                            if (isImeComposing(e)) return;
                            if (e.key === "Enter") (e.target as HTMLInputElement).blur();
                        }}
                    />
                    <button
                        type="button"
                        className="token-reveal"
                        disabled={busy || testing}
                        data-tip={t(reveal ? "field_hide" : "field_show")}
                        aria-label={t(reveal ? "field_hide" : "field_show")}
                        aria-pressed={reveal}
                        onClick={() => setReveal((v) => !v)}
                    >
                        <EyeIcon open={reveal} />
                    </button>
                </div>
                <button type="button" className="btn" disabled={testing} onClick={onTest}>
                    {testing ? t("sync_testing") : t("bgm_test_short")}
                </button>
                <span className="tip-wrap" data-tip={t("sync_refresh")}>
                    <button
                        type="button"
                        className="btn btn-icon"
                        aria-label={t("sync_refresh")}
                        disabled={busy}
                        onClick={onRefresh}
                    >
                        <IconRefresh spinning={busy} />
                    </button>
                </span>
            </div>
        </div>
    );
}

// ── Grouped Bangumi subject map ────────────────────────────────────────────────

interface GroupEntry {
    name: string;
    mappings: string[];
}

interface MapDragItem {
    group: string;
    idx: number;
    // Entry text identity: the source index is re-resolved from
    // this at drop time, so a list change mid-drag cannot make
    // the drop move whatever now sits at the stale index.
    entry: string;
    // The drag's owner: only this pointer may steer or end it (a
    // second touch, or a pen/mouse pair — isPrimary is per pointer
    // type, so it alone cannot exclude those).
    pointerId: number;
    startX: number;
    startY: number;
    el: HTMLElement;
}

function mapTargetAtPoint(x: number, y: number): { group: string; idx: number } | null {
    const el = document.elementFromPoint(x, y);
    if (!el) return null;
    const itemEl = el.closest<HTMLElement>("[data-map-group]");
    if (itemEl?.dataset.mapGroup != null && itemEl.dataset.mapIdx != null) {
        return { group: itemEl.dataset.mapGroup, idx: Number(itemEl.dataset.mapIdx) };
    }
    const groupEl = el.closest<HTMLElement>("[data-group-drop]");
    if (groupEl?.dataset.groupDrop) {
        return {
            group: groupEl.dataset.groupDrop,
            idx: Number(groupEl.dataset.groupCount ?? "0"),
        };
    }
    return null;
}

// parseMappingEntry / fmtMappingEntry live in subjectMapLogic.ts
// (percent-escaped group names, unit-tested there).

/** Build ordered `GroupEntry[]` from the flat stored array. `#` is always first. */
function parseGroups(items: string[]): GroupEntry[] {
    const map = new Map<string, string[]>();
    const order: string[] = [];
    for (const raw of items) {
        const { group, mapping } = parseMappingEntry(raw);
        if (!map.has(group)) {
            map.set(group, []);
            order.push(group);
        }
        map.get(group)!.push(mapping);
    }
    const result: GroupEntry[] = [];
    if (map.has("#")) result.push({ name: "#", mappings: map.get("#")! });
    for (const name of order) {
        if (name !== "#") result.push({ name, mappings: map.get(name)! });
    }
    return result;
}

/**
 * Per-group add-row — owns its own input/error state. The mutation
 * gate itself is module-level (see `subjectMapMutationGate`),
 * shared by every group's row and every other whole-table writer
 * (drag commit, delete, import), because each persists a whole
 * list built from the rendered snapshot: concurrent writers race
 * last-writer-wins and the later write swallows the earlier edit.
 */
function GroupAddRow({
    allExisting,
    onAdd,
    checkDisabled,
    tryStartAdd,
    finishAdd,
    pendingJump,
    onConsumeJump,
}: {
    allExisting: string[];
    // Returns the write's settlement so the gate stays closed until
    // it lands; `false` means the write failed (already toasted by
    // the caller) and the input is retained for a retry.
    onAdd: (canonical: string) => void | boolean | Promise<void | boolean>;
    // A mutation is in flight (or a drag is live): the check button
    // is disabled, while typing the next entry stays possible.
    checkDisabled: boolean;
    tryStartAdd: () => boolean;
    finishAdd: () => void;
    pendingJump?: MappingJumpIntent | null;
    onConsumeJump?: (seq: number) => void;
}) {
    const t = useI18n();
    const [input, setInput] = useState(() => pendingJump?.prefill ?? "");
    const [error, setError] = useState<string | null>(null);
    const [lastJumpSeq, setLastJumpSeq] = useState<number | null>(
        () => pendingJump?.seq ?? null,
    );
    const inputRef = useRef<HTMLInputElement | null>(null);

    if (pendingJump && pendingJump.seq !== lastJumpSeq) {
        setLastJumpSeq(pendingJump.seq);
        if (pendingJump.prefill) {
            setInput(pendingJump.prefill);
            setError(null);
        }
    }

    useEffect(() => {
        if (!pendingJump) return;
        const { seq, prefill } = pendingJump;
        const rafId = requestAnimationFrame(() => {
            const el = inputRef.current;
            if (el) {
                el.focus({ preventScroll: true });
                const len = prefill ? prefill.length : el.value.length;
                el.setSelectionRange(len, len);
            }
            onConsumeJump?.(seq);
        });
        return () => cancelAnimationFrame(rafId);
    }, [pendingJump, onConsumeJump]);

    const handleAdd = async () => {
        const submitted = input;
        const line = submitted.trim();
        if (!line) {
            setError(t("map_err_empty"));
            return;
        }
        // Acquired synchronously, before any await, so a same-tick
        // second Enter (or Enter + click, another group's row, or
        // an add racing a delete/import/drag commit) cannot start a
        // concurrent validation/write pair. The refused submit
        // retains its input untouched; it can be retried once the
        // in-flight mutation settles, by which time it validates
        // and writes against the fresh snapshot.
        if (!tryStartAdd()) return;
        setError(null);
        try {
            const canonical = await invoke<string>("validate_bangumi_mapping", {
                line,
                existing: allExisting,
            });
            // Held through the write, like TagListRow's gate: the
            // config snapshot only refreshes once the write settles,
            // so releasing after validation would still let the next
            // mutation build (and persist) a list without this
            // mapping.
            const written = await onAdd(canonical);
            if (written !== false) {
                // Clear only what was submitted: text typed (or a
                // jump prefill landed) while this add was in flight
                // is the next entry, not this one's to erase.
                setInput((prev) => (prev === submitted ? "" : prev));
            }
        } catch (code) {
            const key = (typeof code === "string" ? code : "map_err_format") as I18nKey;
            setError(t(key));
        } finally {
            // Runs even if this row unmounted mid-add (group
            // collapsed, section navigated away): the gate is
            // module-level, so it must not stay closed for whoever
            // renders the map next.
            finishAdd();
        }
    };

    return (
        <>
            <div className="map-add" style={{ marginTop: 4 }}>
                <input
                    ref={inputRef}
                    className="input code"
                    value={input}
                    placeholder={t("map_placeholder")}
                    onChange={(e) => {
                        setInput(e.target.value);
                        if (error) setError(null);
                    }}
                    onKeyDown={(e) => {
                        // IME composing: Enter/Escape belong to the IME.
                        if (isImeComposing(e)) return;
                        if (e.key === "Enter") void handleAdd();
                    }}
                />
                <button
                    className="btn btn-primary map-check"
                    disabled={checkDisabled}
                    onClick={() => void handleAdd()}
                >
                    {t("map_check")}
                </button>
            </div>
            {error && <div className="map-error">{error}</div>}
        </>
    );
}

/**
 * Grouped, reorderable list of provider→Bangumi subject mappings.
 * Writers serialize on the module-level `subjectMapMutationGate`
 * (see the registry at the top of this file): an add
 * validation/write or seconds-long URL import outlives navigation
 * away and back, and the remounted map keeps every writer
 * disabled until the earlier write — and, if it belonged to a
 * previous Settings mount, the snapshot reload — settles.
 */
function GroupedSubjectMap({
    label,
    desc,
    items,
    onUpdate,
    addToast,
    pendingMappingJump,
    onConsumeMappingJump,
}: {
    label: string;
    desc?: string;
    items: string[];
    // Returns the write's settlement (`false` on failure) so the
    // mutation gate can stay closed until the snapshot includes it.
    onUpdate: (newItems: string[]) => void | boolean | Promise<void | boolean>;
    addToast: (msg: string, err?: boolean) => void;
    pendingMappingJump?: MappingJumpIntent | null;
    onConsumeMappingJump?: (seq: number) => void;
}) {
    const t = useI18n();
    const containerRef = useRef<HTMLDivElement | null>(null);
    const groups = useMemo(() => parseGroups(items), [items]);

    // Extra groups created by the user but not yet containing any mappings.
    const [extraGroups, setExtraGroups] = useState<string[]>([]);
    const [showNewGroup, setShowNewGroup] = useState(false);
    const [newGroupInput, setNewGroupInput] = useState("");
    const [preferImported, setPreferImported] = useState(false);
    const [importBusy, setImportBusy] = useState(false);
    const [showUrlInput, setShowUrlInput] = useState(false);
    const [urlInput, setUrlInput] = useState("");
    const [urlBusy, setUrlBusy] = useState(false);
    const [expandedGroups, setExpandedGroups] = useState<Set<string>>(() =>
        pendingMappingJump ? new Set(["#"]) : new Set(),
    );
    const [lastJumpSeq, setLastJumpSeq] = useState<number | null>(
        () => pendingMappingJump?.seq ?? null,
    );

    if (pendingMappingJump && pendingMappingJump.seq !== lastJumpSeq) {
        setLastJumpSeq(pendingMappingJump.seq);
        if (!expandedGroups.has("#")) {
            const next = new Set(expandedGroups);
            next.add("#");
            setExpandedGroups(next);
        }
    }

    useEffect(() => {
        if (!pendingMappingJump) return;
        containerRef.current?.scrollIntoView({
            behavior: "smooth",
            block: "center",
        });
    }, [pendingMappingJump]);
    const [deleteGroupTarget, setDeleteGroupTarget] = useState<string | null>(null);
    const [deleteItemTarget, setDeleteItemTarget] = useState<{
        groupName: string;
        // Entry identity, not index: the list can change under
        // the open confirm modal, and confirming must delete the
        // entry the modal named, not its new neighbour.
        entry: string;
    } | null>(null);

    // Briefly tracks which item was just copied (key = "group-idx").
    const [copiedKey, setCopiedKey] = useState<string | null>(null);

    // Drag-to-reorder state (within-group and cross-group).
    const [dragItem, setDragItem] = useState<MapDragItem | null>(null);
    const [overTarget, setOverTarget] = useState<{ group: string; idx: number } | null>(
        null,
    );
    const [dragDelta, setDragDelta] = useState({ x: 0, y: 0 });
    const mapDragRef = useRef<MapDragItem | null>(null);

    // Shared mutation gate for every whole-table writer — add,
    // drag commit, delete, file/URL import — and for export, with
    // `mutationBusy` as its rendered twin (disables every
    // writer's affordance; export included, so a remount mid-
    // export cannot start a mutation that mixes two table states
    // into the exported file). The gate object is the synchronous
    // authority: a same-tick second attempt must not start before
    // the disabled state renders, and a writer started by a
    // previous mount (before a navigation roundtrip) still blocks
    // this mount's writers, through its settle reload. Writers
    // and drags also exclude each other, since both persist a
    // whole list built from the rendered snapshot. A restore/
    // reset holds this gate too; `configFileGate` is checked as
    // well so the refusal is explicit even if that ever changes.
    const gateOwner = useConfigGateOwner();
    const mutationBusy = useSharedGateBusy(subjectMapMutationGate);
    const tryStartMutation = useCallback(
        (kind: MappingMutationKind) =>
            !isSharedGateBlocked(configFileGate) &&
            tryStartMappingMutation(
                subjectMapMutationGate,
                kind,
                mapDragRef.current !== null,
                { owner: gateOwner },
            ),
        [gateOwner],
    );
    const finishMutation = useCallback(() => {
        finishMappingMutation(subjectMapMutationGate);
    }, []);
    // Hold an already-acquired gate until a write settles; a
    // synchronous write releases it in the same tick.
    const holdMutationUntilSettled = useCallback(
        (written: void | boolean | Promise<void | boolean>) => {
            if (written instanceof Promise) {
                void written.then(finishMutation, finishMutation);
            } else {
                finishMutation();
            }
        },
        [finishMutation],
    );
    // Every writer affordance is disabled while a mutation is in
    // flight or a drag is live; the gate remains the authority for
    // same-tick / keyboard / second-pointer attempts that a
    // disabled state cannot reach.
    const writersDisabled = mutationBusy || dragItem !== null;

    // All group names to render — `#` always first.
    const allGroupNames = useMemo(() => {
        const inGroups = new Set(groups.map((g) => g.name));
        const result = ["#"];
        for (const g of groups) {
            if (g.name !== "#") result.push(g.name);
        }
        for (const name of extraGroups) {
            if (!inGroups.has(name)) result.push(name);
        }
        return result;
    }, [groups, extraGroups]);

    const getGroupMappings = (name: string) =>
        groups.find((g) => g.name === name)?.mappings ?? [];

    const save = useCallback(
        (newGroups: GroupEntry[]) => {
            const flat = newGroups.flatMap(({ name, mappings }) =>
                mappings.map((m) => fmtMappingEntry(name, m)),
            );
            return onUpdate(flat);
        },
        [onUpdate],
    );

    const handleRemove = (groupName: string, entry: string) => {
        setDeleteItemTarget({ groupName, entry });
    };

    const handleCopy = (text: string, key: string) => {
        void navigator.clipboard.writeText(text).then(() => {
            setCopiedKey(key);
            setTimeout(() => setCopiedKey((k) => (k === key ? null : k)), 1500);
        });
    };

    const doRemoveItem = () => {
        if (!deleteItemTarget) return;
        // Whole-table writer like the rest: if an add/import/drag
        // commit is in flight, this delete's snapshot predates it
        // and landing last would swallow that edit (or be
        // resurrected by it). Refusing keeps the confirmation open
        // as the feedback — it can be confirmed again once the
        // in-flight mutation settles, against the fresh snapshot
        // (the message re-derives the entry from current groups).
        const { groupName, entry } = deleteItemTarget;
        const cur = getGroupMappings(groupName);
        const idx = mappingEntryIndex(cur, entry);
        if (idx < 0) {
            // Already gone (list changed under the modal): close
            // without touching whatever replaced it.
            setDeleteItemTarget(null);
            return;
        }
        if (!tryStartMutation("delete")) return;
        setDeleteItemTarget(null);
        const next = cur.filter((_, i) => i !== idx);
        const newGroups = groups
            .map((g) => (g.name === groupName ? { ...g, mappings: next } : g))
            .filter((g) => g.mappings.length > 0);
        holdMutationUntilSettled(save(newGroups));
        if (groupName !== "#" && next.length === 0) {
            setExtraGroups((prev) =>
                prev.includes(groupName) ? prev : [...prev, groupName],
            );
        }
    };

    // Drag start: record source group + index. Primary button of a
    // primary pointer only, as with the tag/curtain drags: a
    // right-click or a non-primary touch must not start a reorder,
    // a second pointer must not steal a live drag, and no drag may
    // start while a mutation write is in flight (its commit would
    // be built from the pre-mutation snapshot). A fresh primary press
    // reusing the live drag's pointerId proves that drag is a
    // zombie whose pointerup was missed, so it is replaced rather
    // than blocking this press. `.map-item` carries
    // `touch-action: none`, so touch/pen drags are not claimed as
    // scrolling (which would fire pointercancel mid-drag).
    const startMapDrag = (
        e: React.PointerEvent,
        group: string,
        idx: number,
        entry: string,
    ) => {
        if (
            (e.target as HTMLElement).closest(".map-item-remove") ||
            (e.target as HTMLElement).closest(".map-item-copy")
        )
            return;
        if (
            !canStartMappingDrag({
                activePointerId: mapDragRef.current?.pointerId ?? null,
                pointerId: e.pointerId,
                isPrimary: e.isPrimary,
                button: e.button,
                mutationBusy:
                    isSharedGateBlocked(subjectMapMutationGate) ||
                    isSharedGateBlocked(configFileGate),
            })
        )
            return;
        e.preventDefault();
        const item: MapDragItem = {
            group,
            idx,
            entry,
            pointerId: e.pointerId,
            startX: e.clientX,
            startY: e.clientY,
            el: e.currentTarget as HTMLElement,
        };
        mapDragRef.current = item;
        setDragItem(item);
        setOverTarget({ group, idx });
        setDragDelta({ x: 0, y: 0 });
    };

    // Window-level pointer listeners: active only while dragging.
    useEffect(() => {
        if (!dragItem) return;
        // Abandon the drag without committing: pointercancel, window
        // blur (Alt-Tab release never delivers pointerup), or a move
        // proving the button was released outside the window. This
        // drag takes no pointer capture, so a zombie left behind
        // would steer on hover and block adds.
        const cancelDrag = () => {
            mapDragRef.current = null;
            setDragItem(null);
            setOverTarget(null);
            setDragDelta({ x: 0, y: 0 });
        };
        const onMove = (e: PointerEvent) => {
            const d = mapDragRef.current;
            // Only the owning pointer steers — or, with its primary
            // button already released, cancels — the drag. Another
            // pointer's move must do neither.
            const action = mappingDragMoveAction({
                activePointerId: d?.pointerId,
                pointerId: e.pointerId,
                buttons: e.buttons,
            });
            if (action === "cancel") {
                cancelDrag();
                return;
            }
            if (action !== "track" || !d) return;
            setDragDelta({ x: e.clientX - d.startX, y: e.clientY - d.startY });
            setOverTarget(mapTargetAtPoint(e.clientX, e.clientY));
        };
        const onUp = (e: PointerEvent) => {
            const d = mapDragRef.current;
            if (!d) {
                cancelDrag();
                return;
            }
            // Owner's primary-button release only: another pointer's
            // up, or a secondary button's release on the same mouse
            // pointerId, must not drop the mapping.
            if (
                !isMappingDragRelease({
                    activePointerId: d.pointerId,
                    pointerId: e.pointerId,
                    button: e.button,
                })
            )
                return;
            const target = mapTargetAtPoint(e.clientX, e.clientY);
            // Compute the drop's whole table first; nothing is
            // written (or rendered as moved) until the mutation
            // gate is held below.
            let nextGroups: GroupEntry[] | null = null;
            let applyExtraGroups: (() => void) | null = null;
            if (target) {
                const srcMappings =
                    groups.find((g) => g.name === d.group)?.mappings ?? [];
                // Re-resolve the source by entry identity: the
                // list may have changed mid-drag, and the stale
                // index would move a different mapping. Gone
                // entry abandons the drop.
                const srcIdx = mappingEntryIndex(srcMappings, d.entry);
                if (srcIdx < 0) {
                    cancelDrag();
                    return;
                }
                if (target.group === d.group && target.idx !== srcIdx) {
                    // Reorder within the same group.
                    const next = [...srcMappings];
                    const [moved] = next.splice(srcIdx, 1);
                    next.splice(target.idx, 0, moved);
                    nextGroups = groups.map((g) =>
                        g.name === d.group ? { ...g, mappings: next } : g,
                    );
                } else if (target.group !== d.group) {
                    // Cross-group move.
                    const dstMappings =
                        groups.find((g) => g.name === target.group)?.mappings ?? [];
                    const movedItem = srcMappings[srcIdx];
                    const newSrc = srcMappings.filter((_, i) => i !== srcIdx);
                    const newDst = [...dstMappings];
                    newDst.splice(Math.min(target.idx, newDst.length), 0, movedItem);

                    let newGroups = groups
                        .map((g) => {
                            if (g.name === d.group) return { ...g, mappings: newSrc };
                            if (g.name === target.group)
                                return { ...g, mappings: newDst };
                            return g;
                        })
                        .filter((g) => g.mappings.length > 0);

                    // Target was an empty extra-group: append it to the saved list.
                    if (
                        !groups.some((g) => g.name === target.group) &&
                        newDst.length > 0
                    ) {
                        newGroups = [
                            ...newGroups,
                            { name: target.group, mappings: newDst },
                        ];
                    }

                    const emptiedGroup =
                        d.group !== "#" && newSrc.length === 0 ? d.group : null;
                    const filledGroup = target.group;
                    applyExtraGroups = () => {
                        if (emptiedGroup) {
                            setExtraGroups((prev) =>
                                prev.includes(emptiedGroup)
                                    ? prev
                                    : [...prev, emptiedGroup],
                            );
                        }
                        setExtraGroups((prev) => prev.filter((n) => n !== filledGroup));
                    };
                    nextGroups = newGroups;
                }
            }
            cancelDrag();
            // Acquire before saving, like TagListRow's
            // reorder-commit, and hold until the drop's write
            // settles: the snapshot only includes the new order
            // once it lands, so an add, delete, import (or another
            // drag) starting in between would persist a list built
            // without it. Saving first and acquiring after would
            // leave the write ungated whenever the gate turned out
            // busy at drop time (e.g. a restore started by keyboard
            // mid-drag), landing the stale table on the restored
            // file; a refused acquire here abandons the drop
            // unwritten instead.
            if (nextGroups !== null && tryStartMutation("drag-commit")) {
                applyExtraGroups?.();
                holdMutationUntilSettled(save(nextGroups));
            }
        };
        // pointercancel (browser claimed the gesture, pen left
        // range, …) abandons the drag like blur — it is not a drop,
        // so it must never commit the hovered order.
        const onCancel = (e: PointerEvent) => {
            if (isMappingDragPointer(mapDragRef.current?.pointerId, e.pointerId)) {
                cancelDrag();
            }
        };
        window.addEventListener("pointermove", onMove);
        window.addEventListener("pointerup", onUp);
        window.addEventListener("pointercancel", onCancel);
        window.addEventListener("blur", cancelDrag);
        return () => {
            window.removeEventListener("pointermove", onMove);
            window.removeEventListener("pointerup", onUp);
            window.removeEventListener("pointercancel", onCancel);
            window.removeEventListener("blur", cancelDrag);
        };
    }, [dragItem, groups, save, tryStartMutation, holdMutationUntilSettled]);

    const handleAddToGroup = (groupName: string, canonical: string) => {
        const existingGroup = groups.find((g) => g.name === groupName);
        let newGroups: GroupEntry[];
        if (existingGroup) {
            newGroups = groups.map((g) =>
                g.name === groupName ? { ...g, mappings: [...g.mappings, canonical] } : g,
            );
        } else {
            // Brand-new group: append at end (parseGroups will keep # first).
            newGroups = [...groups, { name: groupName, mappings: [canonical] }];
            setExtraGroups((prev) => prev.filter((n) => n !== groupName));
        }
        return save(newGroups);
    };

    const handleDeleteGroup = (groupName: string) => {
        const mappings = getGroupMappings(groupName);
        if (mappings.length === 0) {
            setExtraGroups((prev) => prev.filter((n) => n !== groupName));
        } else {
            setDeleteGroupTarget(groupName);
        }
    };

    const doDeleteGroup = () => {
        const name = deleteGroupTarget;
        if (!name) return;
        // Gated like doRemoveItem: a refused delete keeps its
        // confirmation open for a retry after the in-flight
        // mutation settles, instead of swallowing that edit.
        if (!tryStartMutation("delete")) return;
        setDeleteGroupTarget(null);
        holdMutationUntilSettled(save(groups.filter((g) => g.name !== name)));
    };

    const handleCreateGroup = () => {
        const name = newGroupInput.trim();
        setNewGroupInput("");
        setShowNewGroup(false);
        if (!name || name === "#") return;
        if (groups.some((g) => g.name === name) || extraGroups.includes(name)) return;
        setExtraGroups((prev) => [...prev, name]);
    };

    const handleExport = async () => {
        // Export reads the table as it stands, so it takes the
        // same module-level gate as every writer: starting one
        // while a mutation is in flight would silently export the
        // pre-write table, and a mutation starting mid-export —
        // from a remount that never saw the export begin, when the
        // busy state was component-local — would mix two table
        // states into the file. The button is disabled while the
        // gate is held; this is the authority for attempts a
        // disabled state cannot reach.
        if (!tryStartMutation("export")) return;
        try {
            const ok = await invoke<boolean>("export_bangumi_map");
            if (ok) addToast(t("map_export_done"));
        } catch (e) {
            addToast(String(e), true);
        } finally {
            finishMutation();
        }
    };

    // Imports are whole-table writers: the backend merges into the
    // table as it stands when the import starts, so the mutation
    // gate is taken before the file dialog / network fetch and
    // held until the merged table's write settles. Without it, an
    // edit made during a seconds-long URL import (or a second,
    // overlapping import) was silently overwritten by whichever
    // import landed last. A refused import retains its input and
    // can be retried once the in-flight mutation settles.
    const handleImport = async () => {
        if (!tryStartMutation("import")) return;
        setImportBusy(true);
        try {
            const result = await invoke<{
                subject_map: string[];
                added: number;
                replaced: number;
            } | null>("import_bangumi_map", { preferImported });
            if (result) {
                // Await the write before claiming success: on
                // failure `update` already toasted the error, and
                // the gate must stay closed until it settles.
                const written = await onUpdate(result.subject_map);
                if (written !== false) {
                    addToast(
                        t("map_import_done", {
                            added: result.added,
                            replaced: result.replaced,
                        }),
                    );
                }
            }
        } catch (e) {
            addToast(String(e), true);
        } finally {
            setImportBusy(false);
            finishMutation();
        }
    };

    const handleImportUrl = async () => {
        const submitted = urlInput;
        const trimmed = submitted.trim();
        if (!trimmed) return;
        // Enter in the URL input reaches here even while an export
        // is running (only the confirm button is disabled then);
        // the gate refuses it like any other writer.
        if (!tryStartMutation("import")) return;
        setUrlBusy(true);
        try {
            const result = await invoke<{
                subject_map: string[];
                added: number;
                replaced: number;
            }>("import_bangumi_map_url", { url: trimmed, preferImported });
            const written = await onUpdate(result.subject_map);
            if (written !== false) {
                addToast(
                    t("map_import_done", {
                        added: result.added,
                        replaced: result.replaced,
                    }),
                );
                setShowUrlInput(false);
                // Clear only what was submitted, like the add-row:
                // text typed while the import ran is the next URL,
                // not this one's to erase. (The input is disabled
                // while busy; this also covers a remount's input.)
                setUrlInput((prev) => (prev === submitted ? "" : prev));
            }
            // On write failure the URL row stays open with its
            // input intact for a retry; `update` toasted the error.
        } catch (e) {
            addToast(String(e), true);
        } finally {
            setUrlBusy(false);
            finishMutation();
        }
    };

    return (
        <div ref={containerRef} className="row row-block">
            <div className="row-label">
                <div>{label}</div>
                {desc && <div className="row-desc">{desc}</div>}
            </div>
            <div className="row-control map-control">
                {/* Toolbar: export / import */}
                <div className="map-toolbar">
                    <button
                        className="btn"
                        disabled={writersDisabled}
                        onClick={() => void handleExport()}
                    >
                        {t("map_export")}
                    </button>
                    <button
                        className="btn"
                        disabled={importBusy || writersDisabled}
                        onClick={() => void handleImport()}
                    >
                        {importBusy ? t("cfg_importing") : t("map_import")}
                    </button>
                    <button
                        className="btn"
                        disabled={urlBusy}
                        onClick={() => setShowUrlInput((v) => !v)}
                    >
                        {t("map_import_url")}
                    </button>
                    <label className="map-import-prefer">
                        <span className="toggle">
                            <input
                                type="checkbox"
                                checked={preferImported}
                                disabled={writersDisabled}
                                onChange={(e) => setPreferImported(e.target.checked)}
                            />
                            <span className="toggle-track">
                                <span className="toggle-thumb" />
                            </span>
                        </span>
                        <span className="map-import-prefer-label">
                            {t("map_import_prefer")}
                        </span>
                    </label>
                </div>

                {/* URL import row */}
                {showUrlInput && (
                    <div className="map-url-row">
                        <input
                            className="map-url-input"
                            type="url"
                            placeholder={t("map_import_url_placeholder")}
                            value={urlInput}
                            disabled={urlBusy}
                            onChange={(e) => setUrlInput(e.target.value)}
                            onKeyDown={(e) => {
                                // IME composing: Enter/Escape belong to the IME.
                                if (isImeComposing(e)) return;
                                if (e.key === "Enter") void handleImportUrl();
                                if (e.key === "Escape") {
                                    setShowUrlInput(false);
                                    setUrlInput("");
                                }
                            }}
                            autoFocus
                        />
                        <button
                            className="btn btn-primary"
                            disabled={urlBusy || writersDisabled || !urlInput.trim()}
                            onClick={() => void handleImportUrl()}
                        >
                            {urlBusy ? t("cfg_importing") : t("map_import_url_confirm")}
                        </button>
                    </div>
                )}

                {/* Groups */}
                <div className="map-groups">
                    {allGroupNames.map((groupName) => {
                        const mappings = getGroupMappings(groupName);
                        const isDefault = groupName === "#";
                        const isCollapsed = !expandedGroups.has(groupName);
                        const isDropActive =
                            dragItem !== null &&
                            overTarget?.group === groupName &&
                            dragItem.group !== groupName;
                        const toggleCollapse = () =>
                            setExpandedGroups((prev) => {
                                const next = new Set(prev);
                                if (next.has(groupName)) next.delete(groupName);
                                else next.add(groupName);
                                return next;
                            });
                        return (
                            <div
                                key={groupName}
                                className={`map-group${isDropActive ? " map-group-drop-active" : ""}`}
                                data-group-drop={groupName}
                                data-group-count={String(mappings.length)}
                            >
                                <div
                                    className="map-group-header map-group-header-clickable"
                                    role="button"
                                    tabIndex={0}
                                    aria-expanded={!isCollapsed}
                                    onClick={toggleCollapse}
                                    onKeyDown={(e) => {
                                        // The delete button inside is its
                                        // own keyboard target; only keys
                                        // on the header itself toggle.
                                        if (e.target !== e.currentTarget) return;
                                        if (isImeComposing(e)) return;
                                        if (e.key === "Enter" || e.key === " ") {
                                            e.preventDefault();
                                            toggleCollapse();
                                        }
                                    }}
                                >
                                    <span className="map-group-chevron">
                                        {isCollapsed ? "▶" : "▼"}
                                    </span>
                                    <span className="map-group-name">
                                        {isDefault
                                            ? `# ${t("map_group_default_label")}`
                                            : groupName}
                                    </span>
                                    {isCollapsed && mappings.length > 0 && (
                                        <span className="map-group-count">
                                            {mappings.length}
                                        </span>
                                    )}
                                    {!isDefault && (
                                        <button
                                            className="map-group-delete"
                                            data-tip={t("map_group_delete")}
                                            disabled={writersDisabled}
                                            onClick={(e) => {
                                                e.stopPropagation();
                                                handleDeleteGroup(groupName);
                                            }}
                                        >
                                            {t("cfg_delete")}
                                        </button>
                                    )}
                                </div>

                                {!isCollapsed && mappings.length > 0 && (
                                    <div className="map-list">
                                        {mappings.map((m, idx) => {
                                            const isDraggingThis =
                                                dragItem?.group === groupName &&
                                                dragItem?.idx === idx;
                                            const isOver =
                                                !isDraggingThis &&
                                                overTarget?.group === groupName &&
                                                overTarget?.idx === idx;
                                            return (
                                                <div
                                                    key={`${groupName}-${idx}`}
                                                    className={`map-item${isDraggingThis ? " map-item-dragging" : ""}${isOver ? " map-item-over" : ""}`}
                                                    data-map-group={groupName}
                                                    data-map-idx={String(idx)}
                                                    style={
                                                        isDraggingThis
                                                            ? {
                                                                  transform: `translate(${dragDelta.x}px,${dragDelta.y}px)`,
                                                                  pointerEvents: "none",
                                                                  position: "relative",
                                                                  zIndex: 20,
                                                              }
                                                            : undefined
                                                    }
                                                    onPointerDown={(e) =>
                                                        startMapDrag(e, groupName, idx, m)
                                                    }
                                                >
                                                    <span className="map-drag-handle">
                                                        ⠿
                                                    </span>
                                                    <span className="map-item-text">
                                                        {m}
                                                    </span>
                                                    <button
                                                        className="map-item-copy"
                                                        data-tip={t("map_copy")}
                                                        aria-label={t("map_copy")}
                                                        onClick={() =>
                                                            handleCopy(
                                                                m,
                                                                `${groupName}-${idx}`,
                                                            )
                                                        }
                                                    >
                                                        {copiedKey ===
                                                        `${groupName}-${idx}` ? (
                                                            "✓"
                                                        ) : (
                                                            <svg
                                                                viewBox="0 0 13 13"
                                                                fill="none"
                                                                stroke="currentColor"
                                                                strokeWidth="1.3"
                                                                strokeLinecap="round"
                                                                strokeLinejoin="round"
                                                                width="12"
                                                                height="12"
                                                            >
                                                                <rect
                                                                    x="4.5"
                                                                    y="1"
                                                                    width="7"
                                                                    height="9"
                                                                    rx="1.2"
                                                                />
                                                                <rect
                                                                    x="1.5"
                                                                    y="3"
                                                                    width="7"
                                                                    height="9"
                                                                    rx="1.2"
                                                                />
                                                            </svg>
                                                        )}
                                                    </button>
                                                    <button
                                                        className="map-item-remove"
                                                        data-tip={t("map_remove")}
                                                        aria-label={t("map_remove")}
                                                        disabled={writersDisabled}
                                                        onClick={() =>
                                                            handleRemove(groupName, m)
                                                        }
                                                    >
                                                        ×
                                                    </button>
                                                </div>
                                            );
                                        })}
                                    </div>
                                )}

                                {!isCollapsed && (
                                    <GroupAddRow
                                        allExisting={items}
                                        onAdd={(canonical) =>
                                            handleAddToGroup(groupName, canonical)
                                        }
                                        checkDisabled={writersDisabled}
                                        tryStartAdd={() => tryStartMutation("add")}
                                        finishAdd={finishMutation}
                                        pendingJump={
                                            isDefault ? pendingMappingJump : null
                                        }
                                        onConsumeJump={
                                            isDefault ? onConsumeMappingJump : undefined
                                        }
                                    />
                                )}
                            </div>
                        );
                    })}
                </div>

                {/* New group button / input */}
                {showNewGroup ? (
                    <div className="map-new-group-row">
                        <input
                            className="input"
                            value={newGroupInput}
                            placeholder={t("map_group_name_placeholder")}
                            autoFocus
                            onChange={(e) => setNewGroupInput(e.target.value)}
                            onKeyDown={(e) => {
                                // IME composing: Enter/Escape belong to the IME.
                                if (isImeComposing(e)) return;
                                if (e.key === "Enter") handleCreateGroup();
                                if (e.key === "Escape") {
                                    setNewGroupInput("");
                                    setShowNewGroup(false);
                                }
                            }}
                        />
                        <button className="btn btn-primary" onClick={handleCreateGroup}>
                            {t("map_group_add_confirm")}
                        </button>
                        <button
                            className="btn"
                            onClick={() => {
                                setNewGroupInput("");
                                setShowNewGroup(false);
                            }}
                        >
                            {t("cache_confirm_cancel")}
                        </button>
                    </div>
                ) : (
                    <button
                        className="btn"
                        style={{ alignSelf: "flex-start", marginTop: 4 }}
                        onClick={() => setShowNewGroup(true)}
                    >
                        + {t("map_group_add")}
                    </button>
                )}
            </div>

            {deleteGroupTarget && (
                <ConfirmModal
                    title={t("map_group_delete")}
                    message={t("map_group_delete_confirm", {
                        name: deleteGroupTarget,
                    })}
                    confirmLabel={t("cfg_delete")}
                    cancelLabel={t("cache_confirm_cancel")}
                    danger
                    onConfirm={doDeleteGroup}
                    onCancel={() => setDeleteGroupTarget(null)}
                />
            )}

            {deleteItemTarget && (
                <ConfirmModal
                    title={t("map_item_delete_title")}
                    message={t("map_item_delete_confirm", {
                        entry: deleteItemTarget.entry,
                    })}
                    confirmLabel={t("cfg_delete")}
                    cancelLabel={t("cache_confirm_cancel")}
                    danger
                    onConfirm={doRemoveItem}
                    onCancel={() => setDeleteItemTarget(null)}
                />
            )}
        </div>
    );
}

// ── Bangumi ────────────────────────────────────────────────────────────────────

const BGM_TOKEN_URL = "https://next.bgm.tv/demo/access-token";
const BGM_TOKEN_URL_DISPLAY = "next.bgm.tv/demo/access-token";

function BangumiSection({
    cfg,
    update,
    addToast,
    pendingMappingJump,
    onConsumeMappingJump,
}: {
    cfg: ConfigDto;
    update: UpdateFn;
    addToast: (msg: string, err?: boolean) => void;
    pendingMappingJump?: MappingJumpIntent | null;
    onConsumeMappingJump?: (seq: number) => void;
}) {
    const t = useI18n();
    const complete =
        cfg.bangumi_access_token.trim() !== "" &&
        cfg.bangumi_username.trim() !== "" &&
        cfg.bangumi_enable_host.trim() !== "";
    const auth = useSyncAuth(
        "refresh_bangumi_auth",
        "test_bangumi_auth",
        addToast,
        t,
        complete,
        bangumiAuthGate,
    );
    // Credential commits (username / token / enable_host) still
    // in flight, by their update() promise. The natural
    // paste-then-test sequence blurs the field first, starting
    // the scalar patch, then clicks test while it is still
    // landing: probing then would read the pre-commit token
    // and fail a correct new one, and the completeness check
    // would still see the empty username. Test/refresh await
    // these first; a previous mount's commit cannot be awaited
    // here, so the auth gate acquisition additionally refuses
    // behind any shared hold on the config-file gate.
    const pendingCredentialCommitsRef = useRef(
        new Map<Promise<boolean>, { key: string; value: string }>(),
    );
    const commitCredential = (key: string, value: string): Promise<boolean> => {
        const promise = update("bangumi", key, value);
        pendingCredentialCommitsRef.current.set(promise, { key, value });
        const forget = () => pendingCredentialCommitsRef.current.delete(promise);
        void promise.then(forget, forget);
        return promise;
    };
    // Wait out every tracked commit (including any started
    // while waiting) and report completeness as it stands once
    // they have landed, merging successful commits over this
    // render's cfg — the setCfg from a landing patch may not
    // have re-rendered yet when the await resumes.
    const afterCredentialCommits = async (): Promise<boolean> => {
        const committed: Record<string, string> = {
            username: cfg.bangumi_username,
            access_token: cfg.bangumi_access_token,
            enable_host: cfg.bangumi_enable_host,
        };
        while (pendingCredentialCommitsRef.current.size > 0) {
            const entries = [...pendingCredentialCommitsRef.current.entries()];
            const results = await Promise.all(
                entries.map(([promise]) => promise.catch(() => false)),
            );
            entries.forEach(([, meta], i) => {
                if (results[i]) committed[meta.key] = meta.value;
            });
        }
        return (
            committed.access_token.trim() !== "" &&
            committed.username.trim() !== "" &&
            committed.enable_host.trim() !== ""
        );
    };
    // The token description carries the bgm.tv generator link; render it as a
    // real anchor so it opens in the system browser instead of the WebView.
    const tokenDesc = (() => {
        const raw = t("sys_bangumi_token_desc");
        const idx = raw.indexOf(BGM_TOKEN_URL_DISPLAY);
        if (idx === -1) return raw;
        return (
            <>
                {raw.slice(0, idx)}
                <a
                    href={BGM_TOKEN_URL}
                    onClick={(e) => {
                        e.preventDefault();
                        void openUrl(BGM_TOKEN_URL);
                    }}
                >
                    {BGM_TOKEN_URL_DISPLAY}
                </a>
                {raw.slice(idx + BGM_TOKEN_URL_DISPLAY.length)}
            </>
        );
    })();

    return (
        <>
            <div className="settings-group">
                <ToggleRow
                    label={t("sys_bangumi_enabled")}
                    desc={t("sys_bangumi_enabled_desc")}
                    checked={cfg.bangumi_enabled}
                    onChange={(v) => update("bangumi", "enabled", v)}
                />
                <InputRow
                    label={t("sys_bangumi_user")}
                    desc={t("sys_bangumi_user_desc")}
                    value={cfg.bangumi_username}
                    placeholder={t("sys_bangumi_user_placeholder")}
                    mono
                    disabled={auth.busy || auth.testing}
                    onCommit={(v) => commitCredential("username", v)}
                />
                <BangumiTokenRow
                    label={t("sys_bangumi_token")}
                    desc={tokenDesc}
                    value={cfg.bangumi_access_token}
                    placeholder={t("sys_bangumi_token_placeholder")}
                    testing={auth.testing}
                    busy={auth.busy}
                    onCommit={(v) => commitCredential("access_token", v)}
                    onTest={() =>
                        void afterCredentialCommits().then((completeNow) =>
                            auth.doTest(completeNow),
                        )
                    }
                    onRefresh={() => void auth.onRefreshClick()}
                />
                <HostScopeRow
                    gateKey="bangumi.enable_host"
                    label={t("sync_host_scope")}
                    desc={t("sync_host_scope_desc")}
                    customLabel={t("sys_bangumi_host")}
                    customDesc={t("sys_bangumi_host_desc")}
                    rawHost={cfg.bangumi_enable_host}
                    placeholder={t("sys_bangumi_host_placeholder")}
                    onCommit={(next) => commitCredential("enable_host", next)}
                />
            </div>

            <div className="sec-k">{t("bgm_group_sync")}</div>
            <div className="settings-group">
                <ToggleRow
                    label={t("sys_bangumi_private")}
                    desc={t("sys_bangumi_private_desc")}
                    checked={cfg.bangumi_private}
                    onChange={(v) => update("bangumi", "private", v)}
                />
                <ToggleRow
                    label={t("bgm_auto_mark_subject_watched")}
                    desc={t("bgm_auto_mark_subject_watched_desc")}
                    checked={cfg.bangumi_auto_mark_subject_watched}
                    onChange={(v) => update("bangumi", "auto_mark_subject_watched", v)}
                />
                <ToggleRow
                    label={t("bgm_mark_watching")}
                    desc={t("bgm_mark_watching_desc")}
                    checked={cfg.bangumi_mark_watching}
                    onChange={(v) => update("bangumi", "mark_watching", v)}
                />
                <ToggleRow
                    label={t("bgm_history_follow_media_server")}
                    desc={t("bgm_history_follow_media_server_desc")}
                    checked={cfg.bangumi_history_follow_media_server}
                    onChange={(v) => update("bangumi", "history_follow_media_server", v)}
                />
                <SegmentedRow
                    label={t("bgm_date_preference")}
                    desc={t("bgm_date_preference_desc")}
                    value={cfg.bangumi_date_preference || "emby"}
                    options={[
                        { value: "emby", label: t("bgm_date_preference_emby") },
                        { value: "tmdb", label: t("bgm_date_preference_tmdb") },
                    ]}
                    onChange={(v) => update("bangumi", "date_preference", v)}
                />
                <InputRow
                    label={t("sys_bangumi_genres")}
                    desc={t("sys_bangumi_genres_desc")}
                    value={cfg.bangumi_genres}
                    placeholder={t("sys_bangumi_genres_placeholder")}
                    mono
                    onCommit={(v) => update("bangumi", "genres", v)}
                />
                <ToggleRow
                    label={t("sys_bangumi_dup")}
                    desc={t("sys_bangumi_dup_desc")}
                    checked={cfg.bangumi_allow_duplicate}
                    onChange={(v) => update("bangumi", "allow_duplicate", v)}
                />
                {cfg.bangumi_allow_duplicate && (
                    <NumberRow
                        label={t("sys_bangumi_dup_throttle")}
                        desc={t("sys_bangumi_dup_throttle_desc")}
                        value={cfg.bangumi_duplicate_throttle_secs}
                        min={DUP_THROTTLE_MIN}
                        max={DUP_THROTTLE_MAX}
                        unit="s"
                        onCommit={(v) => update("bangumi", "duplicate_throttle_secs", v)}
                        onClamp={() =>
                            addToast(t("sys_bangumi_dup_throttle_invalid"), true)
                        }
                    />
                )}
            </div>

            <div className="sec-k">{t("bgm_group_mapping")}</div>
            <div className="settings-group">
                <GroupedSubjectMap
                    label={t("sys_bangumi_map")}
                    desc={t("sys_bangumi_map_desc")}
                    items={cfg.bangumi_subject_map}
                    onUpdate={(newItems) => update("bangumi", "subject_map", newItems)}
                    addToast={addToast}
                    pendingMappingJump={pendingMappingJump}
                    onConsumeMappingJump={onConsumeMappingJump}
                />
            </div>

            <div className="sec-k">{t("sys_tmdb")}</div>
            <div className="settings-group">
                <InputRow
                    label={t("sys_tmdb_key")}
                    desc={
                        <>
                            {t("sys_tmdb_key_desc")}{" "}
                            <a
                                href={TMDB_API_URL}
                                onClick={(e) => {
                                    e.preventDefault();
                                    void openUrl(TMDB_API_URL);
                                }}
                            >
                                {t("sys_tmdb_api_link")}
                            </a>
                        </>
                    }
                    value={cfg.tmdb_api_key}
                    placeholder={`例如：${TMDB_EXAMPLE_KEY}`}
                    mono
                    onCommit={(v) => update("tmdb", "api_key", v)}
                />
            </div>

            {auth.confirmRefresh && (
                <ConfirmModal
                    title={t("sync_refresh_confirm_title")}
                    message={t("sync_refresh_confirm_message")}
                    confirmLabel={t("sync_refresh_confirm_ok")}
                    cancelLabel={t("cache_confirm_cancel")}
                    onConfirm={() => {
                        // Same wait as test: the verify must read
                        // the token the user just pasted, not the
                        // one its blur commit is replacing.
                        auth.setConfirmRefresh(false);
                        void afterCredentialCommits().then(() => auth.doRefresh());
                    }}
                    onCancel={() => auth.setConfirmRefresh(false)}
                />
            )}
        </>
    );
}

// ── TMDB ───────────────────────────────────────────────────────────────────────

const TMDB_API_URL = "https://www.themoviedb.org/settings/api";
const TMDB_EXAMPLE_KEY = "C2ZNPRRG8GPQXMKB9MUOHO2NWIPPLJSJ";

// ── Trakt ──────────────────────────────────────────────────────────────────────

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

function ChevronIcon({ open }: { open: boolean }) {
    return (
        <svg
            viewBox="0 0 16 16"
            width="12"
            height="12"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.5"
            strokeLinecap="round"
            strokeLinejoin="round"
            style={{
                transform: open ? "rotate(180deg)" : "none",
                transition: "transform 0.18s ease",
            }}
            aria-hidden="true"
            focusable="false"
        >
            <path d="M4 6l4 4 4-4" />
        </svg>
    );
}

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
    // Acquire the credential gate for a write this mount starts.
    // Refuses while a previous mount's settled write is still
    // reloading the snapshot (the write would be based on stale
    // credentials) and while a restore/reset holds the file;
    // callers queue (switch/login) or retain their input (saves)
    // exactly as when the gate itself is held.
    const tryAcquireCredentialGate = useCallback(
        () =>
            !isSharedGateBlocked(configFileGate) &&
            !traktCredentialGate.reloadPending &&
            tryAcquireSharedGate(traktCredentialGate, { owner: gateOwner }),
        [gateOwner],
    );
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
    const replacePendingQueue = useCallback((next: TraktPendingAction[]) => {
        pendingQueueRef.current = next;
        if (next.length === 0) queuedDuringGenerationRef.current = null;
        setPendingQueue(next);
    }, []);
    const enqueuePendingAction = useCallback(
        (action: TraktPendingAction) => {
            if (isSharedGateBlocked(traktCredentialGate)) {
                queuedDuringGenerationRef.current = traktCredentialGate.generation;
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
                await invoke("switch_trakt_to_builtin");
                succeeded = true;
                addToast(t("trakt_switched_builtin"));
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
