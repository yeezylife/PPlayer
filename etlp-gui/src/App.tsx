import {
    memo,
    useState,
    useEffect,
    useCallback,
    useRef,
    useLayoutEffect,
    useMemo,
    type MouseEvent,
} from "react";
import { usePlatform } from "./hooks/usePlatform";
import { useDocumentVisible } from "./hooks/useDocumentVisible";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useI18n } from "./i18n";
import type { I18nKey } from "./i18n";
import { I18nProvider } from "./i18n/provider";
import { ErrorBoundary } from "./components/ErrorBoundary";
import {
    KisekiDefs,
    KisekiLiveLogo,
    KisekiStaticLogo,
    type LogoAnim,
} from "./components/KisekiLogo";
import {
    type DisplaySettings,
    loadDisplay,
    applyDisplay,
    displayZoomFactor,
} from "./display";
import Overview from "./pages/Overview";
import Settings, { type SectionTab } from "./pages/Settings";
import Logs from "./pages/Logs";
import { formatUptimeShort } from "./uptime";
import { mapUpdateError } from "./updateHelpers";

export type { ThemeMode, LangMode, DisplaySettings } from "./display";

export interface MappingJumpIntent {
    seq: number;
    prefill?: string;
}

/** Five number-free primary sections of the topbar. */
export type SectionId = "overview" | "play" | "sync" | "logs" | "prefs";

/** Server status reported by `get_server_status`. */
export interface ServerStatus {
    running: boolean;
    port: number;
    /** Seconds since the service started, or null while stopped. */
    uptime_secs: number | null;
}

let pendingAboutPromise: Promise<boolean> | null = null;
let pendingOverviewPromise: Promise<boolean> | null = null;

/**
 * Consume the backend pending-About flag, deduplicating concurrent calls
 * (React.StrictMode double-mounts share one IPC round-trip, so the flag
 * cannot be consumed by a mount that is already cancelled while the live
 * mount sees `false`). The cache clears once settled, so a later remount
 * queries afresh instead of reusing a stale `false`.
 */
function takePendingAbout(): Promise<boolean> {
    if (!pendingAboutPromise) {
        const promise = invoke<boolean>("take_pending_about").catch(() => false);
        pendingAboutPromise = promise;
        void promise.then(() => {
            if (pendingAboutPromise === promise) {
                pendingAboutPromise = null;
            }
        });
    }
    return pendingAboutPromise;
}

/**
 * Consume the backend pending-Overview flag and mark this frontend ready
 * for live "navigate-overview" events, deduplicating concurrent calls
 * across React.StrictMode double-mounts like takePendingAbout. Unlike a
 * plain cached promise, a failed invoke is retried (the backend stays
 * not-ready until one succeeds, so a single IPC failure would otherwise
 * suppress every future notification click), and the module cache
 * clears once settled so a later remount queries afresh instead of
 * reusing a stale/failed result forever.
 */
function takePendingOverview(): Promise<boolean> {
    if (!pendingOverviewPromise) {
        const attempt = async (retriesLeft: number): Promise<boolean> => {
            try {
                return await invoke<boolean>("take_pending_overview");
            } catch {
                if (retriesLeft <= 0) {
                    return false;
                }
                await new Promise((resolve) => setTimeout(resolve, 500));
                return attempt(retriesLeft - 1);
            }
        };
        const promise = attempt(4);
        pendingOverviewPromise = promise;
        void promise.then(() => {
            if (pendingOverviewPromise === promise) {
                pendingOverviewPromise = null;
            }
        });
    }
    return pendingOverviewPromise;
}

// ── Topbar icons (crisp vectors only, zero emoji) ──────────────────────────────

function IconMinimize() {
    return (
        <svg
            width="10"
            height="10"
            viewBox="0 0 10 10"
            aria-hidden="true"
            focusable="false"
        >
            <path d="M1 5h8" stroke="currentColor" strokeWidth="1.1" />
        </svg>
    );
}

function IconMaximize() {
    return (
        <svg
            width="10"
            height="10"
            viewBox="0 0 10 10"
            aria-hidden="true"
            focusable="false"
        >
            <rect
                x="1.5"
                y="1.5"
                width="7"
                height="7"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.1"
            />
        </svg>
    );
}

function IconClose() {
    return (
        <svg
            width="10"
            height="10"
            viewBox="0 0 10 10"
            aria-hidden="true"
            focusable="false"
        >
            <path
                d="M1.8 1.8 8.2 8.2M8.2 1.8 1.8 8.2"
                stroke="currentColor"
                strokeWidth="1.15"
            />
        </svg>
    );
}

function WindowControls() {
    const win = getCurrentWindow();
    const runWindowAction =
        (action: () => Promise<void>) => (event: MouseEvent<HTMLButtonElement>) => {
            event.stopPropagation();
            void action();
        };

    return (
        <div className="right-area" data-tauri-drag-region aria-label="Window controls">
            <button
                type="button"
                className="win-btn"
                aria-label="Minimize"
                onClick={runWindowAction(() => win.minimize())}
            >
                <IconMinimize />
            </button>
            <button
                type="button"
                className="win-btn"
                aria-label="Maximize or restore"
                onClick={runWindowAction(() => win.toggleMaximize())}
            >
                <IconMaximize />
            </button>
            <button
                type="button"
                className="win-btn close"
                aria-label="Close"
                onClick={runWindowAction(() => win.close())}
            >
                <IconClose />
            </button>
        </div>
    );
}

// ── Toast ───────────────────────────────────────────────────────────────────────

export interface Toast {
    id: number;
    message: string;
    error: boolean;
}

// ── About modal ─────────────────────────────────────────────────────────────────

// The app version is a compile-time constant, but the About modal remounts on
// every open. Cache it module-level so reopening skips the IPC round-trip and
// the brief placeholder flash. (No freshness concern: it never changes.)
let cachedVersion: string | null = null;

