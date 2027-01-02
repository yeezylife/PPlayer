import {
    memo,
    useState,
    useEffect,
    useCallback,
    useRef,
    useLayoutEffect,
    useMemo,
    useSyncExternalStore,
    type MouseEvent,
    type ReactElement,
} from "react";
import { usePlatform } from "./hooks/usePlatform";
import { useWindowActivity } from "./hooks/useWindowActivity";
import { publishServerUptime, useServerUptime } from "./hooks/useServerUptime";
import { useUiActivityReporter } from "./hooks/useUiActivityReporter";
import {
    publishUpdateProgress,
    useIsUpdatePhaseActive,
    useUpdateProgress,
    type UpdateProgressEvent,
} from "./hooks/useUpdateProgress";
import { useModalFocusTrap } from "./hooks/useModalFocusTrap";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { currentMonitor, getCurrentWindow, LogicalSize } from "@tauri-apps/api/window";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useI18n } from "./i18n";
import type { I18nKey } from "./i18n";
import { I18nProvider } from "./i18n/provider";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { KisekiLiveLogo, KisekiStaticLogo, type LogoAnim } from "./components/KisekiLogo";
import { BangumiIcon, TraktIcon } from "./components/PlatformIcons";
import { TooltipLayer } from "./components/TooltipLayer";
import {
    type DisplaySettings,
    type LangMode,
    loadDisplay,
    applyDisplay,
    displayZoomFactor,
    prefersReducedMotion,
    resolveThemeMode,
} from "./display";
import Overview from "./pages/Overview";
import Settings, { type SectionTab } from "./pages/Settings";
import { configGateRegistry, serviceGate, updateGate } from "./pages/configGates";
import { useConfigSnapshotStaleRecorder } from "./pages/settings/gatePlumbing";
import {
    createLatestRequestGuard,
    isSharedGateBlocked,
    releaseAllSharedGates,
    releaseSharedGate,
    subscribeSharedGate,
    tryAcquireAllSharedGates,
    tryAcquireSharedGate,
} from "./pages/sharedGateLogic";
import Logs from "./pages/Logs";
import { formatUptimeWithSeconds } from "./uptime";
import { mapUpdateError } from "./updateHelpers";
import {
    armWindowDrag,
    createDragClickSuppressor,
    DRAG_START_DISTANCE_PX,
    NAV_DRAG_START_DISTANCE_PX,
} from "./windowDrag";
import {
    DEFAULTS_SUB,
    LEGACY_LAST_TAB_KEY,
    NAV_STATE_KEY,
    SUB_TABS,
    loadNavState,
    type SectionId,
    resolveLogSource,
} from "./navState";
import { deriveSidebarFootDisplay } from "./sidebarStatus";

export type { ThemeMode, LangMode, DisplaySettings } from "./display";
export type { SectionId } from "./navState";

export interface MappingJumpIntent {
    seq: number;
    prefill?: string;
}

/** Server status reported by `get_server_status`. */
export interface ServerStatus {
    running: boolean;
    port: number;
    /** Seconds since the service started, or null while stopped. */
    uptime_secs: number | null;
}

