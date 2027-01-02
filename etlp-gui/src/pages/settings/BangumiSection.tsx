import { useState, useEffect, useCallback, useRef, useMemo } from "react";
import type { ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useI18n } from "../../i18n";
import type { I18nKey } from "../../i18n";
import type { MappingJumpIntent } from "../../App";
import { isImeComposing } from "../../keyboardLogic";
import { useReportInterfaceBusy } from "../../hooks/useUiActivityReporter";
import {
    ConfirmModal,
    HostScopeRow,
    InputRow,
    NumberRow,
    SegmentedRow,
    ToggleRow,
} from "./rows";
import {
    recordGateDerivation,
    suppressNextFocusRegainStale,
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
    canStartMappingDrag,
    finishMappingMutation,
    fmtMappingEntry,
    isMappingDragPointer,
    isMappingDragRelease,
    mappingDragMoveAction,
    mappingEntryIndex,
    parseMappingEntry,
    tryStartMappingMutation,
    type MappingMutationKind,
} from "../subjectMapLogic";
import {
    isSharedGateBlocked,
    isSharedGateOccupied,
    releaseSharedGateIfGeneration,
    tryAcquireSharedGate,
    type SharedGate,
} from "../sharedGateLogic";
import { bangumiAuthGate, configFileGate, subjectMapMutationGate } from "../configGates";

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
    useReportInterfaceBusy(busy || testing);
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
        (kind: MappingMutationKind) => {
            const started =
                !isSharedGateBlocked(configFileGate) &&
                tryStartMappingMutation(
                    subjectMapMutationGate,
                    kind,
                    mapDragRef.current !== null,
                    { owner: gateOwner },
                );
            // Derivation start for every whole-table writer
            // behind this gate (add validation, file/URL import
            // merge, delete/drag table): stamp the snapshot
            // generation now, before any await, so a hand edit
            // landing mid-derivation condemns the write in
            // `update` even after its reload clears staleness.
            if (started) recordGateDerivation(subjectMapMutationGate);
            return started;
        },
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
        // Native save dialog: its close regain must not condemn
        // unrelated in-flight derivations (see gatePlumbing).
        const disarmSuppression = suppressNextFocusRegainStale();
        try {
            const ok =
                await invoke<boolean>("export_bangumi_map").finally(disarmSuppression);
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
        // The native file dialog's close regains window focus;
        // that regain must not condemn this import's derivation.
        const disarmSuppression = suppressNextFocusRegainStale();
        try {
            let result: {
                subject_map: string[];
                added: number;
                replaced: number;
            } | null;
            try {
                result = await invoke("import_bangumi_map", { preferImported });
            } finally {
                // Disarm as soon as the dialog invoke settles, not
                // after the write below: suppression exists only
                // for the dialog-close regain (the grace window
                // covers a lagging focus event). Holding it across
                // the write-queue wait would also swallow a real
                // Alt-Tab hand edit during that wait, and the
                // queued whole-table write would land over it.
                disarmSuppression();
            }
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
                    placeholder="TMDB API Key"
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

export default BangumiSection;