function AboutCard({
    brandName,
    iconUrl,
    onClose,
}: {
    brandName: string;
    /** Only rendered when the user explicitly picked a custom app icon. */
    iconUrl: string | null;
    onClose: () => void;
}) {
    const t = useI18n();
    const [version, setVersion] = useState(cachedVersion ?? "0.1.0");

    useEffect(() => {
        if (cachedVersion) return;
        invoke<string>("get_app_version")
            .then((v) => {
                cachedVersion = v;
                setVersion(v);
            })
            .catch(() => {});
    }, []);

    const openLink = async (url: string) => {
        try {
            await openUrl(url);
        } catch {
            window.open(url, "_blank");
        }
    };

    return (
        <div className="modal-card" onClick={(e) => e.stopPropagation()}>
            <button className="modal-close" onClick={onClose} aria-label="Close">
                <IconClose />
            </button>

            {iconUrl ? (
                <img
                    className="about-icon"
                    src={iconUrl}
                    alt=""
                    onError={(e) => {
                        (e.target as HTMLImageElement).style.display = "none";
                    }}
                />
            ) : (
                <KisekiStaticLogo size={64} className="about-icon" />
            )}

            <div className="about-name">{brandName}</div>
            <div className="about-version">
                {t("about_version_label")} {version}
            </div>

            <div className="about-links">
                <button
                    className="about-link-btn"
                    title="GitHub"
                    onClick={() =>
                        void openLink("https://github.com/PiliPili-Squad/Kiseki")
                    }
                >
                    <svg viewBox="0 0 24 24" width="20" height="20" fill="currentColor">
                        <path d="M12 2C6.477 2 2 6.477 2 12c0 4.418 2.865 8.166 6.839 9.489.5.092.682-.217.682-.482 0-.237-.009-.868-.013-1.703-2.782.604-3.369-1.342-3.369-1.342-.454-1.155-1.11-1.463-1.11-1.463-.908-.62.069-.608.069-.608 1.003.07 1.531 1.03 1.531 1.03.892 1.529 2.341 1.087 2.91.832.092-.647.35-1.088.636-1.338-2.22-.253-4.555-1.113-4.555-4.951 0-1.093.39-1.988 1.029-2.688-.103-.253-.446-1.272.098-2.65 0 0 .84-.27 2.75 1.026A9.564 9.564 0 0 1 12 6.844a9.59 9.59 0 0 1 2.504.337c1.909-1.296 2.747-1.027 2.747-1.027.546 1.379.202 2.398.1 2.651.64.7 1.028 1.595 1.028 2.688 0 3.848-2.339 4.695-4.566 4.943.359.309.678.92.678 1.855 0 1.338-.012 2.419-.012 2.747 0 .268.18.58.688.482A10.019 10.019 0 0 0 22 12c0-5.523-4.477-10-10-10z" />
                    </svg>
                </button>
                <button
                    className="about-link-btn"
                    title="Greasy Fork (Tampermonkey)"
                    onClick={() =>
                        void openLink("https://greasyfork.org/scripts/613472-kiseki")
                    }
                >
                    <svg
                        xmlns="http://www.w3.org/2000/svg"
                        viewBox="0 0 24 24"
                        width="20"
                        height="20"
                        fill="currentColor"
                    >
                        <path d="M5.955.002C3-.071.275 2.386.043 5.335c-.069 3.32-.011 6.646-.03 9.969c.06 1.87-.276 3.873.715 5.573c1.083 2.076 3.456 3.288 5.77 3.105c4.003-.011 8.008.022 12.011-.017c2.953-.156 5.478-2.815 5.482-5.772c-.007-4.235.023-8.473-.015-12.708C23.82 2.533 21.16.007 18.205.003c-4.083-.005-8.167 0-12.25-.002zm.447 12.683c2.333-.046 4.506 1.805 4.83 4.116c.412 2.287-1.056 4.716-3.274 5.411c-2.187.783-4.825-.268-5.874-2.341c-1.137-2.039-.52-4.827 1.37-6.197a4.9 4.9 0 0 1 2.948-.99zm11.245 0c2.333-.046 4.505 1.805 4.829 4.116c.413 2.287-1.056 4.716-3.273 5.411c-2.188.783-4.825-.268-5.875-2.341c-1.136-2.039-.52-4.827 1.37-6.197a4.9 4.9 0 0 1 2.949-.99z" />
                    </svg>
                </button>
            </div>

            <div className="about-credits">
                <div>
                    {t("about_thanks")}&nbsp;
                    <a
                        href="#"
                        onClick={(e) => {
                            e.preventDefault();
                            void openLink("https://github.com/kjtsune/embyToLocalPlayer");
                        }}
                    >
                        embyToLocalPlayer
                    </a>
                    &nbsp;{t("about_thanks_desc")}
                </div>
                <div style={{ marginTop: 8 }}>
                    © 2024–2026 PiliPili-Squad &amp; PiliPili Team · GPL-3.0 ·{" "}
                    <a
                        href="#"
                        onClick={(e) => {
                            e.preventDefault();
                            void openLink("https://github.com/PiliPili-Squad/Kiseki");
                        }}
                    >
                        PiliPili-Squad/Kiseki
                    </a>
                </div>
            </div>
        </div>
    );
}

function AboutModal({
    brandName,
    iconUrl,
    onClose,
}: {
    brandName: string;
    iconUrl: string | null;
    onClose: () => void;
}) {
    return (
        <div className="modal-overlay" onClick={onClose}>
            <AboutCard brandName={brandName} iconUrl={iconUrl} onClose={onClose} />
        </div>
    );
}

// ── Navigation model ────────────────────────────────────────────────────────────

const VALID_SECTIONS: SectionId[] = ["overview", "play", "sync", "logs", "prefs"];

