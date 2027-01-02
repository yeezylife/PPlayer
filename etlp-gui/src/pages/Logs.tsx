import {
    memo,
    useState,
    useEffect,
    useLayoutEffect,
    useRef,
    useCallback,
    useDeferredValue,
    useMemo,
} from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { useI18n } from "../i18n";
import { useWindowActivity } from "../hooks/useWindowActivity";
import { suppressNextFocusRegainStale } from "./settings/gatePlumbing";
import { mapBackendError } from "./settings/types";
import { maskSensitive } from "../logMask";
import {
    appendCappedLogLines,
    createLogLoadGuard,
    isNearLogBottom,
    isSameLogBufferIdentity,
    logAppendCap,
    logBufferIdentity,
    logCursorAfterAppendTrim,
    planOlderLogPage,
    prependCappedLogLines,
} from "./logLoadLogic";

interface LogResponse {
    lines: string[];
    /** Absolute byte offsets where each line starts (optional on older backend). */
    offsets?: number[];
    next_bytes: number;
}
interface TailResponse {
    lines: string[];
    offsets?: number[];
    start_bytes: number;
    next_bytes: number;
}
interface BeforeResponse {
    lines: string[];
    offsets?: number[];
    start_bytes: number;
}

// Per-line cache for display-only masking and filtering so live appends do not
// recompute unchanged resident lines.
interface LineDisplayCache {
    masked?: string;
    filterNeedle?: string;
    filterAnon?: boolean;
    filterMatch?: boolean;
}
interface LogPaths {
    app_log: string;
    mpv_log: string | null;
}
interface LogClearFailure {
    code?: string;
    stage?: string;
    kind?: string;
    message?: string;
    elevated_error?: string;
    diagnostic?: {
        path?: string;
    };
}
export type LogSource = "app" | "mpv";

// localStorage key holding the last user-picked mpv log path, so a manual
// choice is remembered and preferred over the config default on next launch.
const MPV_CUSTOM_KEY = "logs_mpv_custom_path";

// Adaptive live-tail backoff: stays responsive while logs arrive and relaxes
// during idle periods to avoid unnecessary metadata IPC.
const LOG_POLL_BACKOFF_STEPS_MS = [800, 1500, 3000, 5000] as const;

function nextLogPollDelayMs(idleStreak: number): number {
    const idx = Math.min(Math.max(0, idleStreak), LOG_POLL_BACKOFF_STEPS_MS.length - 1);
    return LOG_POLL_BACKOFF_STEPS_MS[idx];
}
// One page = newest 200 lines; older pages are fetched on scroll-up.
const PAGE_SIZE = 200;
// Caps on rendered lines so the DOM stays bounded even after live tailing
// and several older pages (see logLoadLogic.ts). While pinned to the
// bottom, live appends trim the oldest end back to MAX_LINES. While
// scrolled up reading, appends must not trim under the reader — the
// viewport would jump by the trimmed height — so the buffer may grow to
// the separate HARD_MAX_LINES bound, and only there does trimming resume.
// Older-page prepends (a scrolled-up activity) may grow the buffer
// to HARD_MAX_LINES (the pre-port scroll-up reach): the request is sized to the
// room left, and a live append landing mid-load shrinks what of the
// page may enter — see planOlderLogPage for how the paging cursor
// stays exact instead of skipping the lines that no longer fit.
const MAX_LINES = 3000;
const HARD_MAX_LINES = MAX_LINES * 2;

/**
 * One buffered log row. `id` is assigned once when the row enters
 * the buffer and never reused, so React keys (and the memoized
 * line view) track the row itself through prepends and cap
 * trims — an index key would shift every row onto its
 * neighbour's component on each older page, re-parsing the
 * whole buffer.
 */
interface LogEntry {
    id: number;
    raw: string;
    /**
     * Absolute byte offset where the line starts, when the
     * backend reported one. An append trim drops the oldest
     * rows; the paging cursor advances to the surviving top
     * row's offset (logCursorAfterAppendTrim) instead of
     * jumping the trimmed span or dying with it.
     */
    offset?: number;
}

// Module-level WeakMap keyed by resident entry objects (upstream
// display cache, keyed on the local entry identity instead of an
// offset key); entries are collected when lines are evicted or
// the view unmounts.
const lineDisplayCache = new WeakMap<LogEntry, LineDisplayCache>();

// Parse a tracing/log4rs formatted line.
// Expected formats:
//   2026-06-19T12:34:56.789Z  INFO etlp: message
//   2026-06-19T12:34:56  INFO message
//   [INFO]  message
//   plain raw text
interface ParsedLine {
    time: string;
    level: "info" | "warn" | "error" | "debug" | "trace" | "raw";
    content: string;
}

function parseLogClearFailure(error: unknown): LogClearFailure | null {
    if (typeof error !== "string") return null;
    try {
        const parsed = JSON.parse(error) as LogClearFailure;
        return parsed.code === "LOG_CLEAR_FAILED" ? parsed : null;
    } catch {
        return null;
    }
}

