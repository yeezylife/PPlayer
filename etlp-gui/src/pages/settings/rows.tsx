import {
    useState,
    useEffect,
    useLayoutEffect,
    useCallback,
    useRef,
    useMemo,
} from "react";
import type { ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ACCENT_PRESETS } from "../../display";
import {
    SelectMenu,
    SegmentedControl,
    type SelectOption,
} from "../../components/SelectMenu";
import { useI18n } from "../../i18n";
import type { I18nKey } from "../../i18n";
import { isImeComposing } from "../../keyboardLogic";
import { useModalFocusTrap } from "../../hooks/useModalFocusTrap";
import {
    normalizeProxyForComparison,
    normalizeProxyInput,
    resolveUnifiedProxyState,
} from "../../proxyUrl";
import {
    evaluateHostAdd,
    forgetSavedCustom,
    parseHostList,
    rememberSavedCustom,
    resolveSavedCustom,
    settleHostAdd,
} from "../hostScope";
import {
    createLatestRequestGuard,
    createSharedGate,
    isSharedGateBlocked,
    releaseSharedGate,
    sharedGateFor,
    tryAcquireSharedGate,
} from "../sharedGateLogic";
import {
    canStartTagMutation,
    scopedTagIndex,
    type TagMutationKind,
} from "../tagListLogic";
import { configFileGate, configGateRegistry } from "../configGates";
import { usePathCommitText } from "./pathCommitText";
import { mapBackendError, type FieldStatus, type RestoreProgressState } from "./types";
import {
    recordGateDerivation,
    suppressNextFocusRegainStale,
    savedCustomHostStore,
    useConfigGateOwner,
    useSharedGateBusy,
} from "./gatePlumbing";

// ── Confirm modal (theme-aware) ──────────────────────────────────────────────────