interface SubTabDef {
    id: string;
    labelKey: I18nKey;
}

/** Secondary tabs per primary section. The container stays mounted so the
 *  underline indicator glides bidirectionally instead of resetting to 0. */
const SUB_TABS: Record<Exclude<SectionId, "overview">, SubTabDef[]> = {
    play: [
        { id: "player", labelKey: "sub_player" },
        { id: "version-prefer", labelKey: "sub_version_prefer" },
    ],
    sync: [
        { id: "bangumi", labelKey: "sub_bangumi" },
        { id: "trakt", labelKey: "sub_trakt" },
    ],
    logs: [
        { id: "app", labelKey: "sub_logs_app" },
        { id: "mpv", labelKey: "sub_logs_mpv" },
    ],
    prefs: [
        { id: "system", labelKey: "sub_prefs_system" },
        { id: "network", labelKey: "sub_prefs_network" },
        { id: "config", labelKey: "sub_prefs_config" },
    ],
};

const TOP_TABS: { id: SectionId; labelKey: I18nKey }[] = [
    { id: "overview", labelKey: "nav_top_overview" },
    { id: "play", labelKey: "nav_top_play" },
    { id: "sync", labelKey: "nav_top_sync" },
    { id: "logs", labelKey: "nav_top_logs" },
    { id: "prefs", labelKey: "nav_top_prefs" },
];

const DEFAULTS_SUB: Record<string, string> = {
    play: "player",
    sync: "bangumi",
    logs: "app",
    prefs: "system",
};

const NAV_STATE_KEY = "etlp-nav-state";
const LEGACY_LAST_TAB_KEY = "etlp-last-tab";

/** Map a legacy leaf tab id onto the new section + sub-tab pair. */
function migrateLegacyTab(tab: string): { section: SectionId; sub?: string } {
    switch (tab) {
        case "player":
            return { section: "play", sub: "player" };
        case "version-prefer":
            return { section: "play", sub: "version-prefer" };
        case "bangumi":
            return { section: "sync", sub: "bangumi" };
        case "trakt":
            return { section: "sync", sub: "trakt" };
        case "logs":
            return { section: "logs", sub: "app" };
        case "system":
            return { section: "prefs", sub: "system" };
        case "network":
            return { section: "prefs", sub: "network" };
        case "download":
            return { section: "prefs", sub: "network" };
        case "config":
            return { section: "prefs", sub: "config" };
        default:
            return { section: "overview" };
    }
}

function loadNavState(): { section: SectionId; subs: Record<string, string> } {
    const fallback = { section: "overview" as SectionId, subs: { ...DEFAULTS_SUB } };
    try {
        const raw = localStorage.getItem(NAV_STATE_KEY);
        if (raw) {
            const parsed = JSON.parse(raw) as {
                section?: string;
                subs?: Record<string, string>;
            };
            const section = VALID_SECTIONS.includes(parsed.section as SectionId)
                ? (parsed.section as SectionId)
                : "overview";
            const subs = { ...DEFAULTS_SUB };
            for (const key of Object.keys(DEFAULTS_SUB)) {
                const candidate = parsed.subs?.[key];
                const tabs = SUB_TABS[key as keyof typeof SUB_TABS];
                if (candidate && tabs.some((tab) => tab.id === candidate)) {
                    subs[key] = candidate;
                }
            }
            return { section, subs };
        }
        const legacy = localStorage.getItem(LEGACY_LAST_TAB_KEY);
        if (legacy) {
            const mapped = migrateLegacyTab(legacy);
            const subs = { ...DEFAULTS_SUB };
            if (mapped.sub && mapped.section !== "overview") {
                subs[mapped.section] = mapped.sub;
            }
            return { section: mapped.section, subs };
        }
    } catch {
        /* ignore corrupted storage */
    }
    return fallback;
}

// ── Update types ────────────────────────────────────────────────────────────────

export interface UpdateInfo {
    current: string;
    latest: string;
    has_update: boolean;
    url: string;
    channel?: "stable" | "nightly";
}

/** Live progress frame emitted by the backend on the `update-progress` event. */
export interface UpdateProgressEvent {
    /** Pipeline stage: download → extract (portable only) → install. */
    phase: "download" | "extract" | "install";
    /** Units done so far (bytes while downloading, entries while extracting). */
    received: number;
    /** Total units; 0 when unknown, rendered as an indeterminate bar. */
    total: number;
}

/** Shared update-install controller lifted to App so tab switches keep progress. */
export interface UpdateInstallState {
    downloading: boolean;
    progress: UpdateProgressEvent | null;
    error: string | null;
    startInstall: (version: string, channel?: string | null) => Promise<void>;
}

interface CustomIconInfo {
    data_url: string;
}

// Stores the version the user dismissed so the banner stays hidden until a
// newer release appears.
const UPDATE_DISMISS_KEY = "etlp-update-dismissed";

/** Whole-number percent for a progress frame, or null when indeterminate. */
function progressPercent(p: UpdateProgressEvent | null): number | null {
    if (!p || p.total <= 0) return null;
    return Math.min(100, Math.round((p.received / p.total) * 100));
}

// Whether dotted-numeric version `a` is strictly newer than `b`. Mirrors the
// backend `version_gt`: compared component by component, non-numeric suffixes
// ignored, missing trailing components count as zero. Used for the dismiss gate
// so a lingering (or differently formatted) dismissed tag can never hide a
// genuinely newer release the way an exact-string match would.
function isVersionNewer(a: string, b: string): boolean {
    if (a.startsWith("nightly") || b.startsWith("nightly")) {
        return a !== b;
    }
    const parse = (s: string) => s.split(".").map((p) => parseInt(p, 10) || 0);
    const av = parse(a);
    const bv = parse(b);
    for (let i = 0; i < Math.max(av.length, bv.length); i++) {
        const x = av[i] ?? 0;
        const y = bv[i] ?? 0;
        if (x !== y) return x > y;
    }
    return false;
}