/** Custom app icon (`data/custom-app-icon.png`) reported by the backend. */
interface CustomIconInfo {
    data_url: string;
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

// Compact sidebar-mode window controls use the validated v0.4.0 fine-line
// geometry (16-unit viewBox rendered at 10px, 1.4 stroke).
function IconWinMinimize() {
    return (
        <svg
            width="10"
            height="10"
            viewBox="0 0 16 16"
            aria-hidden="true"
            focusable="false"
        >
            <path d="M3 8h10" stroke="currentColor" strokeWidth="1.4" />
        </svg>
    );
}

function IconWinMaximize() {
    return (
        <svg
            width="10"
            height="10"
            viewBox="0 0 16 16"
            aria-hidden="true"
            focusable="false"
        >
            <rect
                x="3.5"
                y="3.5"
                width="9"
                height="9"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.2"
            />
        </svg>
    );
}

function IconWinClose() {
    return (
        <svg
            width="10"
            height="10"
            viewBox="0 0 16 16"
            aria-hidden="true"
            focusable="false"
        >
            <path
                d="M4 4l8 8M12 4l-8 8"
                stroke="currentColor"
                strokeWidth="1.4"
                strokeLinecap="round"
            />
        </svg>
    );
}

function IconPanelLeft() {
    return (
        <svg
            width="15"
            height="15"
            viewBox="0 0 16 16"
            fill="none"
            aria-hidden="true"
            focusable="false"
        >
            <rect
                x="2"
                y="2.5"
                width="12"
                height="11"
                rx="2"
                stroke="currentColor"
                strokeWidth="1.3"
            />
            <path d="M6 2.8v10.4" stroke="currentColor" strokeWidth="1.3" />
        </svg>
    );
}

// 16px linear navigation glyphs for the console sidebar.
function IconNavOverview() {
    return (
        <svg
            width="16"
            height="16"
            viewBox="0 0 16 16"
            fill="none"
            aria-hidden="true"
            focusable="false"
        >
            <path
                d="M2.6 7.1L8 2.6l5.4 4.5v5.6a.9.9 0 0 1-.9.9h-2.8V9.7H6.3v3.9H3.5a.9.9 0 0 1-.9-.9V7.1z"
                stroke="currentColor"
                strokeWidth="1.25"
                strokeLinejoin="round"
            />
        </svg>
    );
}

function IconNavPlay() {
    return (
        <svg
            width="16"
            height="16"
            viewBox="0 0 16 16"
            fill="none"
            aria-hidden="true"
            focusable="false"
        >
            <path
                d="M5.1 3.4l7.4 4.6-7.4 4.6V3.4z"
                stroke="currentColor"
                strokeWidth="1.25"
                strokeLinejoin="round"
            />
        </svg>
    );
}

function IconNavSync() {
    return (
        <svg
            width="16"
            height="16"
            viewBox="0 0 16 16"
            fill="none"
            aria-hidden="true"
            focusable="false"
        >
            <path
                d="M13 7.9a5.1 5.1 0 0 1-8.8 3.5M3 8.1a5.1 5.1 0 0 1 8.8-3.5"
                stroke="currentColor"
                strokeWidth="1.25"
                strokeLinecap="round"
            />
            <path
                d="M11.7 2.1v2.6H9.1M4.3 13.9v-2.6h2.6"
                stroke="currentColor"
                strokeWidth="1.25"
                strokeLinecap="round"
                strokeLinejoin="round"
            />
        </svg>
    );
}

function IconNavLogs() {
    return (
        <svg
            width="16"
            height="16"
            viewBox="0 0 16 16"
            fill="none"
            aria-hidden="true"
            focusable="false"
        >
            <rect
                x="2.9"
                y="2.3"
                width="10.2"
                height="11.4"
                rx="2"
                stroke="currentColor"
                strokeWidth="1.25"
            />
            <path
                d="M5.4 5.5h5.2M5.4 8h5.2M5.4 10.5h3.1"
                stroke="currentColor"
                strokeWidth="1.25"
                strokeLinecap="round"
            />
        </svg>
    );
}

function IconNavPrefs() {
    return (
        <svg
            width="16"
            height="16"
            viewBox="0 0 16 16"
            fill="none"
            aria-hidden="true"
            focusable="false"
        >
            <path
                d="M4.3 2.6v3.8M4.3 9.6v3.8M8 2.6v1.9M8 7.3v6.1M11.7 2.6v5.5M11.7 11.1v2.3"
                stroke="currentColor"
                strokeWidth="1.25"
                strokeLinecap="round"
            />
            <circle cx="4.3" cy="8" r="1.35" stroke="currentColor" strokeWidth="1.25" />
            <circle cx="8" cy="5.9" r="1.35" stroke="currentColor" strokeWidth="1.25" />
            <circle
                cx="11.7"
                cy="9.8"
                r="1.35"
                stroke="currentColor"
                strokeWidth="1.25"
            />
        </svg>
    );
}

const NAV_ICONS: Record<SectionId, () => ReactElement> = {
    overview: IconNavOverview,
    play: IconNavPlay,
    sync: IconNavSync,
    logs: IconNavLogs,
    prefs: IconNavPrefs,
};

function WindowControls({ compact = false }: { compact?: boolean }) {
    const win = getCurrentWindow();
    const runWindowAction =
        (action: () => Promise<void>) => (event: MouseEvent<HTMLButtonElement>) => {
            event.stopPropagation();
            void action();
        };

    const buttons = (
        <>
            <button
                type="button"
                className="win-btn"
                aria-label="Minimize"
                onClick={runWindowAction(() => win.minimize())}
            >
                {compact ? <IconWinMinimize /> : <IconMinimize />}
            </button>
            <button
                type="button"
                className="win-btn"
                aria-label="Maximize or restore"
                onClick={runWindowAction(() => win.toggleMaximize())}
            >
                {compact ? <IconWinMaximize /> : <IconMaximize />}
            </button>
            <button
                type="button"
                className="win-btn close"
                aria-label="Close"
                onClick={runWindowAction(() => win.close())}
            >
                {compact ? <IconWinClose /> : <IconClose />}
            </button>
        </>
    );

    if (compact) {
        return (
            <div
                className="window-controls window-controls--compact"
                aria-label="Window controls"
            >
                {buttons}
            </div>
        );
    }
    return (
        <div className="right-area" aria-label="Window controls">
            {buttons}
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
                    data-tip="GitHub"
                    aria-label="GitHub"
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
                    data-tip="Greasy Fork (Tampermonkey)"
                    aria-label="Greasy Fork (Tampermonkey)"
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
    const overlayRef = useModalFocusTrap<HTMLDivElement>({
        onEscape: onClose,
    });
    return (
        <div
            ref={overlayRef}
            className="modal-overlay"
            role="dialog"
            aria-modal="true"
            aria-label={brandName}
            tabIndex={-1}
            onClick={onClose}
        >
            <AboutCard brandName={brandName} iconUrl={iconUrl} onClose={onClose} />
        </div>
    );
}

// ── Navigation model ────────────────────────────────────────────────────────────

const TOP_TABS: { id: SectionId; labelKey: I18nKey }[] = [
    { id: "overview", labelKey: "nav_top_overview" },
    { id: "play", labelKey: "nav_top_play" },
    { id: "sync", labelKey: "nav_top_sync" },
    { id: "logs", labelKey: "nav_top_logs" },
    { id: "prefs", labelKey: "nav_top_prefs" },
];

// ── Update types ────────────────────────────────────────────────────────────────

export interface UpdateInfo {
    current: string;
    latest: string;
    has_update: boolean;
    url: string;
    channel?: "stable" | "nightly";
}

export type { UpdateProgressEvent };

/** Shared update-install controller lifted to App so tab switches keep progress. */
export interface UpdateInstallState {
    downloading: boolean;
    error: string | null;
    startInstall: (version: string, channel?: string | null) => Promise<void>;
}

const UpdateProgressBanner = memo(function UpdateProgressBanner() {
    const t = useI18n();
    const updateProgress = useUpdateProgress();
    const phase = updateProgress?.phase ?? "download";
    const pct = progressPercent(updateProgress);
    const label =
        phase === "install"
            ? t("ov_update_installing")
            : phase === "extract"
              ? t("ov_update_extracting")
              : t("ov_update_downloading");
    const progressLabel =
        pct !== null && phase !== "install" ? `${label} ${pct}%` : label;

    return (
        <div className="update-banner update-banner-progress">
            <span className="update-banner-dot" />
            <div className="update-progress-body">
                <span className="update-progress-label">{progressLabel}</span>
                <div
                    className={`update-progress-track${pct === null ? " indeterminate" : ""}`}
                >
                    <div
                        className="update-progress-fill"
                        style={pct !== null ? { width: `${pct}%` } : undefined}
                    />
                </div>
            </div>
        </div>
    );
});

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
 * Subscribes to the lightweight uptime store and owns a 1-second ticker so
 * only this leaf re-renders — never `AppInner`. The ticker runs only while the
 * readout is actually visible (window shown + `showTopbarStatus` enabled).
 */
const TopbarStatus = memo(function TopbarStatus({
    running,
    port,
    visible,
}: {
    running: boolean;
    port: number;
    /** Whether the readout can be seen at all (window shown + pref enabled). */
    visible: boolean;
}) {
    const t = useI18n();
    const uptime = useServerUptime(visible);

    const addr = `127.0.0.1:${port}`;
    return (
        <div className="left-svc">
            <span className={`svc-dot${running ? "" : " off"}`} />
            <span>
                {running
                    ? `${addr} · ${formatUptimeWithSeconds(uptime)}`
                    : `${addr} · ${t("ov_stopped")}`}
            </span>
        </div>
    );
});

/**
 * Bottom sidebar two-column status readout (`LISTEN /:port` on the left,
 * `UPTIME` + live seconds on the right). Keeps its layout height even while
 * offline or collapsed so the sidebar never shifts vertically; subscribes to
 * the lightweight uptime store with its own 1-second ticker so `AppInner`
 * never re-renders on a second tick.
 */
const SidebarFoot = memo(function SidebarFoot({
    running,
    port,
    visible,
}: {
    running: boolean;
    port: number;
    /** Whether the footer is visible (expanded + window visible). */
    visible: boolean;
}) {
    const uptime = useServerUptime(visible);

    const info = deriveSidebarFootDisplay(running, port, uptime);
    return (
        <div
            className={`side-foot${visible ? "" : " is-hidden"}${info.offline ? " is-offline" : ""}`}
            aria-hidden={!visible}
        >
            <div className="side-foot-col is-listen">
                <span className="side-foot-k">
                    <span className="side-foot-dot" aria-hidden="true" />
                    <span className="side-foot-k-text">{info.listenLabel}</span>
                </span>
                <span className="side-foot-v">{info.portText || "\u00A0"}</span>
            </div>
            <div
                className={`side-foot-col is-uptime${info.showUptime ? "" : " is-hidden"}`}
                aria-hidden={!info.showUptime}
            >
                <span className="side-foot-k">UPTIME</span>
                <span className="side-foot-v">{info.uptimeText}</span>
            </div>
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
    const isWindows = platform === "windows";
    const {
        focused: windowFocused,
        minimized: windowMinimized,
        documentVisible,
    } = useWindowActivity();
    // Resident config-staleness recording: a focus regain may mean
    // config.toml was hand-edited while the window was away, which
    // condemns config derivations started before it. Recorded
    // here, not in Settings: Settings unmounts on Overview/Logs,
    // and a derivation it started (import, tag commit, Trakt
    // credential save) outlives that unmount — a regain observed
    // only by a live Settings mount would miss the edit and let
    // the pre-edit value land over it. Settings keeps the reload.
    useConfigSnapshotStaleRecorder();
    const initialNav = useMemo(() => loadNavState(), []);
    const [section, setSection] = useState<SectionId>(initialNav.section);
    const [subs, setSubs] = useState<Record<string, string>>(initialNav.subs);
    const [toasts, setToasts] = useState<Toast[]>([]);
    const [showAbout, setShowAbout] = useState(false);
    const [mappingJump, setMappingJump] = useState<MappingJumpIntent | null>(null);
    const mappingJumpSeqRef = useRef(0);
    const [timelineJump, setTimelineJump] = useState<{ seq: number } | null>(null);
    const timelineJumpSeqRef = useRef(0);
    // Local deviation: upstream reaches the sync-notification row
    // highlight only from its sync coachmark, which is excluded
    // here (no onboarding/coachmark). The Overview timeline's
    // notification-settings entry issues the same one-shot seq
    // intent instead; Settings/SyncRecordsSection consumes it.
    const [syncNotifyJump, setSyncNotifyJump] = useState<{ seq: number } | null>(null);
    const syncNotifyJumpSeqRef = useRef(0);
    const [update, setUpdate] = useState<UpdateInfo | null>(null);
    const [downloadingUpdate, setDownloadingUpdate] = useState(false);
    const updatePhaseActive = useIsUpdatePhaseActive();
    const [updateInstallErr, setUpdateInstallErr] = useState<string | null>(null);
    const installToastedRef = useRef(false);
    const downloadingUpdateRef = useRef(false);
    const [curtainOpen, setCurtainOpen] = useState(false);
    const [reducedMotion, setReducedMotion] = useState(() => prefersReducedMotion());
    const [customIconUrl, setCustomIconUrl] = useState<string | null>(null);
    // Orders the initial icon read against pick/reset writes: a
    // write landing while the mount read is still in flight
    // invalidates it, so the pre-write snapshot cannot overwrite
    // the icon the user just picked (or resurrect a reset one).
    const customIconSeqRef = useRef(createLatestRequestGuard());
    const handleCustomIconChange = useCallback((url: string | null) => {
        customIconSeqRef.current.invalidate();
        setCustomIconUrl(url);
    }, []);
    const toastIdRef = useRef(0);
    const brandName = display.customBrandName.trim() || t("app_name");
    const viewportRef = useRef<HTMLElement>(null);
    // Suppresses the click trailing a nav-tab window drag,
    // timed from the drag's release, not its start: a drag
    // held past the suppression window and released back on
    // the same tab must not switch section (see windowDrag.ts).
    const navDragClickSuppressorRef = useRef(createDragClickSuppressor());
    const staticMotion = display.motionLevel === "static" || reducedMotion;
    const isConsole = display.navLayout === "console";
    const sidebarCollapsed = display.sidebarCollapsed === true;

    useEffect(() => {
        let mq: MediaQueryList | null = null;
        try {
            mq = window.matchMedia("(prefers-reduced-motion: reduce)");
        } catch {
            return;
        }
        const onChange = () => setReducedMotion(mq?.matches ?? false);
        mq.addEventListener("change", onChange);
        return () => mq?.removeEventListener("change", onChange);
    }, []);

    // ── Local service status (drives the brand button + topbar readout) ───────
    const [status, setStatus] = useState<ServerStatus>({
        running: false,
        port: 58000,
        uptime_secs: null,
    });
    // Rendered twin of the registered service gate (configGates):
    // true while a start/stop toggle is in flight and while a
    // whole-registry holder (restart/restore/reset) excludes one,
    // so the brand button and Overview dial disable through both.
    // The synchronous acquisition in toggleService is the
    // authority — state alone would let a same-tick double click
    // start two toggles before the disabled render lands.
    const subscribeServiceGate = useCallback(
        (listener: () => void) => subscribeSharedGate(serviceGate, listener),
        [],
    );
    const serverBusy = useSyncExternalStore(subscribeServiceGate, () =>
        isSharedGateBlocked(serviceGate),
    );
    // Rendered twin of the registered update-install gate: true
    // while an install is in flight (it holds the whole registry,
    // this gate included) and while another whole-registry holder
    // (restart/restore/reset) excludes one, so the banner install
    // button disables through both. The synchronous acquisition
    // in startInstallUpdate is the authority (the Settings
    // install button relies on it and its refusal toast, e.g.
    // while a scalar patch the twin cannot see is in flight).
    const subscribeUpdateGate = useCallback(
        (listener: () => void) => subscribeSharedGate(updateGate, listener),
        [],
    );
    const updateGateBusy = useSyncExternalStore(subscribeUpdateGate, () =>
        isSharedGateBlocked(updateGate),
    );
    const statusLoadedRef = useRef(false);
    const statusInFlightRef = useRef(false);
    const prevRunningRef = useRef<boolean | null>(null);
    const [logoAnim, setLogoAnim] = useState<LogoAnim>("none");
    const [logoAnimKey, setLogoAnimKey] = useState(0);

    const addToast = useCallback((message: string, error = false) => {
        const id = ++toastIdRef.current;
        setToasts((prev) => [...prev, { id, message, error }]);
        setTimeout(() => setToasts((prev) => prev.filter((tst) => tst.id !== id)), 3000);
    }, []);

    // Latest poll wins: overlapping 5s polls (and the visibility
    // re-entry read) can resolve out of order, and an older
    // status landing last must not resurrect a stopped/running
    // state the newer read already replaced. toggleService
    // invalidates in-flight polls so a pre-toggle snapshot
    // cannot land over its own result either.
    const statusSeqRef = useRef(createLatestRequestGuard());
    const refreshStatus = useCallback(async () => {
        if (statusInFlightRef.current) return;
        statusInFlightRef.current = true;
        const seq = statusSeqRef.current.next();
        try {
            const s = await invoke<ServerStatus>("get_server_status");
            if (!statusSeqRef.current.isCurrent(seq)) return;
            if (!statusLoadedRef.current) {
                prevRunningRef.current = s.running;
                statusLoadedRef.current = true;
            }
            // Uptime ticks live in the lightweight store; only running/port
            // changes update App state (avoiding an AppInner re-render every
            // 5s poll just because the uptime counter advanced).
            publishServerUptime(s.running, s.uptime_secs);
            setStatus((prev) =>
                prev.running === s.running && prev.port === s.port
                    ? prev
                    : {
                          running: s.running,
                          port: s.port,
                          uptime_secs: s.uptime_secs,
                      },
            );
        } catch {
            /* ignore: service status is best-effort */
        } finally {
            statusInFlightRef.current = false;
        }
    }, []);

    // Graded status polling: focused = 5s, unfocused-but-visible = 20s,
    // minimized/hidden = paused. Regaining visibility/focus restarts the
    // effect and triggers an immediate refresh round.
    useEffect(() => {
        if (!documentVisible || windowMinimized) return;
        const intervalMs = windowFocused ? 5000 : 20000;
        const init = setTimeout(() => void refreshStatus(), 0);
        const iv = setInterval(() => void refreshStatus(), intervalMs);
        return () => {
            clearTimeout(init);
            clearInterval(iv);
        };
    }, [refreshStatus, documentVisible, windowMinimized, windowFocused]);

    // The live per-second uptime lives inside the lightweight uptime store,
    // subscribed to by `<TopbarStatus>`, `<SidebarFoot>` and the Overview
    // uptime strip, so `AppInner` never re-renders on a 1s tick or 5s poll.
    const dialPaused =
        staticMotion ||
        windowMinimized ||
        !documentVisible ||
        ((display.pauseDialOnBlur ?? true) && !windowFocused);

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
        // Clear any in-flight transition whenever static motion is active,
        // even if `status.running` did not change, so re-enabling standard
        // motion later can never resurrect a stale overlay.
        if (staticMotion) {
            prevRunningRef.current = status.running;
            const clearId = setTimeout(() => setLogoAnim("none"), 0);
            return () => clearTimeout(clearId);
        }
        if (prev === status.running) return;
        prevRunningRef.current = status.running;
        const nextAnim: LogoAnim = status.running ? "just-started" : "just-stopped";
        const ms = status.running ? 1240 : 1280;
        let endId: ReturnType<typeof setTimeout> | null = null;
        const startId = setTimeout(() => {
            setLogoAnim(nextAnim);
            setLogoAnimKey((k) => k + 1);
            endId = setTimeout(() => setLogoAnim("none"), ms);
        }, 0);
        return () => {
            clearTimeout(startId);
            if (endId !== null) clearTimeout(endId);
        };
    }, [status.running, staticMotion]);

    const toggleService = useCallback(async () => {
        // Acquire the registered service gate synchronously, before
        // any await: a second toggle in the same tick refuses, and
        // so does a toggle racing a restart/restore/reset holding
        // the whole registry — starting or stopping the service
        // mid-restart would interleave two server lifecycle
        // writers. Refusal is silent: the rendered twin already
        // disables both buttons while the gate is held, so a
        // refusal here is the same-tick double click. No config is
        // written, so settlement owes no snapshot reload.
        if (!tryAcquireSharedGate(serviceGate, { reloadOnSettle: false })) return;
        // Polls already in flight describe the pre-toggle
        // service; discard them instead of letting one land
        // over the toggle's own status update below.
        statusSeqRef.current.invalidate();
        try {
            if (status.running) {
                await invoke("stop_server");
                publishServerUptime(false, null);
                setStatus((s) => ({ ...s, running: false, uptime_secs: null }));
            } else {
                const port = await invoke<number>("start_server");
                publishServerUptime(true, 0);
                setStatus({ running: true, port, uptime_secs: 0 });
            }
        } catch (e) {
            addToast(
                `${t(status.running ? "toast_stop_failed" : "toast_start_failed")}: ${String(e)}`,
                true,
            );
        } finally {
            // A poll that started during the toggle may still
            // hold a pre-toggle snapshot; invalidate again so
            // only polls starting after the toggle apply.
            statusSeqRef.current.invalidate();
            // Always release as success: the gate is not a
            // credential write, and recording a toggle failure
            // would only poison `failedGeneration` for a queue
            // that never reads this gate.
            releaseSharedGate(serviceGate);
        }
    }, [status.running, addToast, t]);

    // Keep the brand hover hint to the single action it performs; the address
    // and uptime stay visible in the topbar/sidebar status readouts.
    const brandTooltip = status.running ? t("ov_dial_stop_tip") : t("ov_dial_start_tip");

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
            // Ignore late frames emitted just before an update failed/finished
            // so the module-level progress store cannot stay stuck non-null.
            if (!downloadingUpdateRef.current) return;
            publishUpdateProgress(e.payload);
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
            // An install already in flight (including the exiting
            // handoff, which keeps downloading set) refuses
            // silently — that is the double click, and its gate
            // is the one this very flow holds.
            if (downloadingUpdateRef.current) return;
            // Acquire the whole gate registry synchronously,
            // before any await, exactly like restart/restore/
            // reset: holding only the update gate would exclude
            // those whole-registry holders, but every other
            // registered writer — a scalar patch shared-holding
            // the config-file gate, a gated field writer, the
            // service toggle — could still start (or be in
            // flight) while the app is downloaded, replaced, and
            // exited under it. Acquire-all refuses while any of
            // them is in flight (shared holds and settle reloads
            // included) and disables/refuses them all for the
            // install's duration, the update gate's own rendered
            // twins included. No config is written, so every
            // gate opts out of settle reload: settlement must
            // not reload the Settings snapshot or block writers
            // behind one.
            const heldGates = tryAcquireAllSharedGates(
                configGateRegistry.gates.values(),
                { reloadOnSettle: false },
            );
            if (!heldGates) {
                addToast(t("cfg_write_in_progress"), true);
                return;
            }
            // Release in `finally`, not per-branch: an exception
            // anywhere below (error mapping, toast, a state
            // setter) must not wedge the whole gate registry
            // behind an install that is no longer running. Only
            // the exiting handoff keeps the gates, so no writer
            // re-enables behind the installer.
            let exiting = false;
            try {
                downloadingUpdateRef.current = true;
                setDownloadingUpdate(true);
                setUpdateInstallErr(null);
                publishUpdateProgress(null);
                installToastedRef.current = false;
                try {
                    exiting = await invoke<boolean>("download_and_apply_update", {
                        version,
                        channel: channel ?? null,
                    });
                } catch (e) {
                    const raw = String(e);
                    const alreadyInProgress = raw.includes("update already in progress");
                    const msg = mapUpdateError(e, t) ?? raw;
                    addToast(msg, true);
                    if (!alreadyInProgress) {
                        setUpdateInstallErr(msg);
                    }
                }
            } finally {
                if (!exiting) {
                    downloadingUpdateRef.current = false;
                    setDownloadingUpdate(false);
                    // Install did not hand off to an exit: clear the stale
                    // phase so UI activity (idle-low-memory gating) does not
                    // stay permanently active for this session.
                    publishUpdateProgress(null);
                    releaseAllSharedGates(heldGates);
                }
            }
        },
        [addToast, t],
    );

