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
import { useDocumentVisible } from "../hooks/useDocumentVisible";
import { maskSensitive } from "../logMask";
import {
    appendCappedLogLines,
    createLogLoadGuard,
    isNearLogBottom,
    isSameLogBufferIdentity,
    logAppendCap,
    logBufferIdentity,
    prependCappedLogLines,
} from "./logLoadLogic";

interface LogResponse {
    lines: string[];
    next_bytes: number;
}
interface TailResponse {
    lines: string[];
    start_bytes: number;
    next_bytes: number;
}
interface BeforeResponse {
    lines: string[];
    start_bytes: number;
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

const POLL_MS = 800;
// One page = newest 200 lines; older pages are fetched on scroll-up.
const PAGE_SIZE = 200;
// Caps on rendered lines so the DOM stays bounded even after live tailing
// and several older pages (see logLoadLogic.ts). While pinned to the
// bottom, live appends trim the oldest end back to MAX_LINES. While
// scrolled up reading, appends must not trim under the reader — the
// viewport would jump by the trimmed height — so the buffer may grow to
// the separate HARD_MAX_LINES bound, and only there does trimming resume.
// Older-page prepends (a scrolled-up activity) likewise cap at the hard
// bound, trimming the newest end; returning to the bottom lets the next
// append trim back to MAX_LINES.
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
}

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
}: {
    active: boolean;
    /** Active log source, driven by the persistent page sub-nav. */
    source?: LogSource;
    onSourceChange?: (source: LogSource) => void;
    addToast: (message: string, error?: boolean) => void;
}) {
    const t = useI18n();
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

    const bodyRef = useRef<HTMLDivElement>(null);
    // Live-tail cursor: byte offset up to which we have appended new lines.
    const posRef = useRef(0);
    // Oldest loaded byte offset (where the next older page ends); 0 = at head.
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
        (rawLines: readonly string[]): LogEntry[] =>
            rawLines.map((raw) => ({ id: ++lineIdRef.current, raw })),
        [],
    );
    const scrollRafRef = useRef<number | null>(null);
    const confirmClearTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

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
        invoke<boolean>("path_exists", { path: saved })
            .then((exists) => {
                if (!exists) {
                    localStorage.removeItem(MPV_CUSTOM_KEY);
                    setMpvCustomPath(null);
                }
            })
            .catch(() => {});
    }, []);

    // The mpv log to read: a user-picked file wins over the config default.
    const effectiveMpvPath = mpvCustomPath ?? paths?.mpv_log ?? null;

    // Identity of the buffer on screen, for a clear resolving after
    // the user switched source mid-invoke (see logLoadLogic.ts).
    // Layout-updated, so the ref already names the new source when
    // the passive buffer reset / reload runs and before any clear
    // continuation can observe the switch.
    const bufferIdentityRef = useRef(logBufferIdentity(source, effectiveMpvPath));
    useLayoutEffect(() => {
        bufferIdentityRef.current = logBufferIdentity(source, effectiveMpvPath);
    }, [source, effectiveMpvPath]);

    // Mirror of the filter for fetchTail, whose stable callback
    // must see the filter as of append time without restarting
    // the poll effect on every keystroke. Layout-updated like
    // the buffer identity, so a poll resolving after the user
    // typed (or cleared) a filter caps against the new state.
    const filterActiveRef = useRef(false);
    useLayoutEffect(() => {
        filterActiveRef.current = filter !== "";
    }, [filter]);

    // Append newly-written lines (live tail). Trims from the top only while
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
        async (path: string | null) => {
            const guard = loadGuardRef.current;
            const epoch = guard.currentEpoch();
            if (!guard.tryBeginTail(epoch)) return;
            try {
                const resp = await invoke<LogResponse>("get_log_lines", {
                    sinceBytes: posRef.current,
                    path,
                });
                if (!guard.isCurrent(epoch)) return;
                if (resp.lines.length > 0) {
                    const entries = assignEntries(resp.lines);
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
                    setLines((prev) => appendCappedLogLines(prev, entries, cap));
                }
                posRef.current = resp.next_bytes;
            } catch {
                /* ignore: the next poll retries from the same cursor */
            } finally {
                guard.endTail(epoch);
            }
        },
        [assignEntries],
    );

    // Load an older page (scroll-up), preserving the visual scroll position by
    // restoring the distance from the bottom after the prepend.
    const loadOlder = useCallback(
        async (path: string | null) => {
            if (loadingOlderRef.current || oldestRef.current <= 0) {
                setHasOlder(oldestRef.current > 0);
                return;
            }
            loadingOlderRef.current = true;
            setLoadingOlder(true);
            const guard = loadGuardRef.current;
            const epoch = guard.currentEpoch();
            // Anchor on the first rendered row: the prepend grows the
            // buffer above it and the cap trims below it, so restoring
            // by scrollHeight delta would undershoot by the trimmed
            // height. The row's stable id finds it again after render.
            const el = bodyRef.current;
            const anchorEl = el?.querySelector<HTMLElement>("[data-log-id]");
            const anchorId = anchorEl?.dataset.logId;
            const anchorOffset =
                el && anchorEl
                    ? anchorEl.getBoundingClientRect().top -
                      el.getBoundingClientRect().top
                    : null;
            try {
                const resp = await invoke<BeforeResponse>("read_log_before", {
                    beforeBytes: oldestRef.current,
                    maxLines: PAGE_SIZE,
                    path,
                });
                if (!guard.isCurrent(epoch)) return;
                if (resp.lines.length > 0) {
                    oldestRef.current = resp.start_bytes;
                    setHasOlder(resp.start_bytes > 0);
                    const entries = assignEntries(resp.lines);
                    // Hard cap, not MAX_LINES: paging happens
                    // scrolled up, where the buffer may already
                    // hold up to HARD_MAX_LINES; capping the
                    // prepend at MAX_LINES would drop half the
                    // newest rows in one page instead of the
                    // page-sized slice the cap exists to trim.
                    setLines((prev) =>
                        prependCappedLogLines(entries, prev, HARD_MAX_LINES),
                    );
                    // Restore scroll so the viewport stays on the same
                    // lines: shift by however far the anchor row moved.
                    // A filter change mid-load may have removed it; then
                    // the scroll position is the filter's to decide.
                    requestAnimationFrame(() => {
                        const node = bodyRef.current;
                        if (!node || anchorId === undefined || anchorOffset === null) {
                            return;
                        }
                        const anchor = node.querySelector<HTMLElement>(
                            `[data-log-id="${anchorId}"]`,
                        );
                        if (!anchor) return;
                        node.scrollTop +=
                            anchor.getBoundingClientRect().top -
                            node.getBoundingClientRect().top -
                            anchorOffset;
                    });
                } else {
                    setHasOlder(false);
                }
            } catch {
                /* ignore: paging is best-effort */
            } finally {
                // A stale epoch's flag was already reset by the source
                // switch / clear that invalidated it; clearing it here
                // could drop a newer read's hold.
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
        const logPath = source === "mpv" ? effectiveMpvPath : null;
        if (source === "mpv" && !logPath) {
            setLines([]);
            return;
        }
        // The file this clear empties, captured before the invoke:
        // the closure's source/path are stale by resolution if the
        // user switched source while the clear was in flight.
        const target = logBufferIdentity(source, effectiveMpvPath);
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
    }, [clearing, source, effectiveMpvPath, paths?.app_log, addToast, t, resetLogBuffer]);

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
    }, [source, effectiveMpvPath, active, resetConfirmClear]);

    // Reset the buffer when the log source changes (cleanup runs before the
    // polling effect restarts), so a source swap drops the old file's lines
    // and discards any read still in flight against it.
    useEffect(() => {
        return resetLogBuffer;
    }, [source, effectiveMpvPath, resetLogBuffer]);

    // Initialize with the newest page, then live-poll for appended lines. Gated
    // on `active` and `documentVisible` so the loop pauses while the tab or
    // window is hidden.
    const documentVisible = useDocumentVisible();
    useEffect(() => {
        const logPath = source === "mpv" ? effectiveMpvPath : null;
        if (!active || !documentVisible || (source === "mpv" && !logPath)) {
            return;
        }

        const live = { ok: true };

        const init = setTimeout(() => {
            void (async () => {
                // First activation for this source: load the tail page.
                // A clear landing mid-load invalidates the epoch (the
                // page describes the pre-clear file), so reload it
                // against the cleared file instead of applying it or
                // leaving the buffer uninitialized with the poll
                // gated off. A source switch / hide ends the loop via
                // `live` and the next effect run loads afresh.
                while (live.ok && !initializedRef.current) {
                    const guard = loadGuardRef.current;
                    const epoch = guard.currentEpoch();
                    let resp: TailResponse;
                    try {
                        resp = await invoke<TailResponse>("tail_log", {
                            maxLines: PAGE_SIZE,
                            path: logPath,
                        });
                    } catch {
                        // A failed first page must not gate the
                        // poll off forever: retry on the poll
                        // cadence while this effect run is live
                        // (active + visible). Cleanup flips `live`
                        // and the loop exits after the delay
                        // without another invoke; the next
                        // activation loads afresh.
                        await new Promise((resolve) => setTimeout(resolve, POLL_MS));
                        continue;
                    }
                    if (!live.ok) return;
                    if (!guard.isCurrent(epoch)) continue;
                    setLines(assignEntries(resp.lines));
                    posRef.current = resp.next_bytes;
                    oldestRef.current = resp.start_bytes;
                    setHasOlder(resp.start_bytes > 0);
                    initializedRef.current = true;
                }
                if (!live.ok) return;
                // Catch up on anything written since the cursor.
                await fetchTail(logPath);
            })();
        }, 0);

        const iv = setInterval(() => {
            if (!live.ok || !initializedRef.current) return;
            // Overlapping ticks are dropped inside fetchTail while a
            // slower read is in flight; the next tick catches up.
            void fetchTail(logPath);
        }, POLL_MS);

        return () => {
            live.ok = false;
            clearTimeout(init);
            clearInterval(iv);
        };
    }, [
        active,
        documentVisible,
        source,
        effectiveMpvPath,
        fetchTail,
        assignEntries,
        reloadNonce,
    ]);

    useEffect(() => {
        if (autoScroll && bodyRef.current) {
            bodyRef.current.scrollTop = bodyRef.current.scrollHeight;
        }
    }, [lines, autoScroll]);

    // Defer the filter so typing stays responsive on large buffers; the
    // expensive filtering runs at lower priority and is memoized.
    const deferredFilter = useDeferredValue(filter);
    const displayed = useMemo(() => {
        // Masking/filtering preserve each row's id, so toggling
        // anon or typing a filter reuses the same components.
        const base = anon
            ? lines.map((entry) => ({ id: entry.id, raw: maskSensitive(entry.raw) }))
            : lines;
        if (!deferredFilter) return base;
        const needle = deferredFilter.toLowerCase();
        return base.filter((entry) => entry.raw.toLowerCase().includes(needle));
    }, [lines, deferredFilter, anon]);
    const handleScrollFrame = useCallback(() => {
        scrollRafRef.current = null;
        const el = bodyRef.current;
        if (!el) return;
        setAutoScroll(isNearLogBottom(el.scrollHeight, el.scrollTop, el.clientHeight));
        // Near the top → page in older lines.
        if (el.scrollTop < 60 && hasOlder && !loadingOlderRef.current) {
            const logPath = source === "mpv" ? effectiveMpvPath : null;
            void loadOlder(logPath);
        }
    }, [effectiveMpvPath, hasOlder, loadOlder, source]);

    const handleScroll = useCallback(() => {
        if (scrollRafRef.current !== null) return;
        scrollRafRef.current = requestAnimationFrame(handleScrollFrame);
    }, [handleScrollFrame]);

    useEffect(() => {
        return () => {
            if (scrollRafRef.current !== null) {
                cancelAnimationFrame(scrollRafRef.current);
                scrollRafRef.current = null;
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
        const selected = await open({
            multiple: false,
            directory: false,
            filters: [{ name: "Log", extensions: ["log", "txt"] }],
        });
        if (typeof selected === "string") {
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