/**
 * Optional topbar service readout (`127.0.0.1:{port} · {uptime}`).
 *
 * Owns its own 1-second ticker so the per-second update re-renders this leaf
 * only — never `AppInner` or the always-mounted `<Logs>` buffer. The ticker
 * runs only while the service is running and the readout is actually visible
 * (window shown + `showTopbarStatus` enabled); otherwise it stays idle and
 * falls back to the authoritative value from the 5s status poll.
 */
const TopbarStatus = memo(function TopbarStatus({
    running,
    port,
    uptimeSecs,
    visible,
}: {
    running: boolean;
    port: number;
    /** Authoritative seconds-since-start from the backend, or null when stopped. */
    uptimeSecs: number | null;
    /** Whether the readout can be seen at all (window shown + pref enabled). */
    visible: boolean;
}) {
    const t = useI18n();
    const [uptime, setUptime] = useState(uptimeSecs ?? 0);

    useEffect(() => {
        if (!running || uptimeSecs == null) {
            const reset = setTimeout(() => setUptime(0), 0);
            return () => clearTimeout(reset);
        }
        // Anchor to the backend value and re-anchor on every poll refresh so
        // wall-clock drift cannot accumulate.
        const anchoredAt = Date.now();
        const sync = setTimeout(() => setUptime(uptimeSecs), 0);
        if (!visible) return () => clearTimeout(sync);
        const iv = setInterval(() => {
            setUptime(uptimeSecs + Math.floor((Date.now() - anchoredAt) / 1000));
        }, 1000);
        return () => {
            clearTimeout(sync);
            clearInterval(iv);
        };
    }, [running, uptimeSecs, visible]);

    const addr = `127.0.0.1:${port}`;
    return (
        <div className="left-svc">
            <span className={`svc-dot${running ? "" : " off"}`} />
            <span>
                {running
                    ? `${addr} · ${formatUptimeShort(uptime)}`
                    : `${addr} · ${t("ov_stopped")}`}
            </span>
        </div>
    );
});

// Cache the initial startup-update query across StrictMode's double-mount so a
// WebView remount does not repeat the IPC round-trip.
let startupUpdatePromise: Promise<UpdateInfo | null> | null = null;
let postUpdateNotified = false;
const LAST_RUN_VERSION_KEY = "etlp_last_run_version";

interface AppInnerProps {
    display: DisplaySettings;
    onDisplayChange: (patch: Partial<DisplaySettings>) => void;
}