    const updateInstall: UpdateInstallState = {
        downloading: downloadingUpdate,
        error: updateInstallErr,
        startInstall: startInstallUpdate,
    };

    // Portable custom icon: the backend owns `data/custom-app-icon.png`;
    // the GUI mirrors it in the topbar brand button, About, and Settings.
    useEffect(() => {
        let cancelled = false;
        const seq = customIconSeqRef.current.next();
        invoke<CustomIconInfo | null>("get_custom_app_icon")
            .then((info) => {
                if (!cancelled && customIconSeqRef.current.isCurrent(seq)) {
                    setCustomIconUrl(info?.data_url ?? null);
                }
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
        if (id !== "sync") {
            setMappingJump(null);
            setSyncNotifyJump(null);
        }
        // Leaving Overview drops an unconsumed notification intent so it
        // cannot fire stale on a later manual return.
        if (id !== "overview") setTimelineJump(null);
    }, []);

    const handleNotificationTimeline = useCallback(() => {
        // Reveal the timeline without remounting Overview (state +
        // fetches survive); the seq intent is consumed by Overview
        // once its curtain transition settles.
        handleSectionChange("overview");
        const seq = ++timelineJumpSeqRef.current;
        setTimelineJump({ seq });
    }, [handleSectionChange]);

    const handleConsumeTimelineJump = useCallback((seq: number) => {
        setTimelineJump((prev) => (prev && prev.seq === seq ? null : prev));
    }, []);

    const toggleSidebar = useCallback(() => {
        onDisplayChange({ sidebarCollapsed: !sidebarCollapsed });
    }, [onDisplayChange, sidebarCollapsed]);

    const handleSubChange = useCallback(
        (sub: string) => {
            if (section === "overview") return;
            if (sub === activeSub) {
                viewportRef.current?.scrollTo({
                    top: 0,
                    behavior:
                        prefersReducedMotion() || display.motionLevel === "static"
                            ? "auto"
                            : "smooth",
                });
                return;
            }
            setSubs((prev) => ({ ...prev, [section]: sub }));
            if (!(section === "sync" && sub === "bangumi")) setMappingJump(null);
            if (!(section === "sync" && sub === "records")) setSyncNotifyJump(null);
            viewportRef.current?.scrollTo({ top: 0, behavior: "auto" });
        },
        [section, activeSub, display.motionLevel],
    );

    const handleOpenBangumiMapping = useCallback((prefill?: string) => {
        setSection("sync");
        setSubs((prev) => ({ ...prev, sync: "bangumi" }));
        setSyncNotifyJump(null);
        const seq = ++mappingJumpSeqRef.current;
        setMappingJump({ seq, prefill });
    }, []);

    const handleOpenBangumiSync = useCallback(() => {
        setSection("sync");
        setSubs((prev) => ({ ...prev, sync: "bangumi" }));
        setSyncNotifyJump(null);
    }, []);

    const handleOpenSyncNotify = useCallback(() => {
        setSection("sync");
        setSubs((prev) => ({ ...prev, sync: "records" }));
        setMappingJump(null);
        setTimelineJump(null);
        const seq = ++syncNotifyJumpSeqRef.current;
        setSyncNotifyJump({ seq });
    }, []);

    const handleConsumeSyncNotifyJump = useCallback((seq: number) => {
        setSyncNotifyJump((prev) => (prev && prev.seq === seq ? null : prev));
    }, []);

    const handleConsumeMappingJump = useCallback((seq: number) => {
        setMappingJump((prev) => (prev && prev.seq === seq ? null : prev));
    }, []);

    useEffect(() => {
        let cancelled = false;
        let unlisten: (() => void) | undefined;
        const goOverview = () => handleNotificationTimeline();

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
    }, [handleNotificationTimeline]);

    // ── Sliding indicators ─────────────────────────────────────────────────────
    const navShellRef = useRef<HTMLElement>(null);
    const navSliderRef = useRef<HTMLSpanElement>(null);
    const subTabsRef = useRef<HTMLDivElement>(null);
    const subSliderRef = useRef<HTMLSpanElement>(null);
    const indicatorRestoreRafRef = useRef<WeakMap<HTMLElement, number>>(new WeakMap());

    const syncIndicator = useCallback(
        (
            container: HTMLElement | null,
            slider: HTMLSpanElement | null,
            instant = false,
        ) => {
            if (!container || !slider) return;
            const active = container.querySelector<HTMLElement>(".is-active-tab");
            if (!active) return;
            const apply = () => {
                const width = active.offsetWidth;
                if (!width) return false;
                // Size directly by target width + translateX instead of full-width
                // `scaleX` + oversized corner-radius compensation, preventing
                // WebView2 DirectComposition origin artifacts at x = 0 above 轨迹.
                slider.style.width = `${width}px`;
                slider.style.transform = `translateX(${active.offsetLeft}px)`;
                slider.style.opacity = "1";
                return true;
            };
            const restoreLater = () => {
                const prev = indicatorRestoreRafRef.current.get(slider);
                if (prev !== undefined) window.cancelAnimationFrame(prev);
                const rafId = window.requestAnimationFrame(() => {
                    indicatorRestoreRafRef.current.delete(slider);
                    slider.style.transition = "";
                });
                indicatorRestoreRafRef.current.set(slider, rafId);
            };
            if (slider.dataset.ready !== "1") {
                slider.style.transition = "none";
                if (apply()) {
                    slider.dataset.ready = "1";
                    restoreLater();
                }
                return;
            }
            if (instant) {
                slider.style.transition = "none";
                if (apply()) {
                    restoreLater();
                }
                return;
            }
            apply();
        },
        [],
    );

    const syncNav = useCallback(
        (instant = false) =>
            syncIndicator(navShellRef.current, navSliderRef.current, instant),
        [syncIndicator],
    );
    const syncSub = useCallback(
        (instant = false) =>
            syncIndicator(subTabsRef.current, subSliderRef.current, instant),
        [syncIndicator],
    );

    useLayoutEffect(() => {
        syncNav();
    }, [
        section,
        display.navStyle,
        display.navLayout,
        display.uiStyle,
        display.fontSize,
        display.lang,
        syncNav,
    ]);

    useLayoutEffect(() => {
        syncSub();
    }, [section, activeSub, display.uiStyle, display.fontSize, display.lang, syncSub]);

    useEffect(() => {
        let raf = 0;
        const handler = () => {
            if (raf !== 0) return;
            raf = window.requestAnimationFrame(() => {
                raf = 0;
                syncNav(true);
                syncSub(true);
            });
        };
        const obs = new ResizeObserver(handler);
        if (navShellRef.current) obs.observe(navShellRef.current);
        if (subTabsRef.current) obs.observe(subTabsRef.current);
        window.addEventListener("resize", handler);
        let cancelled = false;
        void document.fonts?.ready.then(() => {
            if (!cancelled) handler();
        });
        return () => {
            cancelled = true;
            if (raf !== 0) window.cancelAnimationFrame(raf);
            obs.disconnect();
            window.removeEventListener("resize", handler);
        };
    }, [section, display.navLayout, syncNav, syncSub]);

    // Unified single-channel topbar drag controller (replaces conflicting
    // `data-tauri-drag-region` + `onMouseDown` double-triggers). Every drag
    // surface arms on mousedown and starts the OS drag only after 4px of
    // movement, so quick clicks / double-clicks never send a late
    // `startDragging()` after the mouse button was already released.
    const handleTopbarMouseDown = useCallback((event: MouseEvent<HTMLElement>) => {
        if (event.button !== 0 || event.detail > 1) return;
        const target = event.target as HTMLElement | null;
        if (target?.closest(".win-btn, .window-controls, .brand-btn, a, input, select")) {
            return;
        }
        const fromNav = Boolean(target?.closest(".nav-shell"));
        armWindowDrag(
            event.clientX,
            event.clientY,
            () => {
                if (fromNav) navDragClickSuppressorRef.current.dragStarted();
            },
            fromNav ? NAV_DRAG_START_DISTANCE_PX : DRAG_START_DISTANCE_PX,
        );
    }, []);

    // Unified sidebar drag controller: the brand/toggle buttons are excluded;
    // blank chrome and nav rows arm the same threshold-based window drag so
    // nav clicks still switch sections.
    const handleSidebarMouseDown = useCallback((event: MouseEvent<HTMLElement>) => {
        if (event.button !== 0 || event.detail > 1) return;
        const target = event.target as HTMLElement | null;
        if (target?.closest(".side-brand, .side-toggle, a, input, select")) {
            return;
        }
        const fromNav = Boolean(target?.closest(".side-tab"));
        armWindowDrag(
            event.clientX,
            event.clientY,
            () => {
                if (fromNav) navDragClickSuppressorRef.current.dragStarted();
            },
            fromNav ? NAV_DRAG_START_DISTANCE_PX : DRAG_START_DISTANCE_PX,
        );
    }, []);

    const handleSidebarDoubleClick = useCallback(
        (event: MouseEvent<HTMLElement>) => {
            // Only Windows drops the native decorations, so only
            // there does chrome double-click toggle maximize —
            // same guard as the topbar handler below.
            if (!isWindows) return;
            const target = event.target as HTMLElement | null;
            if (target?.closest("button, a, input, select")) return;
            void getCurrentWindow().toggleMaximize();
        },
        [isWindows],
    );

    // Sidebar-mode top drag strip implemented through viewport events instead
    // of a blocking overlay. The whole top 52px of the main viewport is window
    // drag chrome except for actual interactive targets (buttons, inputs and
    // the visible curtain pull handle); in console mode the pull handle sits
    // below this strip so it never reserves a dead zone inside the titlebar.
    const isShellDragZone = useCallback(
        (event: MouseEvent<HTMLElement>): boolean => {
            if (display.navLayout !== "console") return false;
            const rect = event.currentTarget.getBoundingClientRect();
            const offsetY = event.clientY - rect.top;
            if (offsetY > 52) return false;
            const target = event.target as HTMLElement | null;
            if (
                target?.closest(
                    "button, a, input, select, textarea, label, .curtain-pull",
                )
            ) {
                return false;
            }
            return true;
        },
        [display.navLayout],
    );

    const handleMainChromeMouseDown = useCallback(
        (event: MouseEvent<HTMLElement>) => {
            if (event.button !== 0 || event.detail > 1) return;
            if (!isShellDragZone(event)) return;
            armWindowDrag(event.clientX, event.clientY);
        },
        [isShellDragZone],
    );

    const handleMainChromeDoubleClick = useCallback(
        (event: MouseEvent<HTMLElement>) => {
            if (!isWindows) return;
            if (!isShellDragZone(event)) return;
            void getCurrentWindow().toggleMaximize();
        },
        [isShellDragZone, isWindows],
    );

    // ── Render ─────────────────────────────────────────────────────────────────
    const isHome = section === "overview";

    const appClass = [
        "app",
        windowFocused ? "window-focused" : "window-blurred",
        "static-material",
        isConsole ? "nav-console" : "nav-topbar",
        isConsole && sidebarCollapsed ? "side-collapsed" : "",
    ]
        .filter(Boolean)
        .join(" ");

    const sectionSubTabs = section === "overview" ? null : SUB_TABS[section];
    const settingsLeaf = ((): SectionTab | null => {
        switch (section) {
            case "play":
                return activeSub === "version-prefer" ? "version-prefer" : "player";
            case "sync":
                if (activeSub === "trakt") return "trakt";
                if (activeSub === "records") return "sync-records";
                return "bangumi";
            case "logs":
                return activeSub === "settings" ? "log-settings" : null;
            case "prefs":
                if (activeSub === "system") return "system";
                if (activeSub === "network") return "network";
                if (activeSub === "config") return "config";
                return "appearance";
            default:
                return null;
        }
    })();
    const showLogsViewer = section === "logs" && activeSub !== "settings";
    // The viewer's source only changes on the app/mpv
    // sub-pages: Log Settings retains the previous source, so
    // entering it from mpv does not flip the (hidden, mounted)
    // viewer to app and destroy its buffer, nor reload on
    // return. Render-adjust like `logsVisited` below.
    const [logSource, setLogSource] = useState<"app" | "mpv">(() =>
        resolveLogSource(subs.logs, "app"),
    );
    const nextLogSource = resolveLogSource(subs.logs, logSource);
    if (nextLogSource !== logSource) setLogSource(nextLogSource);
    // Logs stays mounted once first visited so its buffer,
    // filter and scroll survive tab switches (polling pauses
    // via `active`); before the first visit it costs nothing.
    const [logsVisited, setLogsVisited] = useState(false);
    if (showLogsViewer && !logsVisited) setLogsVisited(true);

    const bannerText = (() => {
        if (!update) return "";
        const version = update.latest;
        const raw = t("ov_update_available", { version });
        return version.startsWith("nightly") ? raw.replace(`v${version}`, version) : raw;
    })();

    const updateBanner = downloadingUpdate ? (
        <UpdateProgressBanner />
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
                disabled={updateGateBusy}
                onClick={() =>
                    void updateInstall.startInstall(update.latest, update.channel ?? null)
                }
            >
                {t("ov_update_action")}
            </button>
            <button
                className="update-banner-close"
                data-tip={t("ov_update_dismiss")}
                aria-label={t("ov_update_dismiss")}
                onClick={dismissUpdate}
            >
                <IconClose />
            </button>
        </div>
    ) : null;

    const dialSpinning =
        section === "overview" &&
        status.running &&
        !staticMotion &&
        documentVisible &&
        !dialPaused &&
        !curtainOpen;
    const updateInProgress = downloadingUpdate || updatePhaseActive;
    const reportLogActivity = useUiActivityReporter({
        visible: documentVisible,
        focused: windowFocused,
        minimized: windowMinimized,
        interfaceActive: dialSpinning || updateInProgress,
    });

    return (
        <div className={appClass} data-hidden={!documentVisible}>
            <div className="atmos" aria-hidden="true">
                <div className="mist-top" />
            </div>

            {!isConsole && (
                <header
                    className="topbar"
                    onMouseDown={handleTopbarMouseDown}
                    onDoubleClick={(event) => {
                        if (!isWindows) return;
                        const target = event.target as HTMLElement | null;
                        if (
                            target?.closest(
                                "button, a, input, select, nav, .win-btn, .window-controls",
                            )
                        ) {
                            return;
                        }
                        void getCurrentWindow().toggleMaximize();
                    }}
                >
                    <div className="brand-area">
                        <button
                            type="button"
                            className="brand-btn"
                            onClick={() => void toggleService()}
                            disabled={serverBusy}
                            data-tip={brandTooltip}
                            aria-label={brandTooltip}
                        >
                            {customIconUrl ? (
                                <span
                                    className={`k-logo-box brand-custom-icon${
                                        status.running ? " is-running" : " is-stopped"
                                    }`}
                                >
                                    <img src={customIconUrl} alt="" />
                                </span>
                            ) : (
                                <KisekiLiveLogo
                                    running={status.running}
                                    anim={logoAnim}
                                    animKey={logoAnimKey}
                                    staticMotion={staticMotion}
                                />
                            )}
                            {display.showBrandLogo && (
                                <span className="brand-name">{brandName}</span>
                            )}
                        </button>

                        <TopbarStatus
                            running={status.running}
                            port={status.port}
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
                                onClick={() => {
                                    if (
                                        navDragClickSuppressorRef.current.shouldSuppressClick()
                                    ) {
                                        return;
                                    }
                                    handleSectionChange(tab.id);
                                }}
                            >
                                {t(tab.labelKey)}
                            </button>
                        ))}
                    </nav>

                    {isWindows && <WindowControls />}
                    {!isWindows && <div className="right-area" aria-hidden="true" />}
                </header>
            )}

