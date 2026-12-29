import { useState, useEffect, useCallback, useRef, type MouseEvent } from "react";
import { usePlatform } from "./hooks/usePlatform";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useI18n } from "./i18n";
import { I18nProvider } from "./i18n/provider";
import { ErrorBoundary } from "./components/ErrorBoundary";
import {
    type DisplaySettings,
    loadDisplay,
    applyDisplay,
    displayZoomFactor,
} from "./display";
import Overview from "./pages/Overview";
import Settings, { type SectionTab } from "./pages/Settings";
import Logs from "./pages/Logs";
import {
    isAutoUpdateCooldownActive,
    mapUpdateError,
    runAutoUpdateCheck,
} from "./updateHelpers";

export type { ThemeMode, LangMode, AccentColor, DisplaySettings } from "./display";

export interface MappingJumpIntent {
    seq: number;
    prefill?: string;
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

// ── Icons (clean line-art, no background box) ──────────────────────────────────

function IconOverview() {
    return (
        <svg
            viewBox="0 0 20 20"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
            strokeLinecap="round"
            strokeLinejoin="round"
            width="18"
            height="18"
        >
            <rect x="2.5" y="2.5" width="6" height="6" rx="1.5" />
            <rect x="11.5" y="2.5" width="6" height="3.5" rx="1.5" />
            <rect x="11.5" y="9" width="6" height="8.5" rx="1.5" />
            <rect x="2.5" y="11.5" width="6" height="6" rx="1.5" />
        </svg>
    );
}

function IconPlayer() {
    return (
        <svg
            viewBox="0 0 20 20"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
            strokeLinecap="round"
            strokeLinejoin="round"
            width="18"
            height="18"
        >
            <circle cx="10" cy="10" r="7.5" />
            <polygon points="8.5,7 14,10 8.5,13" fill="currentColor" stroke="none" />
        </svg>
    );
}

function IconVersionPrefer() {
    return (
        <svg
            viewBox="0 0 20 20"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
            strokeLinecap="round"
            strokeLinejoin="round"
            width="18"
            height="18"
        >
            <line x1="3" y1="5.5" x2="17" y2="5.5" />
            <line x1="3" y1="10" x2="17" y2="10" />
            <line x1="3" y1="14.5" x2="11" y2="14.5" />
            <polyline points="13,12 16,15 13,18" strokeWidth="1.8" />
        </svg>
    );
}

function IconNetwork() {
    return (
        <svg
            viewBox="0 0 20 20"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
            strokeLinecap="round"
            strokeLinejoin="round"
            width="18"
            height="18"
        >
            <circle cx="10" cy="10" r="7.5" />
            <path d="M2.5 10h15M10 2.5c-2.8 2.2-4.5 4.7-4.5 7.5s1.7 5.3 4.5 7.5M10 2.5c2.8 2.2 4.5 4.7 4.5 7.5s-1.7 5.3-4.5 7.5" />
        </svg>
    );
}

function IconSystem() {
    // Cog/gear, in the line-art style (currentColor stroke) shared by the other
    // nav icons.
    return (
        <svg
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.8"
            strokeLinecap="round"
            strokeLinejoin="round"
            width="18"
            height="18"
        >
            <circle cx="12" cy="12" r="3" />
            <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
        </svg>
    );
}

function IconLogs() {
    return (
        <svg
            viewBox="0 0 20 20"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
            strokeLinecap="round"
            strokeLinejoin="round"
            width="18"
            height="18"
        >
            <rect x="3" y="3" width="14" height="14" rx="2.5" />
            <line x1="6" y1="7" x2="14" y2="7" />
            <line x1="6" y1="10.5" x2="14" y2="10.5" />
            <line x1="6" y1="14" x2="10" y2="14" />
        </svg>
    );
}

function IconConfig() {
    // Sliders/adjustment glyph (config management icon). Uses `fill="currentColor"`
    // — like the Bangumi/Trakt brand icons — so it inherits the nav item color
    // and adapts to theme and active state instead of the source's fixed white.
    return (
        <svg viewBox="0 0 1024 1024" fill="currentColor" width="18" height="18">
            <path d="M114.11 276.65h474.9c13.49 54.81 63.05 95.59 121.96 95.59s108.47-40.78 121.96-95.59h76.86c16.57 0 30-13.43 30-30s-13.43-30-30-30h-76.86c-13.49-54.81-63.05-95.59-121.96-95.59s-108.47 40.78-121.96 95.59h-474.9c-16.57 0-30 13.43-30 30s13.43 30 30 30z m596.85-95.59c36.17 0 65.59 29.42 65.59 65.59s-29.42 65.59-65.59 65.59-65.59-29.42-65.59-65.59 29.42-65.59 65.59-65.59zM114.11 542h97.06c13.49 54.81 63.04 95.59 121.96 95.59S441.6 596.81 455.09 542h454.8c16.57 0 30-13.43 30-30s-13.43-30-30-30h-454.8c-13.49-54.81-63.04-95.59-121.96-95.59S224.66 427.19 211.17 482h-97.06c-16.57 0-30 13.43-30 30s13.43 30 30 30z m219.02-95.59c36.17 0 65.59 29.42 65.59 65.59s-29.42 65.59-65.59 65.59-65.59-29.42-65.59-65.59 29.42-65.59 65.59-65.59z m576.75 300.94H737.33c-13.49-54.81-63.05-95.59-121.96-95.59s-108.47 40.78-121.96 95.59h-379.3c-16.57 0-30 13.43-30 30s13.43 30 30 30h379.31c13.49 54.81 63.04 95.59 121.96 95.59s108.47-40.78 121.96-95.59h172.55c16.57 0 30-13.43 30-30s-13.43-30-30-30z m-294.51 95.59c-36.17 0-65.59-29.42-65.59-65.59s29.42-65.59 65.59-65.59 65.59 29.42 65.59 65.59-29.42 65.59-65.59 65.59z" />
        </svg>
    );
}

function IconMinimize() {
    return (
        <svg
            viewBox="0 0 16 16"
            width="10"
            height="10"
            aria-hidden="true"
            focusable="false"
        >
            <path d="M3 8h10" stroke="currentColor" strokeWidth="1.4" />
        </svg>
    );
}

function IconMaximize() {
    return (
        <svg
            viewBox="0 0 16 16"
            width="10"
            height="10"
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

function IconClose() {
    return (
        <svg
            viewBox="0 0 16 16"
            width="10"
            height="10"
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

// Brand glyphs (bgm.tv / Trakt). Rendered in currentColor so they inherit the
// nav item color exactly like the line-art icons above; the source artwork is
// monochrome so only the fill needs normalizing.

function IconBangumi() {
    return (
        <svg viewBox="0 0 1024 1024" fill="currentColor" width="18" height="18">
            <path d="M228.115 615.4a12.3 12.3 0 0 0 11.355 7.569 12.471 12.471 0 0 0 4.75-0.965l147.61-61.883a12.3 12.3 0 0 0 0.264-22.557l-147.61-66.235a12.3 12.3 0 1 0-10.067 22.444l121.74 54.634-121.456 50.907a12.3 12.3 0 0 0-6.586 16.085z m170.906 12.565H239.47a12.3 12.3 0 0 0 0 24.602h159.55a12.3 12.3 0 0 0 0-24.602z m0 39.495H239.47a12.3 12.3 0 0 0 0 24.602h159.55a12.3 12.3 0 0 0 0-24.602z m473.92-190.568l-133.283 58.382a12.3 12.3 0 0 0-0.397 22.35l133.302 64.058a12.074 12.074 0 0 0 5.318 1.23 12.3 12.3 0 0 0 5.337-23.39l-109.156-52.42 108.834-47.633a12.3 12.3 0 1 0-9.954-22.577z m4.94 151.073H729.78a12.3 12.3 0 0 0 0 24.602H877.88a12.3 12.3 0 0 0 0-24.602z m0 39.495H729.78a12.3 12.3 0 0 0 0 24.602H877.88a12.3 12.3 0 0 0 0-24.602zM644.866 537.128h-162.92a12.282 12.282 0 0 0-10.71 18.32l81.374 145.13a12.3 12.3 0 0 0 21.46 0l81.375-145.13a12.3 12.3 0 0 0-10.73-18.32z m-81.374 132.3L503.047 561.73h120.889z" />
            <path d="M891.412 334.96H648.405c-6.813-15.14-19.814-28.386-36.864-38.019L803.092 19.284a12.3 12.3 0 0 0-20.249-13.966L588.566 286.873a147.723 147.723 0 0 0-45.418-7.002 151.508 151.508 0 0 0-31.887 3.369L239.98 4.712a12.3 12.3 0 0 0-17.543 17.164L485.164 291.68c-22.141 9.822-39.116 25.113-47.31 43.242H132.547a91.764 91.764 0 0 0-91.783 91.783v414.442a91.764 91.764 0 0 0 91.783 91.821h268.024l-19.908 46.989c-12.641 29.881 22.615 57.095 48.295 37.3l109.515-84.289h352.938a91.764 91.764 0 0 0 91.783-91.783V426.743a91.764 91.764 0 0 0-91.783-91.783z m34.84 463.816a60.71 60.71 0 0 1-60.71 60.709H585.671l-97.8 73.483-77.004 57.852 24.413-57.852 31.017-73.483H198.082a60.728 60.728 0 0 1-60.803-60.747V440.33a60.728 60.728 0 0 1 60.728-60.728h667.46a60.71 60.71 0 0 1 60.709 60.728z" />
        </svg>
    );
}

function IconTrakt() {
    return (
        <svg viewBox="0 0 1024 1024" fill="currentColor" width="18" height="18">
            <path d="M512 1024C229.76 1024 0 794.24 0 512S229.76 0 512 0s512 229.76 512 512-229.76 512-512 512z m0-972.331C258.133 51.669 51.669 258.133 51.669 512S258.133 972.373 512 972.373 972.373 765.867 972.373 512 765.867 51.669 512 51.669z m-303.36 738.987A409.643 409.643 0 0 0 512 923.477a410.368 410.368 0 0 0 171.819-37.376l-285.739-285.013-189.44 189.568z m609.621-2.859a411.904 411.904 0 0 0 105.984-275.883c0-165.76-97.579-307.84-237.568-373.76l-259.797 259.243 390.997 390.4h0.384z m-421.419-359.637L180.352 643.84l-28.97-29.013 227.712-227.67 265.813-265.6A416.256 416.256 0 0 0 512 99.84C284.288 99.712 99.712 284.288 99.712 512c0 92.672 30.421 178.261 82.731 247.51l215.722-215.68 15.317 14.037 309.12 309.12a141.227 141.227 0 0 0 17.92-11.35L398.08 514.134l-207.104 207.146-28.97-28.97 236.16-236.16 15.317 14.122 360.96 359.979c5.76-4.267 10.88-9.174 16-13.483L400.64 427.819l-3.541 0.64-0.256-0.299z m130.005 43.861l-28.928-28.842 204.288-204.374 28.97 29.398-204.33 204.16v-0.342z m193.792-280.661l-235.52 235.52-29.013-28.97 235.562-235.52 28.97 29.184v-0.214z" />
        </svg>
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
    iconUrl: string;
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
        <div
            className="modal-card"
            onClick={(e) => e.stopPropagation()}
            style={{ position: "relative" }}
        >
            <button className="modal-close" onClick={onClose}>
                ✕
            </button>

            <img
                className="about-icon"
                src={iconUrl}
                alt="Kiseki icon"
                onError={(e) => {
                    (e.target as HTMLImageElement).style.display = "none";
                }}
            />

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
                    <svg viewBox="0 0 24 24" width="22" height="22" fill="currentColor">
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
                    {/* Tampermonkey userscript icon */}
                    <svg
                        xmlns="http://www.w3.org/2000/svg"
                        viewBox="0 0 24 24"
                        width="22"
                        height="22"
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
                <div style={{ marginTop: 8, fontSize: 11 }}>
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
    iconUrl: string;
    onClose: () => void;
}) {
    return (
        <div className="modal-overlay" onClick={onClose}>
            <AboutCard brandName={brandName} iconUrl={iconUrl} onClose={onClose} />
        </div>
    );
}

// ── AppInner (consumes i18n context) ────────────────────────────────────────────

type TabId =
    | "overview"
    | "player"
    | "version-prefer"
    | "network"
    | "download"
    | "config"
    | "system"
    | "bangumi"
    | "trakt"
    | "logs";

const LAST_TAB_KEY = "etlp-last-tab";

/** All tabs that render <Settings>. Adding a new settings route only requires
 *  updating this set — the JSX below resolves automatically. */
const SETTINGS_TABS = new Set<TabId>([
    "player",
    "version-prefer",
    "network",
    "config",
    "system",
    "bangumi",
    "trakt",
]);

const VALID_TABS: TabId[] = [
    "overview",
    "player",
    "version-prefer",
    "network",
    "config",
    "system",
    "bangumi",
    "trakt",
    "logs",
];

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

interface ShellConfig {
    check_update: boolean;
}

interface CustomIconInfo {
    data_url: string;
}

// Stores the version the user dismissed so the banner stays hidden until a
// newer release appears.
const UPDATE_DISMISS_KEY = "etlp-update-dismissed";
const AUTO_UPDATE_CHECK_DELAY_MS = 120_000;
const DEFAULT_APP_ICON = "/app-icon.png";

function BrandBlock({ brandName, iconUrl }: { brandName: string; iconUrl: string }) {
    return (
        <div className="brand-block" data-tauri-drag-region>
            <img className="brand-logo" src={iconUrl} alt="" />
            <span className="brand-name">{brandName}</span>
        </div>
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
        <div
            className="window-controls"
            aria-label="Window controls"
            onDoubleClick={(event) => event.stopPropagation()}
        >
            <button
                type="button"
                className="window-control"
                aria-label="Minimize"
                onClick={runWindowAction(() => win.minimize())}
            >
                <IconMinimize />
            </button>
            <button
                type="button"
                className="window-control"
                aria-label="Maximize or restore"
                onClick={runWindowAction(() => win.toggleMaximize())}
            >
                <IconMaximize />
            </button>
            <button
                type="button"
                className="window-control window-control-close"
                aria-label="Close"
                onClick={runWindowAction(() => win.close())}
            >
                <IconClose />
            </button>
        </div>
    );
}

function WindowsDragShell() {
    const win = getCurrentWindow();

    return (
        <div
            className="windows-drag-shell"
            data-tauri-drag-region
            onDoubleClick={() => void win.toggleMaximize()}
        >
            <WindowControls />
        </div>
    );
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

// Module-level guard so the automatic update check fires at most once per app
// process, regardless of how many times AppInner mounts. An empty-deps effect
// already runs once per mount, but StrictMode's double-invoke in dev and any
// future remount (error-boundary recovery, a parent `key` change) would each
// re-trigger a network call; this flag makes "once" hold across all of them.
let autoUpdateChecked = false;
let postUpdateNotified = false;
const LAST_RUN_VERSION_KEY = "etlp_last_run_version";

interface AppInnerProps {
    display: DisplaySettings;
    onDisplayChange: (patch: Partial<DisplaySettings>) => void;
}

function AppInner({ display, onDisplayChange }: AppInnerProps) {
    const t = useI18n();
    const platform = usePlatform();
    const [tab, setTab] = useState<TabId>(() => {
        const saved = localStorage.getItem(LAST_TAB_KEY) as TabId | null;
        return saved && VALID_TABS.includes(saved) ? saved : "overview";
    });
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
    const appIconUrl = customIconUrl ?? DEFAULT_APP_ICON;

    const addToast = useCallback((message: string, error = false) => {
        const id = ++toastIdRef.current;
        setToasts((prev) => [...prev, { id, message, error }]);
        setTimeout(() => setToasts((prev) => prev.filter((tst) => tst.id !== id)), 3000);
    }, []);

    // Auto update check: runs once per app launch (independent of the active
    // tab), gated by the user's `check_update` setting (default off). It is
    // intentionally delayed so launch-at-login proxy clients can finish their
    // own startup before we hit GitHub. A version the user dismissed stays
    // hidden until a newer one appears. The module-level `autoUpdateChecked`
    // guard ensures the network call happens at most once even if this
    // component mounts more than once.
    useEffect(() => {
        if (autoUpdateChecked || isAutoUpdateCooldownActive()) return;
        let cancelled = false;
        const run = async () => {
            // Claim the once-guard only when the check actually starts, so a
            // mount whose timeout is cancelled (StrictMode's first pass) does
            // not consume the single allowed run.
            if (autoUpdateChecked || isAutoUpdateCooldownActive()) return;
            autoUpdateChecked = true;
            try {
                // runAutoUpdateCheck records the cooldown only once a
                // check is actually attempted (success or failure), so
                // a config-read failure does not suppress the next
                // launch's check.
                const info = await runAutoUpdateCheck({
                    loadConfig: () => invoke<ShellConfig>("get_config"),
                    check: () => invoke<UpdateInfo>("check_update"),
                });
                if (!info || cancelled || !info.has_update) return;
                // Re-surface whenever the release is strictly newer than the one
                // the user last dismissed (semver compare, not exact-string
                // match — an older or differently formatted dismissed tag must
                // never hide a genuinely newer release).
                const dismissed = localStorage.getItem(UPDATE_DISMISS_KEY);
                if (dismissed && !isVersionNewer(info.latest, dismissed)) return;
                setUpdate(info);
            } catch {
                // Background auto-check fails silently when offline or before
                // a login-time proxy is ready; manual checks still surface errors.
            }
        };
        const id = setTimeout(run, AUTO_UPDATE_CHECK_DELAY_MS);
        return () => {
            cancelled = true;
            clearTimeout(id);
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
        }).then((fn) => {
            if (cancelled) {
                fn();
            } else {
                unlisten = fn;
            }
        });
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

    const handleTabChange = useCallback((id: TabId) => {
        setTab(id);
        localStorage.setItem(LAST_TAB_KEY, id);
        if (id !== "bangumi") {
            setMappingJump(null);
        }
    }, []);

    const handleOpenBangumiMapping = useCallback((prefill?: string) => {
        setTab("bangumi");
        localStorage.setItem(LAST_TAB_KEY, "bangumi");
        const seq = ++mappingJumpSeqRef.current;
        setMappingJump({ seq, prefill });
    }, []);

    const handleConsumeMappingJump = useCallback((seq: number) => {
        setMappingJump((prev) => (prev && prev.seq === seq ? null : prev));
    }, []);

    useEffect(() => {
        let cancelled = false;
        let unlisten: (() => void) | undefined;
        const goOverview = () => {
            handleTabChange("overview");
        };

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
    }, [handleTabChange]);

    const isMac = platform === "macos";
    const isWindows = platform === "windows";

    const NAV_SECTIONS = [
        {
            items: [
                {
                    id: "overview" as TabId,
                    icon: <IconOverview />,
                    label: t("nav_overview"),
                },
            ],
        },
        {
            label: t("nav_sec_play"),
            items: [
                { id: "player" as TabId, icon: <IconPlayer />, label: t("nav_player") },
                {
                    id: "version-prefer" as TabId,
                    icon: <IconVersionPrefer />,
                    label: t("nav_version_prefer"),
                },
            ],
        },
        {
            label: t("nav_sec_sync"),
            items: [
                {
                    id: "bangumi" as TabId,
                    icon: <IconBangumi />,
                    label: t("nav_bangumi"),
                },
                { id: "trakt" as TabId, icon: <IconTrakt />, label: t("nav_trakt") },
            ],
        },
        {
            label: t("nav_sec_debug"),
            items: [{ id: "logs" as TabId, icon: <IconLogs />, label: t("nav_logs") }],
        },
        // Config is intentionally last so the System tab (with destructive
        // actions like cache clearing) stays at the bottom of the sidebar.
        {
            label: t("nav_sec_settings"),
            items: [
                {
                    id: "network" as TabId,
                    icon: <IconNetwork />,
                    label: t("nav_network"),
                },
                {
                    id: "config" as TabId,
                    icon: <IconConfig />,
                    label: t("nav_config"),
                },
                { id: "system" as TabId, icon: <IconSystem />, label: t("nav_system") },
            ],
        },
    ];

    const appClass = [
        "app",
        windowFocused ? "window-focused" : "window-blurred",
        display.showBrandLogo ? "brand-visible" : "brand-hidden",
        "static-material",
    ].join(" ");

    return (
        <div className={appClass}>
            {isMac && display.showBrandLogo && (
                // data-tauri-drag-region activates Tauri's JS drag API
                // (core:window:allow-start-dragging) on mousedown, bypassing
                // any NSVisualEffectView hit-test interference with the CSS
                // -webkit-app-region approach.
                // macOS keeps native traffic lights and the established
                // traffic-light-friendly branding row.
                <div className="titlebar" data-tauri-drag-region>
                    <BrandBlock brandName={brandName} iconUrl={appIconUrl} />
                </div>
            )}
            {isWindows && <WindowsDragShell />}

            <div className="body">
                <nav className="sidebar" data-tauri-drag-region>
                    {!isMac && display.showBrandLogo && (
                        <BrandBlock brandName={brandName} iconUrl={appIconUrl} />
                    )}
                    {NAV_SECTIONS.map((section, si) => (
                        <div key={si}>
                            {section.label && (
                                <div className="sidebar-section-label">
                                    {section.label}
                                </div>
                            )}
                            {section.items.map((item) => (
                                <div
                                    key={item.id}
                                    className={`nav-item${tab === item.id ? " active" : ""}`}
                                    onClick={() => handleTabChange(item.id)}
                                >
                                    <span className="nav-icon">{item.icon}</span>
                                    {item.label}
                                </div>
                            ))}
                        </div>
                    ))}
                </nav>

                <main className="content">
                    {tab === "overview" && (
                        <Overview
                            addToast={addToast}
                            update={update}
                            onDismissUpdate={dismissUpdate}
                            updateInstall={updateInstall}
                            onOpenBangumiMapping={handleOpenBangumiMapping}
                        />
                    )}
                    {SETTINGS_TABS.has(tab) && (
                        <Settings
                            section={tab as SectionTab}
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
                    )}
                    {/* Logs stays mounted so its buffer survives tab switches;
                        polling pauses while hidden via the `active` prop. */}
                    <div style={{ display: tab === "logs" ? "contents" : "none" }}>
                        <Logs active={tab === "logs"} addToast={addToast} />
                    </div>
                </main>
            </div>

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