function parseLine(raw: string): ParsedLine {
    // ISO timestamp + level
    const m1 = raw.match(
        /^(\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2})(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})?\s+(INFO|WARN|ERROR|DEBUG|TRACE)\s+(.*)$/i,
    );
    if (m1) {
        return {
            time: m1[1].replace("T", " "),
            level: m1[2].toLowerCase() as ParsedLine["level"],
            content: m1[3],
        };
    }

    // [LEVEL] format
    const m2 = raw.match(/^\s*\[(INFO|WARN|ERROR|DEBUG|TRACE)\]\s*(.*)$/i);
    if (m2) {
        return {
            time: "",
            level: m2[1].toLowerCase() as ParsedLine["level"],
            content: m2[2],
        };
    }

    // Level keyword anywhere near the start
    const m3 = raw.match(/\b(INFO|WARN|ERROR|DEBUG|TRACE)\b(.*)$/i);
    if (m3) {
        return {
            time: "",
            level: m3[1].toLowerCase() as ParsedLine["level"],
            content: m3[2].trim() || raw,
        };
    }

    return { time: "", level: "raw", content: raw };
}

const LogLineView = memo(function LogLineView({ id, raw }: { id: number; raw: string }) {
    const p = parseLine(raw);
    if (p.level === "raw") {
        return (
            <div className="log-line" data-log-id={id}>
                <span className="log-content">{raw}</span>
            </div>
        );
    }
    return (
        <div className="log-line" data-log-id={id}>
            {p.time && <span className="log-time">{p.time.slice(11)}</span>}
            <span className={`log-badge log-badge-${p.level}`}>
                {p.level.toUpperCase()}
            </span>
            <span className={`log-content ${p.level}`}>{p.content}</span>
        </div>
    );
});

function CopyGlyph() {
    return (
        <svg
            className="ico"
            viewBox="0 0 16 16"
            width="12"
            height="12"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.5"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
            focusable="false"
        >
            <rect x="5.5" y="5.5" width="8" height="8" rx="1.4" />
            <path d="M10.5 5.5V3.8A1.3 1.3 0 0 0 9.2 2.5H3.8A1.3 1.3 0 0 0 2.5 3.8v5.4a1.3 1.3 0 0 0 1.3 1.3h1.7" />
        </svg>
    );
}