            {isConsole && (
                <aside
                    className={`sidebar${sidebarCollapsed ? " is-collapsed" : ""}`}
                    onMouseDown={handleSidebarMouseDown}
                    onDoubleClick={handleSidebarDoubleClick}
                >
                    <div className="side-top">
                        <div className="side-top-row">
                            <button
                                type="button"
                                className="side-brand"
                                onClick={() => void toggleService()}
                                disabled={serverBusy}
                                data-tip={brandTooltip}
                                data-tip-placement={
                                    sidebarCollapsed ? "right" : undefined
                                }
                                aria-label={brandTooltip}
                            >
                                {customIconUrl ? (
                                    <span
                                        className={`k-logo-box brand-custom-icon${
                                            status.running ? " is-running" : " is-stopped"
                                        }`}
                                    >
                                        <img src={customIconUrl} alt="" />
                                    </span>
                                ) : (
                                    <KisekiLiveLogo
                                        running={status.running}
                                        anim={logoAnim}
                                        animKey={logoAnimKey}
                                        staticMotion={staticMotion}
                                    />
                                )}
                                {display.showBrandLogo && (
                                    <span className="side-brand-name">{brandName}</span>
                                )}
                            </button>
                            <button
                                type="button"
                                className="side-toggle"
                                onClick={toggleSidebar}
                                aria-label={
                                    sidebarCollapsed
                                        ? t("side_expand")
                                        : t("side_collapse")
                                }
                                aria-expanded={!sidebarCollapsed}
                            >
                                <IconPanelLeft />
                            </button>
                        </div>
                    </div>

                    <nav className="side-nav" aria-label="Primary">
                        {TOP_TABS.map((tab) => {
                            const Icon = NAV_ICONS[tab.id];
                            const label = t(tab.labelKey);
                            return (
                                <button
                                    key={tab.id}
                                    type="button"
                                    className={`side-tab${
                                        section === tab.id ? " active" : ""
                                    }`}
                                    data-tip={sidebarCollapsed ? label : undefined}
                                    data-tip-placement={
                                        sidebarCollapsed ? "right" : undefined
                                    }
                                    aria-label={label}
                                    aria-current={section === tab.id ? "page" : undefined}
                                    onClick={() => {
                                        if (
                                            navDragClickSuppressorRef.current.shouldSuppressClick()
                                        ) {
                                            return;
                                        }
                                        handleSectionChange(tab.id);
                                    }}
                                >
                                    <span className="side-ico" aria-hidden="true">
                                        <Icon />
                                    </span>
                                    <span className="side-label">{label}</span>
                                </button>
                            );
                        })}
                    </nav>

                    <SidebarFoot
                        running={status.running}
                        port={status.port}
                        visible={documentVisible && !sidebarCollapsed}
                    />
                </aside>
            )}

