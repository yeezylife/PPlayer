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
import { listen } from "@tauri-apps/api/event";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import type { LangMode, ThemeMode, DisplaySettings, UiStyle } from "../display";
import { useI18n } from "../i18n";
import type { I18nKey } from "../i18n";
import type { MappingJumpIntent, UpdateInstallState } from "../App";
import { mapUpdateError } from "../updateHelpers";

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

/** Split a comma-separated host keyword string into trimmed, non-empty tags. */
function parseHostList(raw: string): string[] {
    return raw
        .split(",")
        .map((s) => s.trim())
        .filter((s) => s.length > 0);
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
    return (
        <div className="modal-overlay" onClick={onCancel}>
            <div className="modal-card confirm-card" onClick={(e) => e.stopPropagation()}>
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
    return (
        <div className="modal-overlay restore-progress-overlay">
            <div
                className={`modal-card restore-progress-card${
                    failed ? " restore-progress-card-error" : ""
                }`}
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
    onCommit,
}: {
    label: string;
    desc?: ReactNode;
    value: string;
    placeholder?: string;
    mono?: boolean;
    onCommit: (v: string) => void;
}) {
    const [local, setLocal] = useState(value);
    const [prevStrValue, setPrevStrValue] = useState(value);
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
                    onChange={(e) => setLocal(e.target.value)}
                    onBlur={() => {
                        if (local !== value) onCommit(local);
                    }}
                    onKeyDown={(e) => {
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
    disabled,
    onCommit,
    onClamp,
}: {
    label: string;
    desc?: string;
    value: number;
    min?: number;
    max?: number;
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
    return (
        <div className={`row${disabled ? " row-disabled" : ""}`}>
            <div className="row-label">
                <div>{label}</div>
                {desc && <div className="row-desc">{desc}</div>}
            </div>
            <div className="row-control">
                <input
                    className="input narrow"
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
                        // Clamp into [min, max] so out-of-range input (e.g. a
                        // negative episode cap) is corrected instead of saved.
                        // onClamp fires on every correction — even when the
                        // clamped value equals the current one — so the warning
                        // still shows if the user re-enters an out-of-range value.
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
                        if (e.key === "Enter") (e.target as HTMLInputElement).blur();
                    }}
                />
            </div>
        </div>
    );
}

function SelectRow({
    label,
    desc,
    value,
    options,
    onChange,
}: {
    label: string;
    desc?: string;
    value: string;
    options: { value: string; label: string }[];
    onChange: (v: string) => void;
}) {
    return (
        <div className="row">
            <div className="row-label">
                <div>{label}</div>
                {desc && <div className="row-desc">{desc}</div>}
            </div>
            <div className="row-control">
                <select
                    className="select"
                    value={value}
                    onChange={(e) => onChange(e.target.value)}
                >
                    {options.map((o) => (
                        <option key={o.value} value={o.value}>
                            {o.label}
                        </option>
                    ))}
                </select>
            </div>
        </div>
    );
}

function SegmentedRow({
    label,
    desc,
    value,
    options,
    onChange,
}: {
    label: string;
    desc?: string;
    value: string;
    options: { value: string; label: string }[];
    onChange: (v: string) => void;
}) {
    return (
        <div className="row">
            <div className="row-label">
                <div>{label}</div>
                {desc && <div className="row-desc">{desc}</div>}
            </div>
            <div className="row-control">
                <div className="segmented-tabs">
                    {options.map((o) => (
                        <button
                            key={o.value}
                            type="button"
                            className={`segmented-tab ${value === o.value ? "active" : ""}`}
                            onClick={() => onChange(o.value)}
                        >
                            {o.label}
                        </button>
                    ))}
                </div>
            </div>
        </div>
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
                    <select
                        className="select"
                        style={{ width: 96, flexShrink: 0 }}
                        value={scheme}
                        onChange={(e) => {
                            const s = e.target.value as ProxyScheme;
                            setScheme(s);
                            if (hostPort.trim()) commit(hostPort, s);
                        }}
                    >
                        <option value="http">http://</option>
                        <option value="https">https://</option>
                    </select>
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

/** Index of the tag under a screen point, or null. The dragged tag carries
 *  `pointer-events: none`, so this hit-tests through to the tag beneath it. */
function tagIndexAtPoint(x: number, y: number): number | null {
    const el = document.elementFromPoint(x, y)?.closest<HTMLElement>("[data-tag-index]");
    const idx = el ? Number(el.dataset.tagIndex) : NaN;
    return Number.isInteger(idx) ? idx : null;
}

/** Chips rendered inline on the row before a long list collapses to a drawer. */
const TAG_ROW_PREVIEW = 4;

function TagListRow({
    label,
    desc,
    tags,
    placeholder,
    onAdd,
    onRemove,
    onReorder,
}: {
    label: string;
    desc?: string;
    tags: string[];
    placeholder?: string;
    onAdd: (tag: string) => void;
    onRemove: (index: number) => void;
    onReorder?: (from: number, to: number) => void;
}) {
    const t = useI18n();
    const [input, setInput] = useState("");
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
    const handleAdd = () => {
        const tag = input.trim();
        if (tag && !tags.includes(tag)) {
            onAdd(tag);
            setInput("");
        }
    };

    const listRef = useRef<HTMLDivElement>(null);
    const prevRects = useRef<Map<string, DOMRect>>(new Map());
    // Live state of an in-flight drag, read by the window listeners.
    const dragRef = useRef<{
        key: string;
        startX: number;
        startY: number;
        el: HTMLElement;
    } | null>(null);

    const startDrag = (e: React.PointerEvent, i: number) => {
        // Let the remove button keep its click.
        if ((e.target as HTMLElement).closest(".tag-remove")) return;
        e.preventDefault();
        dragRef.current = {
            key: tags[i],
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
        const onMove = (e: PointerEvent) => {
            const d = dragRef.current;
            if (!d) return;
            setDragDelta({ x: e.clientX - d.startX, y: e.clientY - d.startY });
            setOverIndex(tagIndexAtPoint(e.clientX, e.clientY));
        };
        const onUp = (e: PointerEvent) => {
            const d = dragRef.current;
            const target = tagIndexAtPoint(e.clientX, e.clientY);
            // Seed the FLIP with the release position so the tag settles from
            // where it was dropped instead of snapping back to its old slot.
            if (d) prevRects.current.set(d.key, d.el.getBoundingClientRect());
            if (target !== null && target !== dragIndex) {
                onReorder?.(dragIndex, target);
            }
            dragRef.current = null;
            setDragIndex(null);
            setOverIndex(null);
            setDragDelta({ x: 0, y: 0 });
        };
        window.addEventListener("pointermove", onMove);
        window.addEventListener("pointerup", onUp);
        window.addEventListener("pointercancel", onUp);
        return () => {
            window.removeEventListener("pointermove", onMove);
            window.removeEventListener("pointerup", onUp);
            window.removeEventListener("pointercancel", onUp);
        };
    }, [dragIndex, onReorder]);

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
                    title={t("map_remove")}
                    aria-label={`${t("map_remove")} ${tag}`}
                    onClick={() => onRemove(i)}
                >
                    ×
                </button>
            </span>
        );
    };

    const collapse = () => {
        setExpanded(false);
        setInput("");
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
                            {tags
                                .slice(0, TAG_ROW_PREVIEW)
                                .map((tag, i) => renderChip(tag, i, false))}
                            <button
                                type="button"
                                className="tag-toggle"
                                aria-expanded={drawerOpen}
                                onClick={() =>
                                    drawerOpen ? collapse() : setExpanded(true)
                                }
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
                                    className="tag-inline-input"
                                    value={input}
                                    placeholder={placeholder ?? t("add_placeholder")}
                                    autoFocus
                                    onChange={(e) => setInput(e.target.value)}
                                    onBlur={() => {
                                        if (!input.trim()) {
                                            setInput("");
                                            setAdding(false);
                                        }
                                    }}
                                    onKeyDown={(e) => {
                                        if (e.key === "Enter") handleAdd();
                                        else if (e.key === "Escape") {
                                            setInput("");
                                            setAdding(false);
                                        }
                                    }}
                                />
                            ) : (
                                <button
                                    type="button"
                                    className="tag-add-btn"
                                    title={t("add")}
                                    aria-label={t("add")}
                                    onClick={() => setAdding(true)}
                                >
                                    +
                                </button>
                            )}
                        </>
                    )}
                </div>
            </div>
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
                                className="tag-input"
                                value={input}
                                placeholder={placeholder ?? t("add_placeholder")}
                                onChange={(e) => setInput(e.target.value)}
                                onKeyDown={(e) => {
                                    if (e.key === "Enter") handleAdd();
                                    else if (e.key === "Escape") collapse();
                                }}
                            />
                            <button type="button" className="btn" onClick={handleAdd}>
                                {t("add")}
                            </button>
                        </div>
                        <button type="button" className="btn-text" onClick={collapse}>
                            {t("tag_collapse")}
                        </button>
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
    onCommit,
    validate,
}: {
    label: string;
    desc?: string;
    value: string;
    placeholder?: string;
    onCommit: (v: string) => void;
    /** Optional async validator; returns a status to show, or null to clear. */
    validate?: (v: string) => Promise<FieldStatus | null>;
}) {
    const [local, setLocal] = useState(value);
    const [prevTextValue, setPrevTextValue] = useState(value);
    const [status, setStatus] = useState<FieldStatus | null>(null);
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
                style={{
                    width: "100%",
                    minHeight: 80,
                    background: "var(--surface-alt)",
                    border: "1.5px solid var(--border)",
                    borderRadius: 8,
                    padding: "7px 10px",
                    fontFamily: '"SF Mono", "Cascadia Code", monospace',
                    fontSize: 12,
                    color: "var(--text)",
                    resize: "vertical",
                    outline: "none",
                    lineHeight: 1.6,
                }}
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
    const [pathValid, setPathValid] = useState<boolean | null>(null);
    const debounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const [prevPathValue, setPrevPathValue] = useState(value);
    if (prevPathValue !== value) {
        setPrevPathValue(value);
        setLocal(value);
    }

    const validatePath = useCallback(async (p: string) => {
        if (!p.trim()) {
            setPathValid(null);
            return;
        }
        const exists = await invoke<boolean>("path_exists", { path: p });
        setPathValid(exists);
    }, []);

    const handleChange = (p: string) => {
        setLocal(p);
        if (debounceRef.current) clearTimeout(debounceRef.current);
        debounceRef.current = setTimeout(() => void validatePath(p), 400);
    };

    const handlePick = async () => {
        const picked = await invoke<string | null>("pick_player_path");
        if (picked) {
            setLocal(picked);
            setPathValid(true);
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
    const [busy, setBusy] = useState(false);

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
        if (busy) return;
        setBusy(true);
        try {
            const info = await invoke<CustomIconInfo | null>("pick_custom_app_icon");
            if (!info) return;
            onChange(info.data_url);
            addToast(t("sys_app_icon_saved"));
        } catch (e) {
            addToast(mapIconError(e), true);
        } finally {
            setBusy(false);
        }
    };

    const resetIcon = async () => {
        if (busy || !iconUrl) return;
        setBusy(true);
        try {
            await invoke("reset_custom_app_icon");
            onChange(null);
            addToast(t("sys_app_icon_reset_done"));
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        } finally {
            setBusy(false);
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
                <button className="btn" disabled={busy} onClick={() => void chooseIcon()}>
                    {t("sys_app_icon_choose")}
                </button>
                <button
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

// ── Font picker row (pure <select> dropdown) ────────────────────────────────────

// Module-level cache: the backend already memoizes the scan, but caching the
// resolved list here also skips the IPC round-trip and the empty-list flash when
// the System tab is reopened (the row remounts on every visit).
let cachedFonts: string[] | null = null;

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
        invoke<string[]>("list_system_fonts")
            .then((list) => {
                cachedFonts = list;
                setFonts(list);
            })
            .catch(() => setFonts(["SF Pro Text", "Helvetica Neue", "Arial", "Roboto"]));
    }, []);

    // Build deduplicated option list: default sentinel + system fonts
    const options = [
        { value: "", label: t("sys_font_default") },
        ...fonts.filter((f) => f.trim()).map((f) => ({ value: f, label: f })),
    ];

    return (
        <div className="row">
            <div className="row-label">
                <div>{t("sys_font")}</div>
                <div className="row-desc">{t("sys_font_desc")}</div>
            </div>
            <div className="row-control">
                <select
                    className="select"
                    value={value}
                    onChange={(e) => onChange(e.target.value)}
                    style={{ minWidth: 180 }}
                >
                    {options.map((o) => (
                        <option key={o.value} value={o.value}>
                            {o.label}
                        </option>
                    ))}
                </select>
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
    onRetry: () => Promise<void>;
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
    const loadSeq = useRef(0);

    const loadConfig = useCallback(async () => {
        const seq = ++loadSeq.current;
        // Local deviation: get_config and get_autostart are decoupled
        // (allSettled, not Promise.all) so one failure cannot drop the
        // other's result — an invalid config must not lose autostart,
        // and an autostart query failure must not blank Settings.
        const [cfgResult, autostartResult] = await Promise.allSettled([
            invoke<ConfigDto>("get_config"),
            invoke<boolean>("get_autostart"),
        ]);
        // A newer load (retry/restore/reset) supersedes this one; its
        // result must not be overwritten by this older completion.
        if (seq !== loadSeq.current) return;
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
    }, [addToast, t]);

    useEffect(() => {
        const init = setTimeout(loadConfig, 0);
        return () => clearTimeout(init);
    }, [loadConfig, section]);

    const update = useCallback(
        async (sec: string, key: string, value: unknown) => {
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
            } catch (e) {
                addToast(mapBackendError(e, t), true);
            }
        },
        [addToast, t],
    );

    const handleAutostart = useCallback(
        async (enabled: boolean) => {
            try {
                await invoke("set_autostart", { enabled });
                setAutostart(enabled);
                addToast(enabled ? t("autostart_on") : t("autostart_off"));
            } catch (e) {
                addToast(mapBackendError(e, t), true);
            }
        },
        [addToast, t],
    );

    // Local deviation: ConfigSection needs no cfg (edit/backup/reset
    // act on the file directly), so it renders even while loading or
    // when the config is invalid — it is the recovery path. The error
    // banner stays visible above it until a reload succeeds.
    if (section === "config")
        return (
            <>
                {cfgError && <ConfigErrorState message={cfgError} onRetry={loadConfig} />}
                <ConfigSection addToast={addToast} onConfigRestored={loadConfig} />
            </>
        );

    if (!cfg) {
        // Local deviation: sections that need cfg show the load error
        // (with retry) instead of loading forever when get_config failed.
        if (cfgError) {
            return <ConfigErrorState message={cfgError} onRetry={loadConfig} />;
        }
        return (
            <div style={{ color: "var(--text-3)", padding: 40, textAlign: "center" }}>
                {t("loading")}
            </div>
        );
    }

    if (section === "player")
        return <PlayerSection cfg={cfg} update={update} addToast={addToast} />;
    if (section === "version-prefer")
        return <VersionPreferSection cfg={cfg} update={update} />;
    if (section === "network") return <NetworkSection cfg={cfg} update={update} />;
    if (section === "bangumi")
        return (
            <BangumiSection
                cfg={cfg}
                update={update}
                addToast={addToast}
                pendingMappingJump={pendingMappingJump}
                onConsumeMappingJump={onConsumeMappingJump}
            />
        );
    if (section === "trakt")
        return (
            <TraktSection
                cfg={cfg}
                update={update}
                addToast={addToast}
                reloadConfig={loadConfig}
            />
        );
    if (section === "download") return <DownloadSection cfg={cfg} update={update} />;
    if (section === "system")
        return (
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
    return null;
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
                    onCommit={(v) => update("dev", "completion_percent", v)}
                    onClamp={() => addToast(t("pl_completion_percent_invalid"), true)}
                />
                <NumberRow
                    label={t("pl_resume_rewind_sec")}
                    desc={t("pl_resume_rewind_sec_desc")}
                    value={cfg.resume_rewind_sec ?? 2}
                    min={0}
                    max={60}
                    onCommit={(v) => update("dev", "resume_rewind_sec", v)}
                    onClamp={() => addToast(t("pl_resume_rewind_sec_invalid"), true)}
                />
                <SelectRow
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

function VersionPreferSection({
    cfg,
    update,
}: {
    cfg: ConfigDto;
    update: (s: string, k: string, v: unknown) => void;
}) {
    const t = useI18n();
    return (
        <>
            <div className="settings-group-title" style={{ marginTop: 0 }}>
                {t("vp_priority")}
            </div>
            <div className="settings-group">
                <TagListRow
                    label={t("vp_keywords")}
                    desc={t("vp_keywords_desc")}
                    tags={cfg.version_prefer}
                    placeholder={t("vp_keywords_placeholder")}
                    onAdd={(tag) =>
                        update("dev", "version_prefer", [...cfg.version_prefer, tag])
                    }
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
                    label={t("vp_sub_priority")}
                    desc={t("vp_sub_priority_desc")}
                    tags={cfg.subtitle_priority}
                    placeholder={t("vp_sub_priority_placeholder")}
                    onAdd={(tag) =>
                        update("dev", "subtitle_priority", [
                            ...cfg.subtitle_priority,
                            tag,
                        ])
                    }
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
                    label={t("vp_sub_extract")}
                    desc={t("vp_sub_extract_desc")}
                    tags={cfg.sub_extract_priority}
                    placeholder={t("vp_sub_extract_placeholder")}
                    onAdd={(tag) =>
                        update("dev", "sub_extract_priority", [
                            ...cfg.sub_extract_priority,
                            tag,
                        ])
                    }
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
                    onCommit={(v) => update("playlist", "item_limit", v)}
                />
                <TextareaRow
                    label={t("vp_filter")}
                    desc={t("vp_filter_desc")}
                    value={cfg.version_filter}
                    placeholder={t("vp_filter_placeholder")}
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

function NetworkSection({
    cfg,
    update,
}: {
    cfg: ConfigDto;
    update: (s: string, k: string, v: unknown) => void;
}) {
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
                    label={t("net_redirect_hosts")}
                    desc={t("net_redirect_hosts_desc")}
                    tags={cfg.redirect_check_host}
                    placeholder="cdn.example.com"
                    onAdd={(h) =>
                        update("dev", "redirect_check_host", [
                            ...cfg.redirect_check_host,
                            h,
                        ])
                    }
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
    onConfigRestored: () => Promise<void>;
}) {
    const t = useI18n();
    const [busy, setBusy] = useState(false);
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

    const refreshBackups = useCallback(async () => {
        try {
            const list = await invoke<BackupEntry[]>("list_config_backups");
            setBackups(list);
        } catch {
            setBackups([]);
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
        try {
            await invoke("edit_config");
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        }
    };

    const handleRestart = async () => {
        setBusy(true);
        try {
            const port = await invoke<number>("restart_server");
            addToast(t("toast_restarted", { port }));
            await onConfigRestored();
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        } finally {
            setBusy(false);
        }
    };

    const handleBackup = async () => {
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
        } finally {
            setBusy(false);
        }
    };

    const doDelete = async (path: string) => {
        try {
            await invoke("delete_config_backup", { path });
            await refreshBackups();
        } catch (e) {
            addToast(mapBackendError(e, t), true);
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
        } finally {
            setBusy(false);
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
                        <button className="btn" onClick={() => void handleEditConfig()}>
                            {t("ov_edit_config")}
                        </button>
                    </div>
                </div>
                <ButtonRow
                    label={t("ov_restart")}
                    desc={t("ov_restart_desc")}
                    button={t("ov_restart")}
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
                    disabled={busy}
                    onClick={() => void handleBackup()}
                />
                <div
                    className="row"
                    style={{ flexDirection: "column", alignItems: "stretch" }}
                >
                    <div
                        className="row-label"
                        style={{
                            display: "flex",
                            flexDirection: "row",
                            justifyContent: "space-between",
                            alignItems: "center",
                            cursor: "pointer",
                            width: "100%",
                        }}
                        onClick={() => setExpanded((v) => !v)}
                    >
                        <div>
                            <div>{t("cfg_backup_list")}</div>
                            <div className="row-desc">
                                {t("cfg_backup_list_desc", { count: backups.length })}
                            </div>
                        </div>
                        <span className="cache-size">{expanded ? "▾" : "▸"}</span>
                    </div>
                    {expanded && (
                        <div
                            style={{
                                marginTop: 10,
                                display: "flex",
                                flexDirection: "column",
                                gap: 8,
                            }}
                        >
                            {backups.length === 0 && (
                                <div className="row-desc">{t("cfg_backup_empty")}</div>
                            )}
                            {backups.map((b) => (
                                <div
                                    key={b.path}
                                    style={{
                                        display: "flex",
                                        justifyContent: "space-between",
                                        alignItems: "center",
                                        gap: 12,
                                        padding: "8px 12px",
                                        background: "var(--bg)",
                                        borderRadius: 8,
                                    }}
                                >
                                    <div style={{ minWidth: 0 }}>
                                        <div
                                            className="code"
                                            style={{
                                                fontSize: 12,
                                                overflow: "hidden",
                                                textOverflow: "ellipsis",
                                                whiteSpace: "nowrap",
                                            }}
                                        >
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
                                            disabled={busy}
                                            onClick={() => setRestoreTarget(b)}
                                        >
                                            {t("cfg_restore")}
                                        </button>
                                        <button
                                            className="btn btn-danger"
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
                    disabled={busy}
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
    const [pathValid, setPathValid] = useState<boolean | null>(
        cfg.download_dir ? true : null,
    );
    const [defaultDir, setDefaultDir] = useState("");
    const debounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);

    useEffect(() => {
        void invoke<string>("default_download_dir").then(setDefaultDir);
    }, []);

    const validatePath = useCallback(async (p: string) => {
        if (!p.trim()) {
            setPathValid(null);
            return;
        }
        const exists = await invoke<boolean>("path_exists", { path: p });
        setPathValid(exists);
    }, []);

    const handleChange = (p: string) => {
        setLocal(p);
        if (debounceRef.current) clearTimeout(debounceRef.current);
        debounceRef.current = setTimeout(() => void validatePath(p), 400);
    };

    const commit = (val: string) => {
        update("gui", "download_dir", val || null);
    };

    const handlePick = async () => {
        const picked = await invoke<string | null>("pick_folder");
        if (picked) {
            setLocal(picked);
            setPathValid(true);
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

    const refreshCacheSize = useCallback(async () => {
        try {
            const size = await invoke<number>("get_cache_size");
            setCacheSize(size);
        } catch {
            setCacheSize(null);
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

    const doCheckUpdate = async () => {
        setChecking(true);
        setUpdateResult(null);
        try {
            // The automatic-check cooldown lives in the backend
            // (startup check + persisted stamp); a manual check here
            // is a plain invoke.
            const info = await invoke<UpdateInfo>("check_update");
            setUpdateResult(info);
        } catch (e) {
            addToast(mapUpdateError(e, t) ?? t("cfg_update_check_failed"), true);
        } finally {
            setChecking(false);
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
                <SelectRow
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
                    options={[
                        { value: "kiseki", label: t("sys_ui_style_kiseki") },
                        { value: "classic", label: t("sys_ui_style_classic") },
                        { value: "charcoal", label: t("sys_ui_style_charcoal") },
                        { value: "slate", label: t("sys_ui_style_slate") },
                        { value: "vesper", label: "Vesper" },
                        { value: "github-dark", label: "GitHub Dark" },
                        { value: "vscode", label: "VS Code Dark+" },
                        { value: "one-dark", label: "One Dark Pro" },
                        { value: "tokyo-night", label: "Tokyo Night" },
                        { value: "catppuccin", label: "Catppuccin Mocha" },
                        { value: "dracula", label: "Dracula" },
                        { value: "everforest", label: "Everforest" },
                        { value: "nord", label: "Nord" },
                    ]}
                    onChange={(v) => onDisplayChange({ uiStyle: v as UiStyle })}
                />
                <SelectRow
                    label={t("sys_nav_style")}
                    desc={t("sys_nav_style_desc")}
                    value={display.navStyle ?? "boxed"}
                    options={[
                        { value: "boxed", label: t("sys_nav_style_boxed") },
                        { value: "flat", label: t("sys_nav_style_flat") },
                    ]}
                    onChange={(v) =>
                        onDisplayChange({ navStyle: v as DisplaySettings["navStyle"] })
                    }
                />
                <SelectRow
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
                <SelectRow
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
                                    onClick={() => void doInstallUpdate()}
                                >
                                    {t("cfg_update_install")}
                                </button>
                            )}
                            <button
                                className="update-result-close"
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
) {
    const [busy, setBusy] = useState(false);
    const [testing, setTesting] = useState(false);
    const [confirmRefresh, setConfirmRefresh] = useState(false);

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
        setBusy(true);
        try {
            const result = await invoke<string>(refreshCmd);
            addToast(
                result === "AUTH_OPENED"
                    ? t("sync_authorize_opened")
                    : t("sync_auth_valid"),
            );
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        } finally {
            setBusy(false);
        }
    };

    const doTest = async () => {
        // Incomplete config: point the user at the missing fields before any
        // network round-trip.
        if (!isComplete) {
            addToast(t("sync_incomplete"), true);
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
                        value={local}
                        placeholder={placeholder ?? ""}
                        autoComplete="off"
                        spellCheck={false}
                        onChange={(e) => setLocal(e.target.value)}
                        onBlur={() => {
                            if (local !== value) onCommit(local);
                        }}
                        onKeyDown={(e) => {
                            if (e.key === "Enter") (e.target as HTMLInputElement).blur();
                        }}
                    />
                    <button
                        type="button"
                        className="token-reveal"
                        title={t("field_reveal")}
                        aria-label={t("field_reveal")}
                        aria-pressed={reveal}
                        onClick={() => setReveal((v) => !v)}
                    >
                        <EyeIcon open={reveal} />
                    </button>
                </div>
                <button type="button" className="btn" disabled={testing} onClick={onTest}>
                    {testing ? t("sync_testing") : t("bgm_test_short")}
                </button>
                <button
                    type="button"
                    className="btn btn-icon"
                    title={t("sync_refresh")}
                    aria-label={t("sync_refresh")}
                    disabled={busy}
                    onClick={onRefresh}
                >
                    <IconRefresh spinning={busy} />
                </button>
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

/** Parse `@GroupName@<dsl>` → {group, mapping}. Default group is `#`. */
function parseMappingEntry(raw: string): { group: string; mapping: string } {
    const m = /^@([^@]*)@(.+)$/.exec(raw);
    if (m) return { group: m[1] || "#", mapping: m[2] };
    return { group: "#", mapping: raw };
}

/** Encode back to storage format. Group `#` → bare mapping, others → `@Group@mapping`. */
function fmtMappingEntry(group: string, mapping: string): string {
    if (!group || group === "#") return mapping;
    return `@${group}@${mapping}`;
}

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

/** Per-group add-row — owns its own input/error/checking state. */
function GroupAddRow({
    allExisting,
    onAdd,
    pendingJump,
    onConsumeJump,
}: {
    allExisting: string[];
    onAdd: (canonical: string) => void;
    pendingJump?: MappingJumpIntent | null;
    onConsumeJump?: (seq: number) => void;
}) {
    const t = useI18n();
    const [input, setInput] = useState(() => pendingJump?.prefill ?? "");
    const [error, setError] = useState<string | null>(null);
    const [checking, setChecking] = useState(false);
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
        const line = input.trim();
        if (!line) {
            setError(t("map_err_empty"));
            return;
        }
        setChecking(true);
        setError(null);
        try {
            const canonical = await invoke<string>("validate_bangumi_mapping", {
                line,
                existing: allExisting,
            });
            onAdd(canonical);
            setInput("");
        } catch (code) {
            const key = (typeof code === "string" ? code : "map_err_format") as I18nKey;
            setError(t(key));
        } finally {
            setChecking(false);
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
                        if (e.key === "Enter") void handleAdd();
                    }}
                />
                <button
                    className="btn btn-primary map-check"
                    disabled={checking}
                    onClick={() => void handleAdd()}
                >
                    {t("map_check")}
                </button>
            </div>
            {error && <div className="map-error">{error}</div>}
        </>
    );
}

/** Grouped, reorderable list of provider→Bangumi subject mappings. */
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
    onUpdate: (newItems: string[]) => void;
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
    const [exportBusy, setExportBusy] = useState(false);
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
        idx: number;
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
            onUpdate(flat);
        },
        [onUpdate],
    );

    const handleRemove = (groupName: string, idx: number) => {
        setDeleteItemTarget({ groupName, idx });
    };

    const handleCopy = (text: string, key: string) => {
        void navigator.clipboard.writeText(text).then(() => {
            setCopiedKey(key);
            setTimeout(() => setCopiedKey((k) => (k === key ? null : k)), 1500);
        });
    };

    const doRemoveItem = () => {
        if (!deleteItemTarget) return;
        const { groupName, idx } = deleteItemTarget;
        setDeleteItemTarget(null);
        const cur = getGroupMappings(groupName);
        const next = cur.filter((_, i) => i !== idx);
        const newGroups = groups
            .map((g) => (g.name === groupName ? { ...g, mappings: next } : g))
            .filter((g) => g.mappings.length > 0);
        save(newGroups);
        if (groupName !== "#" && next.length === 0) {
            setExtraGroups((prev) =>
                prev.includes(groupName) ? prev : [...prev, groupName],
            );
        }
    };

    // Drag start: record source group + index.
    const startMapDrag = (e: React.PointerEvent, group: string, idx: number) => {
        if (
            (e.target as HTMLElement).closest(".map-item-remove") ||
            (e.target as HTMLElement).closest(".map-item-copy")
        )
            return;
        e.preventDefault();
        const item: MapDragItem = {
            group,
            idx,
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
        const onMove = (e: PointerEvent) => {
            const d = mapDragRef.current;
            if (!d) return;
            setDragDelta({ x: e.clientX - d.startX, y: e.clientY - d.startY });
            setOverTarget(mapTargetAtPoint(e.clientX, e.clientY));
        };
        const onUp = (e: PointerEvent) => {
            const d = mapDragRef.current;
            if (!d) {
                setDragItem(null);
                setOverTarget(null);
                setDragDelta({ x: 0, y: 0 });
                return;
            }
            const target = mapTargetAtPoint(e.clientX, e.clientY);
            if (target) {
                const srcMappings =
                    groups.find((g) => g.name === d.group)?.mappings ?? [];
                if (target.group === d.group && target.idx !== d.idx) {
                    // Reorder within the same group.
                    const next = [...srcMappings];
                    const [moved] = next.splice(d.idx, 1);
                    next.splice(target.idx, 0, moved);
                    save(
                        groups.map((g) =>
                            g.name === d.group ? { ...g, mappings: next } : g,
                        ),
                    );
                } else if (target.group !== d.group) {
                    // Cross-group move.
                    const dstMappings =
                        groups.find((g) => g.name === target.group)?.mappings ?? [];
                    const movedItem = srcMappings[d.idx];
                    const newSrc = srcMappings.filter((_, i) => i !== d.idx);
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

                    if (d.group !== "#" && newSrc.length === 0) {
                        setExtraGroups((prev) =>
                            prev.includes(d.group) ? prev : [...prev, d.group],
                        );
                    }
                    setExtraGroups((prev) => prev.filter((n) => n !== target.group));
                    save(newGroups);
                }
            }
            mapDragRef.current = null;
            setDragItem(null);
            setOverTarget(null);
            setDragDelta({ x: 0, y: 0 });
        };
        window.addEventListener("pointermove", onMove);
        window.addEventListener("pointerup", onUp);
        window.addEventListener("pointercancel", onUp);
        return () => {
            window.removeEventListener("pointermove", onMove);
            window.removeEventListener("pointerup", onUp);
            window.removeEventListener("pointercancel", onUp);
        };
    }, [dragItem, groups, save]);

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
        save(newGroups);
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
        setDeleteGroupTarget(null);
        if (!name) return;
        save(groups.filter((g) => g.name !== name));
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
        setExportBusy(true);
        try {
            const ok = await invoke<boolean>("export_bangumi_map");
            if (ok) addToast(t("map_export_done"));
        } catch (e) {
            addToast(String(e), true);
        } finally {
            setExportBusy(false);
        }
    };

    const handleImport = async () => {
        setImportBusy(true);
        try {
            const result = await invoke<{
                subject_map: string[];
                added: number;
                replaced: number;
            } | null>("import_bangumi_map", { preferImported });
            if (result) {
                onUpdate(result.subject_map);
                addToast(
                    t("map_import_done", {
                        added: result.added,
                        replaced: result.replaced,
                    }),
                );
            }
        } catch (e) {
            addToast(String(e), true);
        } finally {
            setImportBusy(false);
        }
    };

    const handleImportUrl = async () => {
        const trimmed = urlInput.trim();
        if (!trimmed) return;
        setUrlBusy(true);
        try {
            const result = await invoke<{
                subject_map: string[];
                added: number;
                replaced: number;
            }>("import_bangumi_map_url", { url: trimmed, preferImported });
            onUpdate(result.subject_map);
            addToast(
                t("map_import_done", {
                    added: result.added,
                    replaced: result.replaced,
                }),
            );
            setShowUrlInput(false);
            setUrlInput("");
        } catch (e) {
            addToast(String(e), true);
        } finally {
            setUrlBusy(false);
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
                        disabled={exportBusy}
                        onClick={() => void handleExport()}
                    >
                        {t("map_export")}
                    </button>
                    <button
                        className="btn"
                        disabled={importBusy}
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
                            onChange={(e) => setUrlInput(e.target.value)}
                            onKeyDown={(e) => {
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
                            disabled={urlBusy || !urlInput.trim()}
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
                                    onClick={toggleCollapse}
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
                                            title={t("map_group_delete")}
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
                                                        startMapDrag(e, groupName, idx)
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
                                                        title={t("map_copy")}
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
                                                        title={t("map_remove")}
                                                        onClick={() =>
                                                            handleRemove(groupName, idx)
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
                        entry:
                            getGroupMappings(deleteItemTarget.groupName)[
                                deleteItemTarget.idx
                            ] ?? "",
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
    update: (s: string, k: string, v: unknown) => void;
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
    );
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
                <BangumiTokenRow
                    label={t("sys_bangumi_token")}
                    desc={tokenDesc}
                    value={cfg.bangumi_access_token}
                    placeholder={t("sys_bangumi_token_placeholder")}
                    testing={auth.testing}
                    busy={auth.busy}
                    onCommit={(v) => update("bangumi", "access_token", v)}
                    onTest={() => void auth.doTest()}
                    onRefresh={() => void auth.onRefreshClick()}
                />
                <TagListRow
                    label={t("sys_bangumi_host")}
                    desc={t("sys_bangumi_host_desc")}
                    tags={parseHostList(cfg.bangumi_enable_host)}
                    placeholder={t("sys_bangumi_host_placeholder")}
                    onAdd={(tag) =>
                        update(
                            "bangumi",
                            "enable_host",
                            [...parseHostList(cfg.bangumi_enable_host), tag].join(", "),
                        )
                    }
                    onRemove={(i) =>
                        update(
                            "bangumi",
                            "enable_host",
                            parseHostList(cfg.bangumi_enable_host)
                                .filter((_, j) => j !== i)
                                .join(", "),
                        )
                    }
                />
            </div>

            <div className="sec-k">{t("bgm_group_sync")}</div>
            <div className="settings-group">
                <InputRow
                    label={t("sys_bangumi_user")}
                    desc={t("sys_bangumi_user_desc")}
                    value={cfg.bangumi_username}
                    placeholder={t("sys_bangumi_user_placeholder")}
                    mono
                    onCommit={(v) => update("bangumi", "username", v)}
                />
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
                <NumberRow
                    label={t("sys_bangumi_dup_throttle")}
                    desc={t("sys_bangumi_dup_throttle_desc")}
                    value={cfg.bangumi_duplicate_throttle_secs}
                    min={DUP_THROTTLE_MIN}
                    max={DUP_THROTTLE_MAX}
                    disabled={!cfg.bangumi_allow_duplicate}
                    onCommit={(v) => update("bangumi", "duplicate_throttle_secs", v)}
                    onClamp={() => addToast(t("sys_bangumi_dup_throttle_invalid"), true)}
                />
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
                    onConfirm={() => void auth.doRefresh()}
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

/** Account/credential status reported by `get_trakt_account_status`. */
interface TraktAccountStatus {
    has_builtin_client_id: boolean;
    using_custom_client_id: boolean;
    has_effective_client_id: boolean;
    authorized: boolean;
    username: string | null;
}

/** Payload returned by `start_trakt_device_auth`. */
interface TraktDeviceAuthStart {
    user_code: string;
    verification_url: string;
    activation_url: string;
    expires_in: number;
    interval: number;
}

/** Payload of the `trakt-device-auth-status` Tauri event. */
interface TraktDeviceAuthStatus {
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

function writeCachedTraktUsername(username: string | null): void {
    try {
        if (username) localStorage.setItem(TRAKT_USERNAME_CACHE_KEY, username);
        else localStorage.removeItem(TRAKT_USERNAME_CACHE_KEY);
    } catch {
        /* ignore storage failures */
    }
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

function TraktSection({
    cfg,
    update,
    addToast,
    reloadConfig,
}: {
    cfg: ConfigDto;
    update: (s: string, k: string, v: unknown) => void;
    addToast: (msg: string, err?: boolean) => void;
    reloadConfig: () => Promise<void>;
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
    const [invalidClient, setInvalidClient] = useState(false);
    const authGenRef = useRef(0);

    // Latest `has_builtin_client_id`, readable from async handlers without
    // re-subscribing the device-auth event listener every time the account
    // status refreshes.
    const hasBuiltinRef = useRef(true);
    useEffect(() => {
        hasBuiltinRef.current = acct?.has_builtin_client_id !== false;
    }, [acct]);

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
        try {
            const status = await invoke<TraktAccountStatus>("get_trakt_account_status", {
                refresh,
            });
            setAcct(status);
            if (status.authorized) {
                if (status.username) {
                    writeCachedTraktUsername(status.username);
                    setCachedUsername(status.username);
                }
            } else {
                writeCachedTraktUsername(null);
                setCachedUsername(null);
            }
            // No compile-time built-in Client ID: surface the manual fields.
            if (!status.has_builtin_client_id) setAdvancedOpen(true);
        } catch {
            /* ignore: older backend without the command */
        }
    }, []);

    useEffect(() => {
        const init = setTimeout(() => void refreshAccount(), 0);
        return () => clearTimeout(init);
    }, [refreshAccount]);

    // Device-code flow result arrives on a Tauri event from the backend poll.
    // Leaving this page does not cancel the backend poll: the user may finish
    // browser approval after switching tabs, and returning later reflects the
    // saved account status via get_trakt_account_status.
    useEffect(() => {
        let cancelled = false;
        let unlisten: (() => void) | undefined;
        listen<TraktDeviceAuthStatus>("trakt-device-auth-status", (event) => {
            const payload = event.payload;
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
            setStarting(false);
            setAwaiting(false);
            setDeviceCode(null);
            if (payload.status === "cancelled") {
                authGenRef.current += 1;
                return;
            }
            if (payload.status === "authorized") {
                setInvalidClient(false);
                if (payload.username) {
                    writeCachedTraktUsername(payload.username);
                    setCachedUsername(payload.username);
                }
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
    }, [addToast, t, refreshAccount, invalidClientToast]);

    const startLogin = useCallback(async () => {
        if (awaiting || starting) return;
        const gen = ++authGenRef.current;
        setStarting(true);
        setInvalidClient(false);
        try {
            const start = await invoke<TraktDeviceAuthStart>("start_trakt_device_auth");
            if (gen !== authGenRef.current) return;
            setDeviceCode(start.user_code);
            setAwaiting(true);
            addToast(t("trakt_login_opened"));
        } catch (e) {
            if (gen !== authGenRef.current) return;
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
            if (gen === authGenRef.current) setStarting(false);
        }
    }, [awaiting, starting, addToast, t, invalidClientToast]);

    const cancelLogin = useCallback(async () => {
        authGenRef.current += 1;
        setStarting(false);
        setAwaiting(false);
        setDeviceCode(null);
        try {
            await invoke("cancel_trakt_device_auth");
        } catch {
            /* ignore */
        }
    }, []);

    const copyCode = useCallback(async () => {
        if (!deviceCode) return;
        try {
            await navigator.clipboard.writeText(deviceCode);
            addToast(t("trakt_code_copied"));
        } catch {
            addToast(t("sys_trakt_setup_copy_failed"), true);
        }
    }, [deviceCode, addToast, t]);

    const switchToBuiltin = useCallback(async () => {
        if (switching || awaiting || starting) return;
        // The custom credentials are about to be replaced: invalidate any
        // in-flight device-code poll and drop the waiting UI first so a stale
        // result can neither land on the new credentials nor leave the panel
        // stuck in the "waiting for browser" state.
        authGenRef.current += 1;
        setStarting(false);
        setAwaiting(false);
        setDeviceCode(null);
        setInvalidClient(false);
        setSwitching(true);
        try {
            await invoke("switch_trakt_to_builtin");
            // The backend already cleared the custom credentials and reloaded
            // the config; re-read it instead of issuing redundant writes.
            await reloadConfig();
            setInvalidClient(false);
            addToast(t("trakt_switched_builtin"));
            await refreshAccount();
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        } finally {
            setSwitching(false);
        }
    }, [
        switching,
        awaiting,
        starting,
        reloadConfig,
        addToast,
        t,
        refreshAccount,
    ]);

    const testAuth = useCallback(async () => {
        if (testing) return;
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
            setTesting(false);
        }
    }, [testing, addToast, t, refreshAccount]);

    // Until the local account status lands, trust the local token file
    // reported by `get_config` (plus the cached username) so an
    // already-connected user never sees the "登录 Trakt" button flash.
    const authorized =
        acct === null
            ? cfg.trakt_token_present === true || cachedUsername !== null
            : acct.authorized === true;
    const displayUsername =
        authorized && acct?.authorized !== false
            ? (acct?.username ?? cachedUsername)
            : null;
    const connectedLabel = displayUsername
        ? t("trakt_connected_user", { username: displayUsername })
        : t("trakt_connected");

    return (
        <>
            <div className="settings-group">
                {/* One-click Trakt connection */}
                <div className="row">
                    <div className="row-label">
                        <div>{t("sys_trakt_connection")}</div>
                        <div className="row-desc">
                            {authorized ? connectedLabel : t("trakt_not_connected_title")}
                        </div>
                    </div>
                    <div className="row-control">
                        {awaiting ? (
                            <>
                                <button type="button" className="btn" disabled>
                                    {t("trakt_login_waiting")}
                                </button>
                                <button
                                    type="button"
                                    className="btn-text"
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
                                    disabled={starting}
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
                            <button
                                type="button"
                                className="btn btn-ink"
                                title={t("trakt_not_connected_desc")}
                                disabled={starting}
                                onClick={() => void startLogin()}
                            >
                                {t("trakt_login")}
                            </button>
                        )}
                    </div>
                </div>

                <ToggleRow
                    label={t("sys_trakt_enabled")}
                    desc={t("sys_trakt_enabled_desc")}
                    checked={cfg.trakt_enabled}
                    onChange={(v) => update("trakt", "enabled", v)}
                />
                <TagListRow
                    label={t("sys_trakt_host")}
                    desc={t("sys_trakt_host_desc")}
                    tags={parseHostList(cfg.trakt_enable_host)}
                    placeholder={t("sys_trakt_host_placeholder")}
                    onAdd={(tag) =>
                        update(
                            "trakt",
                            "enable_host",
                            [...parseHostList(cfg.trakt_enable_host), tag].join(", "),
                        )
                    }
                    onRemove={(i) =>
                        update(
                            "trakt",
                            "enable_host",
                            parseHostList(cfg.trakt_enable_host)
                                .filter((_, j) => j !== i)
                                .join(", "),
                        )
                    }
                />

                {awaiting && deviceCode && (
                    <button
                        type="button"
                        className="btn-text dim trakt-code-hint"
                        onClick={() => void copyCode()}
                    >
                        {t("trakt_login_code_hint", { code: deviceCode })}
                    </button>
                )}

                {acct?.using_custom_client_id && (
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
                        {acct.has_builtin_client_id && (
                            <div className="row-control">
                                <button
                                    type="button"
                                    className="btn-text"
                                    disabled={switching || awaiting || starting}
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
                <NumberRow
                    label={t("sys_trakt_dup_throttle")}
                    desc={t("sys_trakt_dup_throttle_desc")}
                    value={cfg.trakt_duplicate_throttle_secs}
                    min={DUP_THROTTLE_MIN}
                    max={DUP_THROTTLE_MAX}
                    disabled={!cfg.trakt_allow_duplicate}
                    onCommit={(v) => update("trakt", "duplicate_throttle_secs", v)}
                    onClamp={() => addToast(t("sys_trakt_dup_throttle_invalid"), true)}
                />
            </div>

            {/* Advanced: custom Trakt API application */}
            <div className="settings-group">
                <div
                    className="row"
                    style={{ cursor: "pointer" }}
                    onClick={() => setAdvancedOpen((v) => !v)}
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
                            onCommit={(v) => {
                                // Changing the Client ID invalidates the token
                                // and aborts any device-auth poll backend-side.
                                authGenRef.current += 1;
                                setStarting(false);
                                setAwaiting(false);
                                setDeviceCode(null);
                                setInvalidClient(false);
                                Promise.resolve(update("trakt", "client_id", v)).finally(
                                    () => {
                                        void refreshAccount();
                                    },
                                );
                            }}
                        />
                        <InputRow
                            label={t("sys_trakt_secret")}
                            desc={t("sys_trakt_secret_desc")}
                            value={cfg.trakt_client_secret}
                            placeholder={t("sys_trakt_secret_placeholder")}
                            mono
                            onCommit={(v) => update("trakt", "client_secret", v)}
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