export function ConfirmModal({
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

export function RestoreProgressModal({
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

export function ToggleRow({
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

export function ButtonRow({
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

export function InputRow({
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

export function NumberRow({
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

export function SelectRow({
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

export function SegmentedRow({
    label,
    desc,
    value,
    options,
    disabled,
    highlighted,
    rowRef,
    onChange,
}: {
    label: string;
    desc?: string;
    value: string;
    options: { value: string; label: string }[];
    disabled?: boolean;
    highlighted?: boolean;
    rowRef?: React.Ref<HTMLDivElement>;
    onChange: (v: string) => void;
}) {
    return (
        <div
            ref={rowRef}
            className={`row${disabled ? " row-disabled" : ""}${highlighted ? " is-highlight" : ""}`}
        >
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

export function HostScopeRow({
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
                        // Derivation start (the switch-back list /
                        // "." was resolved from the snapshot just
                        // now, and `commit` queues before it
                        // patches): stamp it so a hand edit during
                        // the queue wait condemns the write.
                        recordGateDerivation(gate);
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

// ── Unified proxy row ─────────────────────────────────────────────────────────

export function UnifiedProxyRow({
    proxyHttp,
    proxyHttps,
    onCommitUnified,
}: {
    proxyHttp: string;
    proxyHttps: string;
    onCommitUnified: (value: string | null) => Promise<boolean>;
}) {
    const t = useI18n();
    const resolved = useMemo(
        () => resolveUnifiedProxyState(proxyHttp, proxyHttps),
        [proxyHttp, proxyHttps],
    );
    const [prevDisplay, setPrevDisplay] = useState(resolved.displayValue);
    const [draft, setDraft] = useState(resolved.displayValue);
    const [errorText, setErrorText] = useState<string | null>(null);
    const [saving, setSaving] = useState(false);

    if (prevDisplay !== resolved.displayValue) {
        // Follow external changes only while the field is not
        // dirty: text the user typed but has not committed is
        // theirs to keep, not the external writer's to swallow
        // (same rule as the download-dir row).
        const wasDirty = draft !== prevDisplay;
        setPrevDisplay(resolved.displayValue);
        if (!wasDirty) {
            setDraft(resolved.displayValue);
            setErrorText(null);
        }
    }

    const commitDraft = async (raw: string, explicit: boolean) => {
        if (saving) return;
        const result = normalizeProxyInput(raw);
        if (!result.ok) {
            setErrorText(
                result.reason === "unsupported_scheme"
                    ? t("net_proxy_err_scheme", { scheme: result.scheme })
                    : t("net_proxy_err_invalid"),
            );
            return;
        }
        setErrorText(null);
        const nextNorm = normalizeProxyForComparison(result.value);
        const currentNorm = normalizeProxyForComparison(resolved.displayValue);
        if (!explicit && !resolved.isLegacySplit && nextNorm === currentNorm) {
            setDraft(result.value ?? "");
            return;
        }
        setSaving(true);
        try {
            const ok = await onCommitUnified(result.value);
            if (ok) {
                setDraft(result.value ?? "");
                setErrorText(null);
            } else {
                // Keep the typed draft on failure so the user can
                // retry; the commit path already toasted why.
                setErrorText(null);
            }
        } finally {
            setSaving(false);
        }
    };

    const draftNormalized = normalizeProxyInput(draft);
    const showHttpsNotice = !errorText && draftNormalized.ok && draftNormalized.isHttps;

    return (
        <div className="row row-proxy-unified">
            <div className="row-label">
                <div>{t("net_proxy_address")}</div>
                <div className="row-desc">{t("net_proxy_address_desc")}</div>
                {errorText && (
                    <div className="proxy-inline-msg is-error" role="alert">
                        {errorText}
                    </div>
                )}
                {!errorText && resolved.isLegacySplit && (
                    <div className="proxy-inline-msg is-warn">
                        <span>
                            {t(
                                resolved.legacyKind === "single"
                                    ? "net_proxy_legacy_single_notice"
                                    : "net_proxy_legacy_split_notice",
                            )}
                        </span>
                        <button
                            type="button"
                            className="btn-text proxy-unify-btn"
                            disabled={saving}
                            onMouseDown={(e) => e.preventDefault()}
                            onClick={() => void commitDraft(draft, true)}
                        >
                            {t("net_proxy_unify_save")}
                        </button>
                    </div>
                )}
                {showHttpsNotice && (
                    <div className="proxy-inline-msg is-note">
                        {t("net_proxy_https_notice")}
                    </div>
                )}
            </div>
            <div className="row-control">
                <input
                    className={`input code proxy-address-input${errorText ? " is-invalid" : ""}`}
                    value={draft}
                    disabled={saving}
                    placeholder="http://127.0.0.1:7890"
                    aria-label={t("net_proxy_address")}
                    aria-invalid={errorText ? true : undefined}
                    onChange={(e) => {
                        setDraft(e.target.value);
                        if (errorText) setErrorText(null);
                    }}
                    onBlur={() => {
                        // Simple focus + blur without editing must never overwrite
                        // a legacy split configuration.
                        if (draft.trim() === resolved.displayValue.trim()) {
                            if (errorText) setErrorText(null);
                            return;
                        }
                        void commitDraft(draft, false);
                    }}
                    onKeyDown={(e) => {
                        // IME composing: Enter belongs to the IME.
                        if (isImeComposing(e)) return;
                        if (e.key === "Enter") {
                            e.preventDefault();
                            void commitDraft(draft, true);
                        }
                    }}
                />
            </div>
        </div>
    );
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

export function TagListRow({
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
        (kind: TagMutationKind) => {
            const acquired =
                mutationGate(kind) && tryAcquireSharedGate(gate, { owner: gateOwner });
            // Derivation start for the whole next list (add /
            // remove / reorder, incl. the HostScope commit queue
            // behind an add): stamp the snapshot generation
            // before the caller derives or awaits anything, so
            // a hand edit mid-derivation condemns the write in
            // `update` even after its reload clears staleness.
            if (acquired) recordGateDerivation(gate);
            return acquired;
        },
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

export function TextareaRow({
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

export function PlayerPathRow({
    value,
    onCommit,
    addToast,
}: {
    value: string;
    onCommit: (v: string) => Promise<boolean>;
    addToast: (msg: string, err?: boolean) => void;
}) {
    const t = useI18n();
    // The check result is keyed by the text it checked: a
    // result for older text — typed over, picked over, or
    // replaced by an external value change (restore/reset)
    // while its path_exists read was in flight — never marks
    // the current text, whatever order reads resolve in.
    const [pathCheck, setPathCheck] = useState<{
        path: string;
        valid: boolean;
    } | null>(null);
    const debounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const validateSeqRef = useRef(createLatestRequestGuard());
    const { local, setLocal, commit } = usePathCommitText({
        value,
        followExternalWhenDirty: true,
        onCommit,
        onRevert: () => setPathCheck(null),
    });
    const pathValid = pathCheck?.path === local ? pathCheck.valid : null;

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
        // Dialog-close focus regain must not stale-refuse the commit.
        const disarmSuppression = suppressNextFocusRegainStale();
        let picked: string | null;
        try {
            picked = await invoke<string | null>("pick_player_path").finally(
                disarmSuppression,
            );
        } catch (e) {
            // A dialog that fails to open is not a cancel: say
            // so instead of silently doing nothing. The finally
            // above already disarmed the focus suppression.
            addToast(mapBackendError(e, t), true);
            return;
        }
        if (picked) {
            validateSeqRef.current.invalidate();
            setLocal(picked);
            setPathCheck({ path: picked, valid: true });
            void commit(picked);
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
                            if (local !== value) void commit(local);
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

export interface CustomIconInfo {
    data_url: string;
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
export function CustomIconRow({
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
        // Native dialog: its close regain must not condemn
        // unrelated in-flight derivations (see gatePlumbing).
        const disarmSuppression = suppressNextFocusRegainStale();
        try {
            const info = await invoke<CustomIconInfo | null>(
                "pick_custom_app_icon",
            ).finally(disarmSuppression);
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

export function FontPickerRow({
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
export function AccentColorRow({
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

export function ChevronIcon({ open }: { open: boolean }) {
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