function AppInner({ display, onDisplayChange }: AppInnerProps) {
    const t = useI18n();
    const platform = usePlatform();
    const documentVisible = useDocumentVisible();
    const initialNav = useMemo(() => loadNavState(), []);
    const [section, setSection] = useState<SectionId>(initialNav.section);
    const [subs, setSubs] = useState<Record<string, string>>(initialNav.subs);
    const [toasts, setToasts] = useState<Toast[]>([]);
    const [showAbout, setShowAbout] = useState(false);
    const [mappingJump, setMappingJump] = useState<MappingJumpIntent | null>(null);
    const mappingJumpSeqRef = useRef(0);
    const [update, setUpdate] = useState<UpdateInfo | null>(null);
    const [downloadingUpdate, setDownloadingUpdate] = useState(false);
    const [updateProgress, setUpdateProgress] = useState<UpdateProgressEvent | null>(
        null,
    );
    const [updateInstallErr, setUpdateInstallErr] = useState<string | null>(null);
    const installToastedRef = useRef(false);
    const downloadingUpdateRef = useRef(false);
    const [windowFocused, setWindowFocused] = useState(true);
    const [customIconUrl, setCustomIconUrl] = useState<string | null>(null);
    const toastIdRef = useRef(0);
    const brandName = display.customBrandName.trim() || t("app_name");
    const appIconUrl = customIconUrl ?? null;

    // ── Local service status (drives the brand button + topbar readout) ───────
    const [status, setStatus] = useState<ServerStatus>({
        running: false,
        port: 58000,
        uptime_secs: null,
    });
    const [serverBusy, setServerBusy] = useState(false);
    const statusLoadedRef = useRef(false);
    const prevRunningRef = useRef<boolean | null>(null);
    const [logoAnim, setLogoAnim] = useState<LogoAnim>("none");
    const [logoAnimKey, setLogoAnimKey] = useState(0);

    const addToast = useCallback((message: string, error = false) => {
        const id = ++toastIdRef.current;
        setToasts((prev) => [...prev, { id, message, error }]);
        setTimeout(() => setToasts((prev) => prev.filter((tst) => tst.id !== id)), 3000);
    }, []);

    const refreshStatus = useCallback(async () => {
        try {
            const s = await invoke<ServerStatus>("get_server_status");
            if (!statusLoadedRef.current) {
                prevRunningRef.current = s.running;
                statusLoadedRef.current = true;
            }
            // Keep the previous object identity when nothing changed so an
            // idle service does not trigger a re-render on every poll.
            setStatus((prev) =>
                prev.running === s.running &&
                prev.port === s.port &&
                prev.uptime_secs === s.uptime_secs
                    ? prev
                    : s,
            );
        } catch {
            /* ignore: service status is best-effort */
        }
    }, []);

    useEffect(() => {
        if (!documentVisible) return;
        const init = setTimeout(() => void refreshStatus(), 0);
        const iv = setInterval(() => void refreshStatus(), 5000);
        return () => {
            clearTimeout(init);
            clearInterval(iv);
        };
    }, [refreshStatus, documentVisible]);

    // The live per-second uptime lives inside `<TopbarStatus>` (and in the
    // Overview empty state), so `AppInner` and the kept-mounted `<Logs>` panel
    // never re-render on a 1s tick. Here we only need a poll-accurate label for
    // the brand-button hover tooltip.
    const uptimeLabel = formatUptimeShort(status.uptime_secs ?? 0);
    const serviceAddr = `127.0.0.1:${status.port}`;

    // Cold-start anti-flash guard: the first backend status load establishes
    // the baseline (no animation), only a subsequent user-driven change plays
    // the ignite / offline motion. Rebuilding the WebView from the tray while
    // the service is already running therefore renders calmly.
    useEffect(() => {
        if (!statusLoadedRef.current) return;
        const prev = prevRunningRef.current;
        if (prev === null) {
            prevRunningRef.current = status.running;
            return;
        }
        if (prev === status.running) return;
        prevRunningRef.current = status.running;
        setLogoAnim(status.running ? "just-started" : "just-stopped");
        setLogoAnimKey((k) => k + 1);
        const ms = status.running ? 1150 : 640;
        const id = setTimeout(() => setLogoAnim("none"), ms);
        return () => clearTimeout(id);
    }, [status.running]);

    const toggleService = useCallback(async () => {
        if (serverBusy) return;
        setServerBusy(true);
        try {
            if (status.running) {
                await invoke("stop_server");
                setStatus((s) => ({ ...s, running: false, uptime_secs: null }));
                addToast(t("toast_stopped"));
            } else {
                const port = await invoke<number>("start_server");
                setStatus({ running: true, port, uptime_secs: 0 });
                addToast(t("toast_started", { port }));
            }
        } catch (e) {
            addToast(
                `${t(status.running ? "toast_stop_failed" : "toast_start_failed")}: ${String(e)}`,
                true,
            );
        } finally {
            setServerBusy(false);
        }
    }, [status.running, serverBusy, addToast, t]);

    // The service status + address stay reachable on hover even when the
    // optional topbar readout is turned off.
    const brandTooltip = status.running
        ? t("topbar_brand_running_tip", { addr: serviceAddr, uptime: uptimeLabel })
        : `${t("topbar_brand_stopped_tip")} · ${serviceAddr}`;

    // ── Startup update result ──────────────────────────────────────────────────
    // The scheduled startup check runs in the Rust backend (independent of this
    // WebView, so silent starts and destroyed windows still check). Read the
    // stored result on mount and listen for the live `update-available` push
    // when it completes after the window is already open.
    useEffect(() => {
        let cancelled = false;
        const applyUpdate = (info: UpdateInfo | null | undefined) => {
            if (cancelled || !info?.has_update) return;
            // Re-surface whenever the release is strictly newer than the one
            // the user last dismissed (semver compare, not exact-string match
            // — an older or differently formatted dismissed tag must never
            // hide a genuinely newer release).
            const dismissed = localStorage.getItem(UPDATE_DISMISS_KEY);
            if (dismissed && !isVersionNewer(info.latest, dismissed)) return;
            setUpdate(info);
        };
        const fetchStored = () => {
            if (!startupUpdatePromise) {
                startupUpdatePromise = invoke<UpdateInfo | null>(
                    "get_startup_update",
                ).catch(() => null);
            }
            startupUpdatePromise.then((info) => {
                if (!cancelled) applyUpdate(info);
            });
        };
        let unlisten: (() => void) | undefined;
        // Register the live listener before reading the stored result so a
        // check completing between the two can never be missed.
        listen<UpdateInfo>("update-available", (e) => applyUpdate(e.payload))
            .then((fn) => {
                if (cancelled) {
                    fn();
                    return;
                }
                unlisten = fn;
                fetchStored();
            })
            .catch(fetchStored);
        return () => {
            cancelled = true;
            unlisten?.();
        };
    }, []);

    // Post-update confirmation: compare the running version against the last
    // recorded version in localStorage and show a one-shot toast after an upgrade.
    useEffect(() => {
        if (postUpdateNotified) return;
        let cancelled = false;
        const checkPostUpdate = async () => {
            try {
                const ver = cachedVersion ?? (await invoke<string>("get_app_version"));
                cachedVersion = ver;
                if (cancelled || postUpdateNotified) return;
                postUpdateNotified = true;
                const prev = localStorage.getItem(LAST_RUN_VERSION_KEY);
                localStorage.setItem(LAST_RUN_VERSION_KEY, ver);
                if (prev && prev !== ver) {
                    const displayVer =
                        ver.startsWith("nightly") || ver.startsWith("v")
                            ? ver
                            : `v${ver}`;
                    addToast(t("ov_update_completed", { version: displayVer }));
                }
            } catch {
                /* ignore */
            }
        };
        void checkPostUpdate();
        return () => {
            cancelled = true;
        };
    }, [addToast, t]);

    // Single app-level listener for backend `update-progress` frames so tab
    // switches between Overview and Settings never drop the progress bar.
    useEffect(() => {
        let cancelled = false;
        let unlisten: (() => void) | undefined;
        listen<UpdateProgressEvent>("update-progress", (e) => {
            setUpdateProgress(e.payload);
            if (e.payload.phase === "install" && !installToastedRef.current) {
                installToastedRef.current = true;
                addToast(t("ov_update_installing"));
            }
        })
            .then((fn) => {
                if (cancelled) {
                    fn();
                } else {
                    unlisten = fn;
                }
            })
            .catch(() => {});
        return () => {
            cancelled = true;
            unlisten?.();
        };
    }, [addToast, t]);

    const startInstallUpdate = useCallback(
        async (version: string, channel?: string | null) => {
            if (downloadingUpdateRef.current) return;
            downloadingUpdateRef.current = true;
            setDownloadingUpdate(true);
            setUpdateInstallErr(null);
            setUpdateProgress(null);
            installToastedRef.current = false;
            try {
                const exiting = await invoke<boolean>("download_and_apply_update", {
                    version,
                    channel: channel ?? null,
                });
                if (!exiting) {
                    downloadingUpdateRef.current = false;
                    setDownloadingUpdate(false);
                }
            } catch (e) {
                const raw = String(e);
                const alreadyInProgress = raw.includes("update already in progress");
                const msg = mapUpdateError(e, t) ?? raw;
                addToast(msg, true);
                if (!alreadyInProgress) {
                    setUpdateInstallErr(msg);
                }
                downloadingUpdateRef.current = false;
                setDownloadingUpdate(false);
            }
        },
        [addToast, t],
    );

    const updateInstall: UpdateInstallState = {
        downloading: downloadingUpdate,
        progress: updateProgress,
        error: updateInstallErr,
        startInstall: startInstallUpdate,
    };

    useEffect(() => {
        let cancelled = false;
        invoke<CustomIconInfo | null>("get_custom_app_icon")
            .then((info) => {
                if (!cancelled) setCustomIconUrl(info?.data_url ?? null);
            })
            .catch(() => {});
        return () => {
            cancelled = true;
        };
    }, []);

    const dismissUpdate = useCallback(() => {
        setUpdate((u) => {
            if (u) localStorage.setItem(UPDATE_DISMISS_KEY, u.latest);
            return null;
        });
    }, []);

    useEffect(() => {
        document.body.className = platform !== "unknown" ? `platform-${platform}` : "";
    }, [platform]);

    useEffect(() => {
        const win = getCurrentWindow();
        let cancelled = false;
        let unlisten: (() => void) | undefined;

        win.isFocused()
            .then((focused) => {
                if (!cancelled) setWindowFocused(focused);
            })
            .catch(() => {});

        win.onFocusChanged(({ payload }) => {
            setWindowFocused(payload);
        })
            .then((fn) => {
                unlisten = fn;
            })
            .catch(() => {});

        return () => {
            cancelled = true;
            unlisten?.();
        };
    }, []);

    useEffect(() => {
        let cancelled = false;
        let unlisten: (() => void) | undefined;
        // Register the listener first and only then consume the pending
        // flag: an About click before registration completes loses its
        // event but is compensated by the flag, and a click after
        // registration is handled by the listener directly. Consuming
        // first would leave a gap where both are missed.
        listen("show-about", () => {
            // Consume the one-shot flag the tray action set, so recreating
            // the window later does not reopen About spuriously. This must
            // be a fresh invoke, not the deduplicated one: the flag may
            // have been set after an in-flight initial query started.
            invoke<boolean>("take_pending_about").catch(() => false);
            setShowAbout(true);
        })
            .then((fn) => {
                if (cancelled) {
                    fn();
                    return;
                }
                unlisten = fn;
                return takePendingAbout().then((pending) => {
                    if (!cancelled && pending) {
                        setShowAbout(true);
                    }
                });
            })
            .catch(() => {
                // Listener registration failed; still consume the flag so
                // a cold-start About is not lost with it.
                if (!cancelled) {
                    void takePendingAbout().then((pending) => {
                        if (!cancelled && pending) {
                            setShowAbout(true);
                        }
                    });
                }
            });
        return () => {
            cancelled = true;
            unlisten?.();
        };
    }, []);

    // ── Navigation handlers ────────────────────────────────────────────────────
    const activeSub =
        section === "overview" ? "" : (subs[section] ?? DEFAULTS_SUB[section]);

    useEffect(() => {
        try {
            localStorage.setItem(NAV_STATE_KEY, JSON.stringify({ section, subs }));
            localStorage.removeItem(LEGACY_LAST_TAB_KEY);
        } catch {
            /* ignore */
        }
    }, [section, subs]);

    const handleSectionChange = useCallback((id: SectionId) => {
        setSection(id);
        if (id !== "sync") setMappingJump(null);
    }, []);

    const handleSubChange = useCallback(
        (sub: string) => {
            if (section === "overview") return;
            setSubs((prev) => ({ ...prev, [section]: sub }));
            if (!(section === "sync" && sub === "bangumi")) setMappingJump(null);
        },
        [section],
    );

    const handleOpenBangumiMapping = useCallback((prefill?: string) => {
        setSection("sync");
        setSubs((prev) => ({ ...prev, sync: "bangumi" }));
        const seq = ++mappingJumpSeqRef.current;
        setMappingJump({ seq, prefill });
    }, []);

    const handleOpenBangumiSync = useCallback(() => {
        setSection("sync");
        setSubs((prev) => ({ ...prev, sync: "bangumi" }));
    }, []);

    const handleConsumeMappingJump = useCallback((seq: number) => {
        setMappingJump((prev) => (prev && prev.seq === seq ? null : prev));
    }, []);

    useEffect(() => {
        let cancelled = false;
        let unlisten: (() => void) | undefined;
        const goOverview = () => handleSectionChange("overview");

        // Register the live listener before signaling backend readiness,
        // retrying registration: without a listener the backend must stay
        // not-ready (clicks queue as PENDING), and giving up after one
        // failure would strand that queue until a full page reload.
        const register = async (retriesLeft: number): Promise<void> => {
            try {
                const fn = await listen("navigate-overview", goOverview);
                if (cancelled) {
                    fn();
                    return;
                }
                unlisten = fn;
            } catch {
                if (cancelled || retriesLeft <= 0) {
                    return;
                }
                await new Promise((resolve) => setTimeout(resolve, 500));
                return register(retriesLeft - 1);
            }
            const pending = await takePendingOverview();
            if (!cancelled && pending) {
                goOverview();
            }
        };
        void register(4);

        return () => {
            cancelled = true;
            unlisten?.();
        };
    }, [handleSectionChange]);

    // ── Sliding indicators ─────────────────────────────────────────────────────
    const navShellRef = useRef<HTMLElement>(null);
    const navSliderRef = useRef<HTMLSpanElement>(null);
    const subTabsRef = useRef<HTMLDivElement>(null);
    const subSliderRef = useRef<HTMLSpanElement>(null);

    const syncIndicator = useCallback(
        (container: HTMLElement | null, slider: HTMLSpanElement | null) => {
            if (!container || !slider) return;
            const active = container.querySelector<HTMLElement>(".is-active-tab");
            if (!active) return;
            const apply = () => {
                const baseWidth = container.clientWidth;
                if (!baseWidth || !active.offsetWidth) return;
                // The indicator spans the whole tab strip and is sized with
                // scaleX (transform only): no width transition triggers layout
                // on every animation frame.
                const scale = active.offsetWidth / baseWidth;
                slider.style.transform = `translateX(${active.offsetLeft}px) scaleX(${scale})`;
                if (slider.classList.contains("nav-slider")) {
                    // `scaleX` compresses horizontal corner radii too; widen
                    // the local horizontal radius so the rendered pill keeps
                    // its CSS 5.5px radius instead of turning pointy.
                    slider.style.borderRadius = `${(5.5 / scale).toFixed(3)}px / 5.5px`;
                }
            };
            if (slider.dataset.ready !== "1") {
                // First placement must not animate in from x = 0.
                slider.style.transition = "none";
                apply();
                slider.dataset.ready = "1";
                requestAnimationFrame(() => {
                    slider.style.transition = "";
                });
                return;
            }
            apply();
        },
        [],
    );

    const syncNav = useCallback(
        () => syncIndicator(navShellRef.current, navSliderRef.current),
        [syncIndicator],
    );
    const syncSub = useCallback(
        () => syncIndicator(subTabsRef.current, subSliderRef.current),
        [syncIndicator],
    );

    useLayoutEffect(() => {
        syncNav();
    }, [
        section,
        display.navStyle,
        display.uiStyle,
        display.fontSize,
        display.lang,
        syncNav,
    ]);

    useLayoutEffect(() => {
        syncSub();
    }, [section, activeSub, display.uiStyle, display.fontSize, display.lang, syncSub]);

    useEffect(() => {
        const handler = () => {
            syncNav();
            syncSub();
        };
        const obs = new ResizeObserver(handler);
        if (navShellRef.current) obs.observe(navShellRef.current);
        if (subTabsRef.current) obs.observe(subTabsRef.current);
        window.addEventListener("resize", handler);
        return () => {
            obs.disconnect();
            window.removeEventListener("resize", handler);
        };
    }, [section, syncNav, syncSub]);

    // ── Render ─────────────────────────────────────────────────────────────────
    const isWindows = platform === "windows";

    const appClass = [
        "app",
        windowFocused ? "window-focused" : "window-blurred",
        "static-material",
    ].join(" ");

    const sectionSubTabs = section === "overview" ? null : SUB_TABS[section];
    const settingsLeaf = ((): SectionTab | null => {
        switch (section) {
            case "play":
                return activeSub === "version-prefer" ? "version-prefer" : "player";
            case "sync":
                return activeSub === "trakt" ? "trakt" : "bangumi";
            case "prefs":
                return activeSub === "network"
                    ? "network"
                    : activeSub === "config"
                      ? "config"
                      : "system";
            default:
                return null;
        }
    })();

    const bannerText = (() => {
        if (!update) return "";
        const version = update.latest;
        const raw = t("ov_update_available", { version });
        return version.startsWith("nightly") ? raw.replace(`v${version}`, version) : raw;
    })();

    const progressLabel = (() => {
        const phase = updateProgress?.phase ?? "download";
        const pct = progressPercent(updateProgress);
        const label =
            phase === "install"
                ? t("ov_update_installing")
                : phase === "extract"
                  ? t("ov_update_extracting")
                  : t("ov_update_downloading");
        return pct !== null && phase !== "install" ? `${label} ${pct}%` : label;
    })();

    const updateBanner = downloadingUpdate ? (
        <div className="update-banner update-banner-progress">
            <span className="update-banner-dot" />
            <div className="update-progress-body">
                <span className="update-progress-label">{progressLabel}</span>
                <div
                    className={`update-progress-track${
                        progressPercent(updateProgress) === null ? " indeterminate" : ""
                    }`}
                >
                    <div
                        className="update-progress-fill"
                        style={
                            progressPercent(updateProgress) !== null
                                ? { width: `${progressPercent(updateProgress)}%` }
                                : undefined
                        }
                    />
                </div>
            </div>
        </div>
    ) : update ? (
        <div className="update-banner">
            <span className="update-banner-dot" />
            <span className="update-banner-text">
                {updateInstallErr
                    ? `${t("ov_update_failed")}: ${updateInstallErr}`
                    : bannerText}
            </span>
            <button
                className="update-banner-btn"
                onClick={() =>
                    void updateInstall.startInstall(update.latest, update.channel ?? null)
                }
            >
                {t("ov_update_action")}
            </button>
            <button
                className="update-banner-close"
                title={t("ov_update_dismiss")}
                onClick={dismissUpdate}
            >
                <IconClose />
            </button>
        </div>
    ) : null;

    return (
        <div className={appClass} data-hidden={!documentVisible}>
            <KisekiDefs />

            <div className="atmos" aria-hidden="true">
                <div className="mist-top" />
            </div>

            <header
                className="topbar"
                data-tauri-drag-region
                onMouseDown={(event) => {
                    // Explicit Tauri v2 drag start on primary single-click over
                    // any non-interactive topbar chrome (e.g. empty brand/right
                    // space or readout text) without blocking double-click
                    // maximize or interactive controls.
                    if (event.button !== 0 || event.detail > 1) return;
                    const target = event.target as HTMLElement | null;
                    if (target?.closest("button, a, input, select, nav")) {
                        return;
                    }
                    void getCurrentWindow().startDragging();
                }}
                onDoubleClick={(event) => {
                    if (!isWindows) return;
                    // Only empty chrome should maximize: a double-click that
                    // lands on a control (nav tab, brand toggle, input…) must
                    // not also toggle the window.
                    const target = event.target as HTMLElement | null;
                    if (target?.closest("button, a, input, select, nav")) {
                        return;
                    }
                    void getCurrentWindow().toggleMaximize();
                }}
            >
                <div className="brand-area" data-tauri-drag-region>
                    <button
                        type="button"
                        className="brand-btn"
                        onClick={() => void toggleService()}
                        title={brandTooltip}
                        aria-label={brandTooltip}
                    >
                        <KisekiLiveLogo
                            running={status.running}
                            anim={logoAnim}
                            animKey={logoAnimKey}
                        />
                        {display.showBrandLogo && (
                            <span className="brand-name">{brandName}</span>
                        )}
                    </button>

                    <TopbarStatus
                        running={status.running}
                        port={status.port}
                        uptimeSecs={status.uptime_secs}
                        visible={documentVisible && Boolean(display.showTopbarStatus)}
                    />
                </div>

                <nav className="nav-shell" ref={navShellRef} aria-label="Primary">
                    <span className="nav-slider" ref={navSliderRef} />
                    {TOP_TABS.map((tab) => (
                        <button
                            key={tab.id}
                            type="button"
                            className={`nav-tab${section === tab.id ? " is-active-tab active" : ""}`}
                            onClick={() => handleSectionChange(tab.id)}
                        >
                            {t(tab.labelKey)}
                        </button>
                    ))}
                </nav>

                {isWindows && <WindowControls />}
                {!isWindows && (
                    <div
                        className="right-area"
                        data-tauri-drag-region
                        aria-hidden="true"
                    />
                )}
            </header>

            <main className="viewport">
                <div className="canvas">
                    {updateBanner}

                    {section === "overview" && (
                        <Overview
                            addToast={addToast}
                            status={status}
                            onOpenBangumiMapping={handleOpenBangumiMapping}
                            onOpenSync={handleOpenBangumiSync}
                        />
                    )}

                    {sectionSubTabs && (
                        <>
                            <div className="subnav-bar" key={section}>
                                <div className="subnav-tabs" ref={subTabsRef}>
                                    {sectionSubTabs.map((tab) => (
                                        <button
                                            key={tab.id}
                                            type="button"
                                            className={`subnav-tab${
                                                activeSub === tab.id
                                                    ? " is-active-tab active"
                                                    : ""
                                            }`}
                                            onClick={() => handleSubChange(tab.id)}
                                        >
                                            {t(tab.labelKey)}
                                        </button>
                                    ))}
                                    <span
                                        className="subnav-slider"
                                        ref={subSliderRef}
                                        aria-hidden="true"
                                    />
                                </div>
                            </div>

                            {settingsLeaf ? (
                                <Settings
                                    section={settingsLeaf}
                                    addToast={addToast}
                                    display={display}
                                    onDisplayChange={onDisplayChange}
                                    customIconUrl={customIconUrl}
                                    onCustomIconChange={setCustomIconUrl}
                                    onAbout={() => setShowAbout(true)}
                                    updateInstall={updateInstall}
                                    pendingMappingJump={mappingJump}
                                    onConsumeMappingJump={handleConsumeMappingJump}
                                />
                            ) : null}
                        </>
                    )}

                    {/* Logs stays mounted so its buffer survives tab switches;
                        polling pauses while hidden via the `active` prop. */}
                    <div style={{ display: section === "logs" ? "contents" : "none" }}>
                        <Logs
                            active={section === "logs"}
                            source={subs.logs === "mpv" ? "mpv" : "app"}
                            onSourceChange={(sub) =>
                                setSubs((prev) => ({ ...prev, logs: sub }))
                            }
                            addToast={addToast}
                        />
                    </div>
                </div>
            </main>

            <div className="toast-area">
                {toasts.map((tst) => (
                    <div key={tst.id} className={`toast${tst.error ? " error" : ""}`}>
                        {tst.message}
                    </div>
                ))}
            </div>

            {showAbout && (
                <AboutModal
                    brandName={brandName}
                    iconUrl={appIconUrl}
                    onClose={() => setShowAbout(false)}
                />
            )}
        </div>
    );
}