export default function Logs({
    active,
    source = "app",
    onSourceChange,
    addToast,
    onLogActivity,
}: {
    active: boolean;
    /** Active log source, driven by the persistent page sub-nav. */
    source?: LogSource;
    onSourceChange?: (source: LogSource) => void;
    addToast: (message: string, error?: boolean) => void;
    /** Reports that the viewer just received appended lines (activity signal). */
    onLogActivity?: () => void;
}) {
    const t = useI18n();
    const { minimized, documentVisible } = useWindowActivity();
    // The viewer is on screen only while its tab is active and
    // the window is visible and unminimized. While hidden
    // (keep-alive `display: none`, tray, minimized) layout
    // metrics read as zero, so scroll writes would clamp
    // `scrollTop` to the top and scroll reads would misjudge
    // the reader's position: every scroll write/read below is
    // gated on this, and becoming visible again re-applies the
    // pending auto-scroll / prepend restore.
    const viewerVisible = active && documentVisible && !minimized;
    const viewerVisibleRef = useRef(viewerVisible);
    useLayoutEffect(() => {
        viewerVisibleRef.current = viewerVisible;
    }, [viewerVisible]);
    const [lines, setLines] = useState<LogEntry[]>([]);
    const [autoScroll, setAutoScroll] = useState(true);
    const [filter, setFilter] = useState("");
    // Display-only anonymous mode; persisted so it survives a tab switch.
    const [anon, setAnon] = useState(() => localStorage.getItem("logs_anon") === "1");
    const [paths, setPaths] = useState<LogPaths | null>(null);
    const [loadingOlder, setLoadingOlder] = useState(false);
    const [hasOlder, setHasOlder] = useState(false);
    // Bumped by a successful clear to restart the init/poll
    // effect: the reset buffer is uninitialized, so the tail page
    // must reload (with its cursors) instead of the poll pulling
    // the whole file from byte 0 with paging dead at oldest = 0.
    const [reloadNonce, setReloadNonce] = useState(0);
    const [clearing, setClearing] = useState(false);
    const [confirmClear, setConfirmClear] = useState(false);
    const [copyingDiag, setCopyingDiag] = useState(false);
    // A user-picked mpv log file; falls back to the config-derived default.
    // Restored from localStorage so a manual pick survives a restart and keeps
    // priority over the default until the user resets it.
    const [mpvCustomPath, setMpvCustomPath] = useState<string | null>(
        () => localStorage.getItem(MPV_CUSTOM_KEY) || null,
    );
    // Bumped by every pick/reset: identity for the remembered
    // pick, so the stale-file check below cannot delete a newer
    // pick (even of the same path) when it resolves late.
    const mpvPickEpochRef = useRef(0);

    const bodyRef = useRef<HTMLDivElement>(null);
    // Live-tail cursor: byte offset up to which we have appended new lines.
    const posRef = useRef(0);
    // Oldest loaded byte offset (where the next older page ends); 0 = at
    // head, -1 = paging invalidated (rotation / unnameable trim top).
    const oldestRef = useRef(0);
    // True until the very first tail page has been loaded for this source.
    const initializedRef = useRef(false);
    // React state is too slow as a re-entry guard for scroll storms. Keep a
    // synchronous gate so high-frequency wheel events cannot queue many
    // read_log_before IPC calls before `loadingOlder` renders.
    const loadingOlderRef = useRef(false);
    // Shared epoch + tail in-flight guard for every read racing the
    // buffer (initial page, live poll, older pages): a source switch
    // or a clear invalidates it, so a read started against the old
    // buffer discards its rows and cursor instead of appending them
    // to the new one (see logLoadLogic.ts).
    const loadGuardRef = useRef(createLogLoadGuard());
    // Monotonic row-id source, never reset: ids stay unique
    // across source switches and clears, so a row from the new
    // buffer can never inherit a dead row's component.
    const lineIdRef = useRef(0);
    const assignEntries = useCallback(
        (rawLines: readonly string[], offsets?: readonly number[]): LogEntry[] => {
            // Trust offsets only as a complete parallel array; a
            // partial one would misname rows and corrupt the
            // paging cursor a trim later advances from them.
            const usable =
                offsets !== undefined && offsets.length === rawLines.length
                    ? offsets
                    : undefined;
            return rawLines.map((raw, i) => ({
                id: ++lineIdRef.current,
                raw,
                offset: usable?.[i],
            }));
        },
        [],
    );
    const scrollRafRef = useRef<number | null>(null);
    const prependScrollRafRef = useRef<number | null>(null);
    // Metrics captured at scroll-event time (while visible), so
    // a frame landing after the viewer hides still judges the
    // reader's position from real values, not zeroed ones.
    const scrollMetricsRef = useRef<{
        scrollHeight: number;
        scrollTop: number;
        clientHeight: number;
    } | null>(null);
    // Prepend anchor restore deferred while hidden; applied on
    // the next visible commit (see the effect below).
    const pendingPrependRestoreRef = useRef<{
        anchorId: string;
        anchorOffset: number;
    } | null>(null);
    const confirmClearTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const wakePollRef = useRef<(() => void) | null>(null);
    // Synchronous mirror of the resident lines: every mutation
    // computes the next buffer from this ref and assigns it before
    // setLines, so capacity checks and prepend planning at apply
    // time see appends that are queued but not yet rendered. A
    // passive-effect mirror would lag a render behind and could
    // regress over a newer queued buffer, dropping its rows while
    // their cursor had already advanced.
    const linesRef = useRef<LogEntry[]>([]);

    // Drop the buffer for a different log file. Invalidating the
    // guard first makes every read still in flight against the old
    // file discard its rows/cursor on resolution; the loading-older
    // flag is reset here because that read's own cleanup only runs
    // while its epoch is current.
    const resetLogBuffer = useCallback(() => {
        loadGuardRef.current.invalidate();
        loadingOlderRef.current = false;
        posRef.current = 0;
        oldestRef.current = 0;
        initializedRef.current = false;
        linesRef.current = [];
        if (prependScrollRafRef.current !== null) {
            cancelAnimationFrame(prependScrollRafRef.current);
            prependScrollRafRef.current = null;
        }
        pendingPrependRestoreRef.current = null;
        setLines([]);
        setHasOlder(false);
        setLoadingOlder(false);
    }, []);

    const resetConfirmClear = useCallback(() => {
        if (confirmClearTimerRef.current !== null) {
            clearTimeout(confirmClearTimerRef.current);
            confirmClearTimerRef.current = null;
        }
        setConfirmClear(false);
    }, []);

    useEffect(() => {
        invoke<LogPaths>("get_log_paths")
            .then(setPaths)
            .catch(() => {});
    }, []);

    // Drop a remembered pick whose file has since been deleted or rotated away,
    // so the view falls back to the default mpv log instead of a dead path.
    useEffect(() => {
        const saved = localStorage.getItem(MPV_CUSTOM_KEY);
        if (!saved) return;
        const epoch = mpvPickEpochRef.current;
        invoke<boolean>("path_exists", { path: saved })
            .then((exists) => {
                // Identity guard: a pick/reset since this check
                // started owns the remembered path now — a late
                // "missing" verdict for the old pick must not
                // delete the new one from storage or state.
                if (
                    !exists &&
                    epoch === mpvPickEpochRef.current &&
                    localStorage.getItem(MPV_CUSTOM_KEY) === saved
                ) {
                    localStorage.removeItem(MPV_CUSTOM_KEY);
                    setMpvCustomPath(null);
                }
            })
            .catch(() => {});
    }, []);

    // The mpv log to read: a user-picked file wins over the config default.
    const effectiveMpvPath = mpvCustomPath ?? paths?.mpv_log ?? null;
    // The mpv path as part of the on-screen buffer's identity:
    // normalized away while the app log is the source, so the
    // default path resolving late (or a remembered pick being
    // dropped) underneath the app view does not reset its
    // buffer, scroll, or cursors, nor restart its poll. Every
    // buffer-identity dependency below keys on this, never on
    // the raw effective path; while mpv is the source it is the
    // effective path, so a real file change still resets.
    const bufferMpvPath = logBufferIdentity(source, effectiveMpvPath).mpvPath;

    // Identity of the buffer on screen, for a clear resolving after
    // the user switched source mid-invoke (see logLoadLogic.ts).
    // Layout-updated, so the ref already names the new source when
    // the passive buffer reset / reload runs and before any clear
    // continuation can observe the switch.
    const bufferIdentityRef = useRef(logBufferIdentity(source, bufferMpvPath));
    useLayoutEffect(() => {
        bufferIdentityRef.current = logBufferIdentity(source, bufferMpvPath);
    }, [source, bufferMpvPath]);

    // Mirror of the filter for fetchTail, whose stable callback
    // must see the filter as of append time without restarting
    // the poll effect on every keystroke. Layout-updated like
    // the buffer identity, so a poll resolving after the user
    // typed (or cleared) a filter caps against the new state.
    const filterActiveRef = useRef(false);
    useLayoutEffect(() => {
        filterActiveRef.current = filter !== "";
    }, [filter]);

    // Append newly-written lines (live tail). Returns whether
    // anything changed so the poll loop can reset or relax its
    // adaptive backoff (upstream). Trims from the top only while
    // the user is at the bottom (hard cap aside), so scrolling up to read
    // older pages is not undone by the viewport jumping. The at-bottom test
    // reads the DOM synchronously at append time, not the autoScroll state:
    // that state lags a scroll by a frame, and a poll landing in the gap
    // would trim under a reader who just scrolled up.
    // The cursor is read and advanced here, under the guard, rather than by
    // the caller: a read that resolves after a source switch or clear must
    // neither append its rows nor overwrite the reset cursor with its stale
    // offset, and a poll tick overlapping a slow read is skipped instead of
    // re-reading (and re-appending) from the same cursor.
    const fetchTail = useCallback(
        async (path: string | null): Promise<boolean> => {
            const guard = loadGuardRef.current;
            const epoch = guard.currentEpoch();
            if (!guard.tryBeginTail(epoch)) return false;
            try {
                const since = posRef.current;
                const resp = await invoke<LogResponse>("get_log_lines", {
                    sinceBytes: since,
                    path,
                });
                if (!guard.isCurrent(epoch)) return false;
                const changed = resp.lines.length > 0 || resp.next_bytes !== since;
                // Cursor moved backwards: the file was rotated or
                // truncated, so drop paging state from the old file
                // (its older bytes are unreachable). Row ids are
                // never reused, so new-file rows cannot collide
                // with resident old-file rows.
                if (resp.next_bytes < since) {
                    // -1, not 0: 0 means "at file head" and an
                    // append trim may legitimately advance the
                    // cursor from there; after a rotation the
                    // resident rows straddle two files and no
                    // offset may revive paging into the new one.
                    oldestRef.current = -1;
                    setHasOlder(false);
                    // An older page still in flight describes the
                    // pre-rotation file: landing it now would
                    // prepend its rows and resurrect its cursor
                    // over the new file, so the next page would
                    // read the new file at old-file offsets.
                    guard.invalidate();
                    loadingOlderRef.current = false;
                    setLoadingOlder(false);
                }
                if (resp.lines.length > 0) {
                    onLogActivity?.();
                    const entries = assignEntries(resp.lines, resp.offsets);
                    // Hard cap unless visibly pinned to the
                    // unfiltered bottom: hidden (zeroed metrics)
                    // and filtered views cannot prove the reader
                    // is at the buffer's bottom (see logAppendCap).
                    const cap = logAppendCap(
                        bodyRef.current,
                        filterActiveRef.current,
                        MAX_LINES,
                        HARD_MAX_LINES,
                    );
                    const residentBefore = linesRef.current.length;
                    const next = appendCappedLogLines(linesRef.current, entries, cap);
                    // A trim (prepends grew the buffer to the hard
                    // cap, then a bottom append cut it back to
                    // MAX_LINES) drops the oldest rows: advance
                    // the paging cursor to the surviving top and
                    // revive hasOlder now that room freed, or the
                    // trimmed span is jumped / unreachable.
                    const cursor = logCursorAfterAppendTrim(
                        residentBefore + entries.length - next.length,
                        next[0]?.offset,
                        oldestRef.current,
                        next.length,
                        HARD_MAX_LINES,
                    );
                    if (cursor.nextOldestBytes !== null) {
                        oldestRef.current = cursor.nextOldestBytes;
                    }
                    if (cursor.hasOlder !== null) {
                        setHasOlder(cursor.hasOlder);
                    }
                    linesRef.current = next;
                    setLines(next);
                }
                posRef.current = resp.next_bytes;
                return changed;
            } catch {
                /* ignore: the next poll retries from the same cursor */
                return false;
            } finally {
                guard.endTail(epoch);
            }
        },
        [assignEntries, onLogActivity],
    );

    // Load an older page (scroll-up), preserving the visual scroll position by
    // restoring the distance from the bottom after the prepend.
    const loadOlder = useCallback(
        async (path: string | null) => {
            if (loadingOlderRef.current || oldestRef.current <= 0) {
                setHasOlder(oldestRef.current > 0);
                return;
            }
            // Scroll-up paging may grow the buffer to
            // HARD_MAX_LINES, matching the live append's
            // scrolled-up bound: capping prepends at MAX_LINES
            // made older lines unreachable once the tail filled
            // the ordinary cap. A prepend only limits the
            // incoming older slice, so no resident row is dropped.
            // At/over the hard cap there is no room: return
            // without an IPC and stop promising older pages.
            const room = HARD_MAX_LINES - linesRef.current.length;
            if (room <= 0) {
                setHasOlder(false);
                return;
            }
            loadingOlderRef.current = true;
            setLoadingOlder(true);
            const guard = loadGuardRef.current;
            const epoch = guard.currentEpoch();
            // Anchor on the first rendered row: the prepend grows the
            // buffer above it, so restoring by scrollHeight delta
            // would undershoot if the cap slices the incoming page.
            // The row's stable id finds it again after render.
            const el = bodyRef.current;
            const anchorEl = el?.querySelector<HTMLElement>("[data-log-id]");
            const anchorId = anchorEl?.dataset.logId;
            const anchorOffset =
                el && anchorEl
                    ? anchorEl.getBoundingClientRect().top -
                      el.getBoundingClientRect().top
                    : null;
            try {
                // Size the request to the room left so ordinary
                // paging near the cap returns exactly what fits,
                // with an exact cursor, instead of a full page
                // whose older lines must be sliced off.
                const resp = await invoke<BeforeResponse>("read_log_before", {
                    beforeBytes: oldestRef.current,
                    maxLines: Math.min(PAGE_SIZE, room),
                    path,
                });
                if (!guard.isCurrent(epoch)) return;
                // Plan against the resident count now, not at
                // request time: a live append landing mid-load
                // shrank the room, and the cursor must follow the
                // slice that actually enters the buffer or the
                // sliced-off lines are skipped forever
                // (planOlderLogPage).
                const plan = planOlderLogPage(
                    {
                        lines: resp.lines,
                        offsets: resp.offsets,
                        startBytes: resp.start_bytes,
                    },
                    linesRef.current.length,
                    HARD_MAX_LINES,
                );
                if (plan.nextOldestBytes !== null) {
                    oldestRef.current = plan.nextOldestBytes;
                }
                setHasOlder(plan.hasOlder);
                if (plan.keepCount > 0) {
                    const entries = assignEntries(
                        resp.lines.slice(-plan.keepCount),
                        // Only a complete parallel array may be
                        // sliced into row offsets; a malformed one
                        // could coincidentally match keepCount
                        // while naming the wrong rows.
                        resp.offsets?.length === resp.lines.length
                            ? resp.offsets.slice(-plan.keepCount)
                            : undefined,
                    );
                    const next = prependCappedLogLines(
                        entries,
                        linesRef.current,
                        HARD_MAX_LINES,
                    );
                    linesRef.current = next;
                    setLines(next);
                    // Restore scroll so the viewport stays on the same
                    // lines: shift by however far the anchor row moved.
                    // A filter change mid-load may have removed it; then
                    // the scroll position is the filter's to decide.
                    if (prependScrollRafRef.current !== null) {
                        cancelAnimationFrame(prependScrollRafRef.current);
                    }
                    prependScrollRafRef.current = requestAnimationFrame(() => {
                        prependScrollRafRef.current = null;
                        if (anchorId === undefined || anchorOffset === null) {
                            return;
                        }
                        if (!viewerVisibleRef.current) {
                            // Hidden metrics are zeroed: writing
                            // now would clamp to the top. Defer
                            // the restore to the next visible
                            // commit instead.
                            pendingPrependRestoreRef.current = {
                                anchorId,
                                anchorOffset,
                            };
                            return;
                        }
                        const node = bodyRef.current;
                        if (!node) return;
                        const anchor = node.querySelector<HTMLElement>(
                            `[data-log-id="${anchorId}"]`,
                        );
                        if (!anchor) return;
                        node.scrollTop +=
                            anchor.getBoundingClientRect().top -
                            node.getBoundingClientRect().top -
                            anchorOffset;
                    });
                }
            } catch {
                /* ignore: paging is best-effort */
            } finally {
                // A stale epoch's flag was already reset by the source
                // switch / clear / rotation that invalidated it;
                // clearing it here could drop a newer read's hold.
                if (guard.isCurrent(epoch)) {
                    loadingOlderRef.current = false;
                    setLoadingOlder(false);
                }
            }
        },
        [assignEntries],
    );

    // Empty the active log file on disk, then reset the view to match: the
    // tail page reloads against the cleared file and the live poll resumes
    // from its cursor, picking up anything written afterwards.
    const clearLog = useCallback(async () => {
        if (clearing) return;
        const logPath = bufferMpvPath;
        if (source === "mpv" && !logPath) {
            linesRef.current = [];
            setLines([]);
            return;
        }
        // The file this clear empties, captured before the invoke:
        // the closure's source/path are stale by resolution if the
        // user switched source while the clear was in flight.
        const target = logBufferIdentity(source, bufferMpvPath);
        setClearing(true);
        try {
            await invoke("clear_log_file", { path: logPath });
        } catch (error) {
            const failure = parseLogClearFailure(error);
            const path = failure?.diagnostic?.path ?? logPath ?? paths?.app_log ?? "";
            const detail = failure
                ? t("logs_clear_failed_detail", {
                      kind: failure.kind ?? "unknown",
                      stage: failure.stage ?? "unknown",
                      path,
                  })
                : typeof error === "string"
                  ? error
                  : t("logs_clear_failed");
            addToast(detail, true);
            return;
        } finally {
            setClearing(false);
        }
        // Switched away while the clear flew: the buffer on screen
        // is a different file, already reset and possibly reloaded
        // by the switch. Resetting it here would wipe its rows and
        // zero its cursors while it stays initialized — the poll
        // would re-pull the whole file and scroll-up paging would
        // never page again — so leave it, its epoch, and its
        // in-flight reads untouched. Identity, not epoch: an ABA
        // switch back to the cleared file still lands here and
        // resets, dropping any pre-clear page it reloaded (the
        // init loop then reloads against the cleared file).
        if (!isSameLogBufferIdentity(target, bufferIdentityRef.current)) return;
        // Invalidate with the reset, not before the invoke: reads
        // resolving during the clear append pre-clear rows that this
        // reset then drops, while reads still in flight afterwards
        // discard theirs instead of resurrecting cleared rows and
        // overwriting the zeroed cursor with a pre-clear offset
        // (which would skip every row written below it). A failed
        // clear never reaches here, so its in-flight reads apply
        // normally and nothing is lost. The full buffer reset
        // (not just zeroed cursors) marks the buffer
        // uninitialized, and the nonce bump restarts the init
        // effect so the tail page reloads against the cleared
        // file with fresh cursors — zeroing pos/oldest alone left
        // the poll pulling the whole file from byte 0 and
        // scroll-up paging dead. While hidden/inactive the
        // restarted effect stays gated and the next activation
        // loads the tail page as usual.
        resetLogBuffer();
        setAutoScroll(true);
        setReloadNonce((nonce) => nonce + 1);
        // Upstream wake: cancel any long idle-backoff timer so
        // fresh lines written right after clearing show up
        // promptly (the nonce restart also reschedules at 0).
        wakePollRef.current?.();
    }, [clearing, source, bufferMpvPath, paths?.app_log, addToast, t, resetLogBuffer]);

    const handleClearClick = useCallback(() => {
        if (clearing) return;
        if (!confirmClear) {
            setConfirmClear(true);
            if (confirmClearTimerRef.current !== null) {
                clearTimeout(confirmClearTimerRef.current);
            }
            confirmClearTimerRef.current = setTimeout(() => {
                confirmClearTimerRef.current = null;
                setConfirmClear(false);
            }, 3000);
            return;
        }
        resetConfirmClear();
        void clearLog();
    }, [clearing, confirmClear, resetConfirmClear, clearLog]);

    useEffect(() => {
        return () => {
            resetConfirmClear();
        };
    }, [source, bufferMpvPath, active, resetConfirmClear]);

    // Reset the buffer when the buffer identity changes (cleanup runs before
    // the polling effect restarts), so a source swap — or a different mpv
    // file while mpv is the source — drops the old file's lines and discards
    // any read still in flight against it. Keyed on the identity, not the
    // raw mpv path: that path resolving under the app source is not a swap.
    useEffect(() => {
        return resetLogBuffer;
    }, [source, bufferMpvPath, resetLogBuffer]);

    // Initialize with the newest page, then live-poll with adaptive backoff.
    // Gated on `active`, document visibility and the native minimized state so
    // the loop pauses while the tab or window is hidden/minimized (Windows
    // WebView2 can keep `document.hidden` false when minimized), and resets
    // immediately on source switch, wake, or manual clear.
    useEffect(() => {
        const logPath = bufferMpvPath;
        if (!active || !documentVisible || minimized || (source === "mpv" && !logPath)) {
            wakePollRef.current = null;
            return;
        }

        let live = true;
        let idleStreak = 0;
        let timer: ReturnType<typeof setTimeout> | null = null;
        let inFlight = false;
        let queuedWake = false;

        const schedule = (delayMs: number) => {
            if (!live) return;
            if (timer !== null) clearTimeout(timer);
            timer = setTimeout(() => {
                timer = null;
                void runTick();
            }, delayMs);
        };

        const runTick = async () => {
            if (!live) return;
            if (inFlight) {
                queuedWake = true;
                return;
            }
            inFlight = true;
            try {
                // First activation for this source: load the tail
                // page. A clear landing mid-load invalidates the
                // epoch (the page describes the pre-clear file), so
                // reload it against the cleared file instead of
                // applying it or leaving the buffer uninitialized
                // with the poll gated off. A source switch / hide
                // ends this loop via `live` and the next effect run
                // loads afresh.
                while (live && !initializedRef.current) {
                    const guard = loadGuardRef.current;
                    const epoch = guard.currentEpoch();
                    let resp: TailResponse;
                    try {
                        resp = await invoke<TailResponse>("tail_log", {
                            maxLines: PAGE_SIZE,
                            path: logPath,
                        });
                    } catch {
                        // A failed first page must not gate the poll
                        // off forever: count it idle and let the
                        // backoff schedule retry while this effect
                        // run is live (active + visible).
                        idleStreak += 1;
                        return;
                    }
                    if (!live) return;
                    if (!guard.isCurrent(epoch)) continue;
                    if (resp.lines.length > 0) onLogActivity?.();
                    const initial = assignEntries(resp.lines, resp.offsets);
                    linesRef.current = initial;
                    setLines(initial);
                    posRef.current = resp.next_bytes;
                    oldestRef.current = resp.start_bytes;
                    setHasOlder(resp.start_bytes > 0);
                    initializedRef.current = true;
                }
                if (!live) return;
                // Catch up on anything written since the cursor;
                // the result drives the adaptive backoff.
                const changed = await fetchTail(logPath);
                if (!live) return;
                idleStreak = changed ? 0 : idleStreak + 1;
            } catch {
                idleStreak += 1;
            } finally {
                inFlight = false;
                if (live) {
                    if (queuedWake) {
                        queuedWake = false;
                        idleStreak = 0;
                        schedule(0);
                    } else {
                        schedule(nextLogPollDelayMs(idleStreak));
                    }
                }
            }
        };

        wakePollRef.current = () => {
            if (!live) return;
            idleStreak = 0;
            if (timer !== null) {
                clearTimeout(timer);
                timer = null;
            }
            if (inFlight) {
                queuedWake = true;
            } else {
                schedule(0);
            }
        };

        schedule(0);

        return () => {
            live = false;
            wakePollRef.current = null;
            if (timer !== null) {
                clearTimeout(timer);
                timer = null;
            }
        };
    }, [
        active,
        documentVisible,
        minimized,
        source,
        bufferMpvPath,
        fetchTail,
        assignEntries,
        reloadNonce,
        onLogActivity,
    ]);

    // Apply a prepend restore deferred while hidden, before
    // the auto-scroll effect below (which wins when pinned to
    // the bottom).
    useEffect(() => {
        if (!viewerVisible) return;
        const pending = pendingPrependRestoreRef.current;
        if (!pending) return;
        pendingPrependRestoreRef.current = null;
        const node = bodyRef.current;
        if (!node) return;
        const anchor = node.querySelector<HTMLElement>(
            `[data-log-id="${pending.anchorId}"]`,
        );
        if (!anchor) return;
        node.scrollTop +=
            anchor.getBoundingClientRect().top -
            node.getBoundingClientRect().top -
            pending.anchorOffset;
    }, [viewerVisible]);

    useEffect(() => {
        // Never write while hidden: `scrollHeight` reads 0
        // under `display: none`, clamping the preserved
        // position to the top. `viewerVisible` in the deps
        // re-runs this on return, landing at the bottom again
        // when auto-scroll is on.
        if (autoScroll && viewerVisible && bodyRef.current) {
            bodyRef.current.scrollTop = bodyRef.current.scrollHeight;
        }
    }, [lines, autoScroll, viewerVisible]);

    // Defer the filter so typing stays responsive on large buffers; the
    // expensive filtering runs at lower priority and is memoized.
    const deferredFilter = useDeferredValue(filter);
    const displayed = useMemo(() => {
        // Per-entry WeakMap cache (upstream): masking/filtering an
        // unchanged resident row is not recomputed on live appends,
        // and each row keeps its id so toggling anon or typing a
        // filter reuses the same components.
        const cache = lineDisplayCache;
        const needle = deferredFilter ? deferredFilter.toLowerCase() : "";
        const out: { id: number; raw: string }[] = [];
        for (const entry of lines) {
            let cached = cache.get(entry);
            if (!cached) {
                cached = {};
                cache.set(entry, cached);
            }
            let text = entry.raw;
            if (anon) {
                if (cached.masked === undefined) {
                    cached.masked = maskSensitive(entry.raw);
                }
                text = cached.masked;
            }
            if (needle) {
                if (
                    cached.filterNeedle !== needle ||
                    cached.filterAnon !== anon ||
                    cached.filterMatch === undefined
                ) {
                    cached.filterNeedle = needle;
                    cached.filterAnon = anon;
                    cached.filterMatch = text.toLowerCase().includes(needle);
                }
                if (!cached.filterMatch) continue;
            }
            out.push({ id: entry.id, raw: text });
        }
        return out;
    }, [lines, deferredFilter, anon]);
    const handleScrollFrame = useCallback(() => {
        scrollRafRef.current = null;
        const metrics = scrollMetricsRef.current;
        scrollMetricsRef.current = null;
        if (!metrics) return;
        setAutoScroll(
            isNearLogBottom(
                metrics.scrollHeight,
                metrics.scrollTop,
                metrics.clientHeight,
            ),
        );
        // Near the top → page in older lines. Not while
        // hidden: the prepend's scroll restore would have to
        // defer, and the next visible scroll re-triggers it.
        if (
            viewerVisibleRef.current &&
            metrics.scrollTop < 60 &&
            hasOlder &&
            !loadingOlderRef.current
        ) {
            void loadOlder(bufferMpvPath);
        }
    }, [bufferMpvPath, hasOlder, loadOlder]);

    const handleScroll = useCallback(() => {
        const el = bodyRef.current;
        if (!el || !viewerVisibleRef.current) return;
        scrollMetricsRef.current = {
            scrollHeight: el.scrollHeight,
            scrollTop: el.scrollTop,
            clientHeight: el.clientHeight,
        };
        if (scrollRafRef.current !== null) return;
        scrollRafRef.current = requestAnimationFrame(handleScrollFrame);
    }, [handleScrollFrame]);

    useEffect(() => {
        return () => {
            if (scrollRafRef.current !== null) {
                cancelAnimationFrame(scrollRafRef.current);
                scrollRafRef.current = null;
            }
            if (prependScrollRafRef.current !== null) {
                cancelAnimationFrame(prependScrollRafRef.current);
                prependScrollRafRef.current = null;
            }
        };
    }, []);

    const handleOpenLogFolder = async () => {
        try {
            await invoke("open_log_folder");
        } catch {
            /* ignore: opening the folder is best-effort */
        }
    };

    const handlePickMpvLog = async () => {
        // Native dialog: its close regain must not condemn
        // unrelated in-flight config derivations.
        const disarmSuppression = suppressNextFocusRegainStale();
        let selected: string | string[] | null;
        try {
            selected = await open({
                multiple: false,
                directory: false,
                filters: [{ name: "Log", extensions: ["log", "txt"] }],
            }).finally(disarmSuppression);
        } catch (e) {
            // A dialog that fails to open is not a cancel: say
            // so instead of silently doing nothing. The finally
            // above already disarmed the focus suppression.
            addToast(mapBackendError(e, t), true);
            return;
        }
        if (typeof selected === "string") {
            mpvPickEpochRef.current += 1;
            // Remember the pick so it is preferred over the default next launch.
            localStorage.setItem(MPV_CUSTOM_KEY, selected);
            setMpvCustomPath(selected);
            onSourceChange?.("mpv");
            // Re-picking the file already on screen changes neither
            // source nor effective path, so no effect restarts to
            // reload the buffer: resetting it here would leave the
            // poll gated on an initialization that never re-runs.
            // A real change resets now (discarding in-flight reads
            // against the old file) and again in the effect cleanup.
            if (source !== "mpv" || selected !== effectiveMpvPath) {
                resetLogBuffer();
            }
        }
    };

    // Forget the remembered pick and fall back to the config-derived default
    // mpv log under the log folder.
    const handleResetMpvLog = () => {
        mpvPickEpochRef.current += 1;
        localStorage.removeItem(MPV_CUSTOM_KEY);
        setMpvCustomPath(null);
        onSourceChange?.("mpv");
        // Same no-change guard as picking: a remembered pick that
        // already names the default file (or no pick at all) leaves
        // source and effective path untouched, so the live buffer
        // and its poll must be left alone.
        if (source !== "mpv" || (paths?.mpv_log ?? null) !== effectiveMpvPath) {
            resetLogBuffer();
        }
    };

    // Fallback diagnostic entry: copies the most recent Bangumi failure
    // diagnostic as sanitized Markdown.
    const handleCopyRecentDiagnostic = useCallback(async () => {
        if (copyingDiag) return;
        setCopyingDiag(true);
        try {
            const md = await invoke<string>("build_sync_diagnostic_markdown", {
                recordId: null,
            });
            if (!md || !md.trim()) {
                addToast(t("logs_diag_none"), true);
                return;
            }
            await navigator.clipboard.writeText(md);
            addToast(t("logs_diag_copied"));
        } catch (e) {
            // Distinguish "backend has no diagnostic record" from a clipboard
            // (or IPC) failure so a denied clipboard is never misreported as
            // "nothing to copy".
            const msg = String(e);
            addToast(
                msg.includes("no_diagnostic_record")
                    ? t("logs_diag_none")
                    : t("ov_diag_copy_failed"),
                true,
            );
        } finally {
            setCopyingDiag(false);
        }
    }, [addToast, copyingDiag, t]);

    // mpv view is usable when a default log exists or the user picked a file.
    const hasMpv = Boolean(effectiveMpvPath);

    return (
        <div className="log-container view-enter">
            <div className="log-toolbar">
                <div className="log-toolbar-leading">
                    {lines.length > 0 && (
                        <span className="log-line-count">
                            {lines.length} {t("logs_lines", { count: lines.length })}
                        </span>
                    )}
                    {!autoScroll && lines.length > 0 && (
                        <button
                            type="button"
                            className="btn-text log-jump-latest"
                            onClick={() => {
                                if (bodyRef.current)
                                    bodyRef.current.scrollTop =
                                        bodyRef.current.scrollHeight;
                                setAutoScroll(true);
                            }}
                        >
                            {t("logs_latest")}
                        </button>
                    )}
                </div>

                <div className="log-toolbar-actions">
                    {source === "mpv" && mpvCustomPath && (
                        <button
                            className="btn log-toolbar-btn"
                            onClick={handleResetMpvLog}
                            data-tip={t("logs_reset_mpv_title")}
                        >
                            {t("logs_reset_mpv")}
                        </button>
                    )}
                    {source === "mpv" && (
                        <button
                            className="btn log-toolbar-btn"
                            onClick={() => void handlePickMpvLog()}
                            data-tip={effectiveMpvPath ?? undefined}
                        >
                            {t("logs_pick_mpv")}
                        </button>
                    )}
                    <button
                        className="btn log-toolbar-btn"
                        onClick={() => void handleOpenLogFolder()}
                    >
                        {t("logs_open_folder")}
                    </button>
                    <span className="tip-wrap" data-tip={t("logs_diag_copy_tip")}>
                        <button
                            className="btn log-toolbar-btn btn-with-icon"
                            disabled={copyingDiag}
                            onClick={() => void handleCopyRecentDiagnostic()}
                        >
                            <CopyGlyph />
                            <span>{t("logs_diag_copy")}</span>
                        </button>
                    </span>
                    <input
                        className="input log-filter-input"
                        placeholder={t("logs_filter")}
                        value={filter}
                        onChange={(e) => setFilter(e.target.value)}
                    />
                    <button
                        className={`btn log-toolbar-btn${anon ? " btn-ink" : ""}`}
                        data-tip={t("logs_anon_title")}
                        onClick={() => {
                            const next = !anon;
                            setAnon(next);
                            localStorage.setItem("logs_anon", next ? "1" : "0");
                        }}
                    >
                        {t("logs_anon")}
                    </button>
                    <button
                        className={`btn log-toolbar-btn log-clear-btn${
                            confirmClear ? " btn-danger" : ""
                        }`}
                        onClick={handleClearClick}
                        onBlur={() => {
                            if (confirmClear) resetConfirmClear();
                        }}
                        disabled={clearing}
                    >
                        {clearing
                            ? t("logs_clearing")
                            : confirmClear
                              ? t("logs_clear_confirm")
                              : t("logs_clear")}
                    </button>
                </div>
            </div>

            <div className="log-body-wrap">
                <div className="log-body" ref={bodyRef} onScroll={handleScroll}>
                    {displayed.length === 0 ? (
                        <span className="log-empty">
                            {source === "mpv" && !hasMpv
                                ? t("logs_no_mpv")
                                : t("logs_empty")}
                        </span>
                    ) : (
                        <>
                            {(loadingOlder || hasOlder) && (
                                <div className="log-older-hint">
                                    {loadingOlder
                                        ? t("logs_loading_older")
                                        : t("logs_scroll_older")}
                                </div>
                            )}
                            {displayed.map((entry) => (
                                <LogLineView
                                    key={entry.id}
                                    id={entry.id}
                                    raw={entry.raw}
                                />
                            ))}
                        </>
                    )}
                </div>
            </div>
        </div>
    );
}