            {isWindows && isConsole && <WindowControls compact />}

            <main
                className={`viewport${isHome ? " viewport--home" : ""}`}
                ref={viewportRef}
                onMouseDown={handleMainChromeMouseDown}
                onDoubleClick={handleMainChromeDoubleClick}
            >
                {isConsole && <div className="console-top-mask" aria-hidden="true" />}
                <div className={`canvas${isHome ? " canvas--home" : ""}`}>
                    {updateBanner}

                    {section === "overview" && (
                        <Overview
                            addToast={addToast}
                            status={status}
                            staticMotion={staticMotion}
                            dialPaused={dialPaused}
                            onOpenBangumiMapping={handleOpenBangumiMapping}
                            onOpenSync={handleOpenBangumiSync}
                            onOpenSyncNotify={handleOpenSyncNotify}
                            onToggleService={toggleService}
                            serviceBusy={serverBusy}
                            pendingTimelineJump={timelineJump}
                            onConsumeTimelineJump={handleConsumeTimelineJump}
                            platformColumns={display.platformColumns}
                            onCurtainOpenChange={setCurtainOpen}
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
                                            {section === "sync" &&
                                                tab.id === "bangumi" && (
                                                    <BangumiIcon
                                                        size={14}
                                                        className="subnav-plat-icon"
                                                    />
                                                )}
                                            {section === "sync" && tab.id === "trakt" && (
                                                <TraktIcon
                                                    size={14}
                                                    className="subnav-plat-icon"
                                                />
                                            )}
                                            <span
                                                className="subnav-tab-label"
                                                data-label={t(tab.labelKey)}
                                            >
                                                <span>{t(tab.labelKey)}</span>
                                            </span>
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
                                    onCustomIconChange={handleCustomIconChange}
                                    onAbout={() => setShowAbout(true)}
                                    updateInstall={updateInstall}
                                    pendingMappingJump={mappingJump}
                                    onConsumeMappingJump={handleConsumeMappingJump}
                                    pendingSyncNotifyJump={syncNotifyJump}
                                    onConsumeSyncNotifyJump={handleConsumeSyncNotifyJump}
                                    staticMotion={staticMotion}
                                />
                            ) : null}
                        </>
                    )}

                    {/* Logs stays mounted after its first visit so the
                        line buffer, filter and scroll survive tab
                        switches; hidden with display:none and its
                        polling paused via `active`. */}
                    {logsVisited && (
                        <div
                            style={{
                                display: showLogsViewer ? "contents" : "none",
                            }}
                        >
                            <Logs
                                active={showLogsViewer}
                                source={logSource}
                                onLogActivity={reportLogActivity}
                                onSourceChange={(sub) =>
                                    setSubs((prev) => ({ ...prev, logs: sub }))
                                }
                                addToast={addToast}
                            />
                        </div>
                    )}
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
                    iconUrl={customIconUrl}
                    onClose={() => setShowAbout(false)}
                />
            )}

            <TooltipLayer />
        </div>
    );
}

