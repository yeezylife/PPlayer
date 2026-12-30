import {
    memo,
    useState,
    useEffect,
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
// Hard cap on rendered lines so the DOM stays bounded even after live tailing
// and several older pages; trimming only happens at the bottom (live append).
const MAX_LINES = 3000;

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

const LogLineView = memo(function LogLineView({ raw }: { raw: string }) {
    const p = parseLine(raw);
    if (p.level === "raw") {
        return (
            <div className="log-line">
                <span className="log-content">{raw}</span>
            </div>
        );
    }
    return (
        <div className="log-line">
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
    const [lines, setLines] = useState<string[]>([]);
    const [autoScroll, setAutoScroll] = useState(true);
    const [filter, setFilter] = useState("");
    // Display-only anonymous mode; persisted so it survives a tab switch.
    const [anon, setAnon] = useState(() => localStorage.getItem("logs_anon") === "1");
    const [paths, setPaths] = useState<LogPaths | null>(null);
    const [loadingOlder, setLoadingOlder] = useState(false);
    const [hasOlder, setHasOlder] = useState(false);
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
    const loadEpochRef = useRef(0);
    const scrollRafRef = useRef<number | null>(null);
    const confirmClearTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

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

    // Append newly-written lines (live tail). Trims from the top only while the
    // user is at the bottom, so scrolling up to read older pages is not undone.
    const fetchTail = useCallback(
        async (since: number, path: string | null): Promise<number> => {
            try {
                const resp = await invoke<LogResponse>("get_log_lines", {
                    sinceBytes: since,
                    path,
                });
                if (resp.lines.length > 0) {
                    setLines((prev) => {
                        const merged = [...prev, ...resp.lines];
                        return merged.length > MAX_LINES
                            ? merged.slice(-MAX_LINES)
                            : merged;
                    });
                }
                return resp.next_bytes;
            } catch {
                return since;
            }
        },
        [],
    );

    // Load an older page (scroll-up), preserving the visual scroll position by
    // restoring the distance from the bottom after the prepend.
    const loadOlder = useCallback(async (path: string | null) => {
        if (loadingOlderRef.current || oldestRef.current <= 0) {
            setHasOlder(oldestRef.current > 0);
            return;
        }
        loadingOlderRef.current = true;
        setLoadingOlder(true);
        const epoch = loadEpochRef.current;
        const el = bodyRef.current;
        const prevHeight = el?.scrollHeight ?? 0;
        const prevTop = el?.scrollTop ?? 0;
        try {
            const resp = await invoke<BeforeResponse>("read_log_before", {
                beforeBytes: oldestRef.current,
                maxLines: PAGE_SIZE,
                path,
            });
            if (epoch !== loadEpochRef.current) return;
            if (resp.lines.length > 0) {
                oldestRef.current = resp.start_bytes;
                setHasOlder(resp.start_bytes > 0);
                setLines((prev) => [...resp.lines, ...prev]);
                // Restore scroll so the viewport stays on the same lines.
                requestAnimationFrame(() => {
                    const node = bodyRef.current;
                    if (node) {
                        node.scrollTop = node.scrollHeight - prevHeight + prevTop;
                    }
                });
            } else {
                setHasOlder(false);
            }
        } catch {
            /* ignore: paging is best-effort */
        } finally {
            if (epoch === loadEpochRef.current) {
                loadingOlderRef.current = false;
                setLoadingOlder(false);
            }
        }
    }, []);

    // Empty the active log file on disk, then reset the view to match. The live
    // poll keeps running and will pick up anything written afterwards.
    const clearLog = useCallback(async () => {
        if (clearing) return;
        const logPath = source === "mpv" ? effectiveMpvPath : null;
        if (source === "mpv" && !logPath) {
            setLines([]);
            return;
        }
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
        setLines([]);
        posRef.current = 0;
        oldestRef.current = 0;
        setHasOlder(false);
        setAutoScroll(true);
    }, [clearing, source, effectiveMpvPath, paths?.app_log, addToast, t]);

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
    // polling effect restarts), so a source swap drops the old file's lines.
    useEffect(() => {
        return () => {
            loadEpochRef.current += 1;
            loadingOlderRef.current = false;
            posRef.current = 0;
            oldestRef.current = 0;
            initializedRef.current = false;
            setLines([]);
            setHasOlder(false);
            setLoadingOlder(false);
        };
    }, [source, effectiveMpvPath]);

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
                if (!initializedRef.current) {
                    try {
                        const resp = await invoke<TailResponse>("tail_log", {
                            maxLines: PAGE_SIZE,
                            path: logPath,
                        });
                        if (!live.ok) return;
                        setLines(resp.lines);
                        posRef.current = resp.next_bytes;
                        oldestRef.current = resp.start_bytes;
                        setHasOlder(resp.start_bytes > 0);
                        initializedRef.current = true;
                    } catch {
                        return;
                    }
                }
                // Catch up on anything written since the cursor.
                const next = await fetchTail(posRef.current, logPath);
                if (live.ok) posRef.current = next;
            })();
        }, 0);

        const iv = setInterval(async () => {
            if (!live.ok || !initializedRef.current) return;
            const next = await fetchTail(posRef.current, logPath);
            if (live.ok) posRef.current = next;
        }, POLL_MS);

        return () => {
            live.ok = false;
            clearTimeout(init);
            clearInterval(iv);
        };
    }, [active, documentVisible, source, effectiveMpvPath, fetchTail]);

    useEffect(() => {
        if (autoScroll && bodyRef.current) {
            bodyRef.current.scrollTop = bodyRef.current.scrollHeight;
        }
    }, [lines, autoScroll]);

    // Defer the filter so typing stays responsive on large buffers; the
    // expensive filtering runs at lower priority and is memoized.
    const deferredFilter = useDeferredValue(filter);
    const displayed = useMemo(() => {
        const base = anon ? lines.map(maskSensitive) : lines;
        if (!deferredFilter) return base;
        const needle = deferredFilter.toLowerCase();
        return base.filter((l) => l.toLowerCase().includes(needle));
    }, [lines, deferredFilter, anon]);
    const handleScrollFrame = useCallback(() => {
        scrollRafRef.current = null;
        const el = bodyRef.current;
        if (!el) return;
        setAutoScroll(el.scrollHeight - el.scrollTop - el.clientHeight < 40);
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
            setLines([]);
            posRef.current = 0;
            oldestRef.current = 0;
            initializedRef.current = false;
            setHasOlder(false);
        }
    };

    // Forget the remembered pick and fall back to the config-derived default
    // mpv log under the log folder. The source-reset is handled by the effect
    // keyed on `effectiveMpvPath`, so we only clear the buffer cursors here.
    const handleResetMpvLog = () => {
        localStorage.removeItem(MPV_CUSTOM_KEY);
        setMpvCustomPath(null);
        onSourceChange?.("mpv");
        setLines([]);
        posRef.current = 0;
        oldestRef.current = 0;
        initializedRef.current = false;
        setHasOlder(false);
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
                            {lines.length} {t("logs_lines")}
                        </span>
                    )}
                </div>

                <div className="log-toolbar-actions">
                    {source === "mpv" && mpvCustomPath && (
                        <button
                            className="btn log-toolbar-btn"
                            onClick={handleResetMpvLog}
                            title={t("logs_reset_mpv_title")}
                        >
                            {t("logs_reset_mpv")}
                        </button>
                    )}
                    {source === "mpv" && (
                        <button
                            className="btn log-toolbar-btn"
                            onClick={() => void handlePickMpvLog()}
                            title={effectiveMpvPath ?? undefined}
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
                    <button
                        className="btn log-toolbar-btn btn-with-icon"
                        title={t("logs_diag_copy_tip")}
                        disabled={copyingDiag}
                        onClick={() => void handleCopyRecentDiagnostic()}
                    >
                        <CopyGlyph />
                        <span>{t("logs_diag_copy")}</span>
                    </button>
                    <input
                        className="input log-filter-input"
                        placeholder={t("logs_filter")}
                        value={filter}
                        onChange={(e) => setFilter(e.target.value)}
                    />
                    <button
                        className={`btn log-toolbar-btn${anon ? " btn-ink" : ""}`}
                        title={t("logs_anon_title")}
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
                            {displayed.map((line, i) => (
                                <LogLineView key={i} raw={line} />
                            ))}
                        </>
                    )}
                </div>
                {!autoScroll && (
                    <button
                        className="btn btn-ink log-toolbar-btn log-bottom-fab"
                        onClick={() => {
                            if (bodyRef.current)
                                bodyRef.current.scrollTop = bodyRef.current.scrollHeight;
                            setAutoScroll(true);
                        }}
                    >
                        {t("logs_bottom")}
                    </button>
                )}
            </div>
        </div>
    );
}