// ── Root ─────────────────────────────────────────────────────────────────────────

export default function App() {
    const [display, setDisplay] = useState<DisplaySettings>(loadDisplay);

    useEffect(() => {
        applyDisplay(display);
        localStorage.setItem("etlp-display", JSON.stringify(display));

        try {
            void getCurrentWebview()
                .setZoom(displayZoomFactor(display))
                .catch(() => {});
            void invoke("set_window_visual_style", {
                style: display.uiStyle,
            }).catch(() => {});
        } catch {
            // Standalone browser previews do not provide Tauri's webview API.
        }
    }, [display]);

    // Follow live OS theme / reduced-motion changes while `system` is selected.
    useEffect(() => {
        const queries: MediaQueryList[] = [];
        try {
            if (display.theme === "system") {
                queries.push(window.matchMedia("(prefers-color-scheme: dark)"));
            }
            queries.push(window.matchMedia("(prefers-reduced-motion: reduce)"));
        } catch {
            return;
        }
        const onChange = () => applyDisplay(display);
        for (const q of queries) q.addEventListener("change", onChange);
        return () => {
            for (const q of queries) q.removeEventListener("change", onChange);
        };
    }, [display]);

    const updateDisplay = useCallback((patch: Partial<DisplaySettings>) => {
        setDisplay((prev) => ({ ...prev, ...patch }));
    }, []);

    return (
        <I18nProvider lang={display.lang}>
            <ErrorBoundary>
                <AppInner display={display} onDisplayChange={updateDisplay} />
            </ErrorBoundary>
        </I18nProvider>
    );
}