// ── Root ─────────────────────────────────────────────────────────────────────────

const BASE_MIN_WINDOW_WIDTH = 680;
const BASE_MIN_WINDOW_HEIGHT = 500;

export default function App() {
    const [display, setDisplay] = useState<DisplaySettings>(loadDisplay);
    const zoomFactor = displayZoomFactor(display);

    useEffect(() => {
        applyDisplay(display);
        localStorage.setItem("etlp-display", JSON.stringify(display));
        const mode = resolveThemeMode(display.theme);

        try {
            void invoke("set_window_visual_style", {
                style: display.uiStyle,
                mode,
            }).catch(() => {});
        } catch {
            // Standalone browser previews do not provide Tauri's webview API.
        }
    }, [display]);

    // Scale minimum window logical dimensions up with UI zoom (clamped to the
    // current monitor work area) so zoomed CSS viewports keep >= 680x500 room.
    useEffect(() => {
        let cancelled = false;
        let moveTimer: ReturnType<typeof setTimeout> | null = null;
        let unlistenMove: (() => void) | undefined;
        let lastSizeKey: string | null = null;
        const scale = Math.max(1, zoomFactor);

        const applyMinSize = async () => {
            let minW = Math.ceil(BASE_MIN_WINDOW_WIDTH * scale);
            let minH = Math.ceil(BASE_MIN_WINDOW_HEIGHT * scale);
            if (scale > 1) {
                const monitor = await currentMonitor().catch(() => null);
                if (monitor && monitor.scaleFactor > 0) {
                    const workW = Math.floor(
                        monitor.workArea.size.width / monitor.scaleFactor,
                    );
                    const workH = Math.floor(
                        monitor.workArea.size.height / monitor.scaleFactor,
                    );
                    minW = Math.max(BASE_MIN_WINDOW_WIDTH, Math.min(minW, workW));
                    minH = Math.max(BASE_MIN_WINDOW_HEIGHT, Math.min(minH, workH));
                }
            }
            if (cancelled) return;
            const sizeKey = `${minW}x${minH}`;
            if (sizeKey === lastSizeKey) return;
            lastSizeKey = sizeKey;
            await getCurrentWindow().setMinSize(new LogicalSize(minW, minH));
        };

        try {
            void getCurrentWebview()
                .setZoom(zoomFactor)
                .catch(() => {});
            void applyMinSize().catch(() => {});
            if (scale > 1) {
                getCurrentWindow()
                    .onMoved(() => {
                        if (moveTimer !== null) clearTimeout(moveTimer);
                        moveTimer = setTimeout(() => {
                            moveTimer = null;
                            if (!cancelled) void applyMinSize().catch(() => {});
                        }, 250);
                    })
                    .then((fn) => {
                        if (cancelled) fn();
                        else unlistenMove = fn;
                    })
                    .catch(() => {});
            }
        } catch {
            // Standalone browser previews do not provide Tauri's webview API.
        }
        return () => {
            cancelled = true;
            if (moveTimer !== null) clearTimeout(moveTimer);
            unlistenMove?.();
        };
    }, [zoomFactor]);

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
        const onChange = () => {
            applyDisplay(display);
            try {
                void invoke("set_window_visual_style", {
                    style: display.uiStyle,
                    mode: resolveThemeMode(display.theme),
                }).catch(() => {});
            } catch {
                /* ignore */
            }
        };
        for (const q of queries) q.addEventListener("change", onChange);
        return () => {
            for (const q of queries) q.removeEventListener("change", onChange);
        };
    }, [display]);

    const updateDisplay = useCallback((patch: Partial<DisplaySettings>) => {
        setDisplay((prev) => ({ ...prev, ...patch }));
    }, []);

    // Last language whose locale chunk actually loaded. A failed
    // load reverts the requested language to it (the provider
    // keeps that locale fully in effect), so the selector never
    // claims a language the UI is not in and re-picking retries.
    const loadedLangRef = useRef<LangMode>("zh-CN");
    const handleLocaleLoadSuccess = useCallback((lang: LangMode) => {
        loadedLangRef.current = lang;
    }, []);
    const handleLocaleLoadError = useCallback((lang: LangMode) => {
        setDisplay((prev) =>
            prev.lang === lang ? { ...prev, lang: loadedLangRef.current } : prev,
        );
    }, []);

    return (
        <I18nProvider
            lang={display.lang}
            onLoadSuccess={handleLocaleLoadSuccess}
            onLoadError={handleLocaleLoadError}
        >
            <ErrorBoundary>
                <AppInner display={display} onDisplayChange={updateDisplay} />
            </ErrorBoundary>
        </I18nProvider>
    );
}
