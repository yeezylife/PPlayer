import {
    useState,
    useEffect,
    useCallback,
    useRef,
    useMemo,
    useLayoutEffect,
    type FocusEvent as ReactFocusEvent,
    type MouseEvent as ReactMouseEvent,
    type PointerEvent as ReactPointerEvent,
} from "react";
import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useI18n, useLocale } from "../i18n";
import { localizeSyncReason } from "../syncReason";
import { useWindowActivity } from "../hooks/useWindowActivity";
import { useServerUptimeOrNull } from "../hooks/useServerUptime";
import { prefersReducedMotion } from "../display";
import { BangumiIcon, TraktIcon } from "../components/PlatformIcons";
import { formatUptimeWithSeconds } from "../uptime";
import {
    isOpenableSyncUrl,
    syncPillAction,
    syncRecordsSignature,
    syncSubtitleKind,
    type SyncPillAction,
} from "./overviewSync";
import { createLatestRequestGuard } from "./sharedGateLogic";
import {
    canStartCurtainDrag,
    curtainDragMoveAction,
    curtainDragTeardownTarget,
    curtainDragUpAction,
    isCurtainDragPointer,
    isCurtainOpen,
    settlePendingCurtainReveal,
    transientOpenAfterRefreshFailure,
    type CurtainPref,
    type CurtainRevealSettlement,
    type PendingCurtainReveal,
} from "./curtainLogic";
import type { ServerStatus } from "../App";

type SyncPlatform = "bangumi" | "trakt";

type SyncOutcome =
    | {
          kind: "succeeded";
          target_title: string;
          current_summary: string;
          backfill_summary: string;
          backfill_count: number;
          backfill_single_segment: boolean;
          episodes_summary: string;
          url: string | null;
      }
    | {
          kind: "already_watched";
          target_title: string;
          current_summary: string;
          episodes_summary: string;
          url: string | null;
      }
    | {
          kind: "partial";
          target_title: string;
          current_summary: string;
          backfill_summary: string;
          backfill_count: number;
          backfill_single_segment: boolean;
          episodes_summary: string;
          url: string | null;
          reason: string;
      }
    | {
          kind: "failed";
          target_title: string;
          reason: string;
          url: string | null;
          open_mapping?: boolean;
          mapping_hint?: string | null;
          search_url?: string | null;
      }
    | { kind: "no_op" };

interface SyncPlatformResult {
    platform: SyncPlatform;
    outcome: SyncOutcome;
}

/** Local midnight in Unix milliseconds, matching the backend day cutoff. */
function startOfTodayMs(): number {
    const d = new Date();
    d.setHours(0, 0, 0, 0);
    return d.getTime();
}

interface PlaybackMeta {
    server: string;
    item_id?: string | null;
    series_id?: string | null;
    season_number?: number | null;
    index?: number | null;
    item_type?: string | null;
    web_url?: string | null;
}

interface SyncRecord {
    id: number;
    timestamp_ms: number;
    title: string;
    series_title: string;
    season_label: string | null;
    watched_summary: string;
    backfill_count: number;
    is_movie: boolean;
    results: SyncPlatformResult[];
    /** Presence marks a Bangumi failure/partial/unmatched record. */
    bangumi_diagnostic?: unknown | null;
    /** Optional safe media-server metadata for jump-back & local timeline. */
    playback?: PlaybackMeta | null;
}

interface SyncConfigFlags {
    bangumi_enabled?: boolean;
    bangumi_enable_host?: string;
    bangumi_access_token?: string;
    trakt_enabled?: boolean;
    trakt_enable_host?: string;
    /**
     * Whether a Trakt token is already stored, reported by `get_config`.
     * Read from config instead of `get_trakt_account_status` so the Overview
     * never performs a network call (or consumes a single-use refresh token)
     * just to decide which empty state to show; that command is local-only
     * unless an explicit Settings action asks it to refresh.
     */
    trakt_token_present?: boolean;
}

// Local deviation from upstream: the backend caps the JSONL sync
// history list at the 20 most recent records (SYNC_HISTORY_MAX);
// there is no pagination / load-more.
export const HOME_CURTAIN_KEY = "kiseki-home-curtain";
const MAX_TODAY_TICKS = 30;
const CURTAIN_PULL_TRIGGER_HEIGHT = 24;
const CURTAIN_PULL_TRIGGER_HALF_WIDTH = 36;

function readCurtainPref(): CurtainPref {
    try {
        const raw = localStorage.getItem(HOME_CURTAIN_KEY);
        return raw === "open" || raw === "closed" ? raw : null;
    } catch {
        return null;
    }
}

function clamp01(value: number): number {
    return Math.min(1, Math.max(0, value));
}

/** Whether a pointer release point lands inside an element's bounds. */
function releaseInside(el: HTMLElement | null, e: globalThis.PointerEvent): boolean {
    if (!el) return false;
    const rect = el.getBoundingClientRect();
    return (
        e.clientX >= rect.left &&
        e.clientX <= rect.right &&
        e.clientY >= rect.top &&
        e.clientY <= rect.bottom
    );
}

interface UpDragState {
    startX: number;
    startY: number;
    lastY: number;
    lastT: number;
    moved: boolean;
    fromLift: boolean;
    pid: number;
    /** Element holding pointer capture once the drag threshold passes. */
    captureEl: HTMLElement | null;
}

interface DownDragState {
    startX: number;
    startY: number;
    lastY: number;
    lastT: number;
    moved: boolean;
    pid: number;
    /** Element holding pointer capture once the drag threshold passes. */
    captureEl: HTMLElement | null;
}

const pad2 = (n: number) => String(n).padStart(2, "0");

function formatClock(ts: number): string {
    const d = new Date(ts);
    return `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}

function dayKey(ts: number): string {
    const d = new Date(ts);
    return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`;
}

function isSameDay(a: Date, b: Date): boolean {
    return (
        a.getFullYear() === b.getFullYear() &&
        a.getMonth() === b.getMonth() &&
        a.getDate() === b.getDate()
    );
}

function platformLabel(p: SyncPlatform): string {
    return p === "bangumi" ? "Bangumi" : "Trakt";
}

function displayEpisodeToken(token: string, t: ReturnType<typeof useI18n>): string {
    return token === "电影" ? t("ov_recent_sync_movie") : token;
}

function serverDisplayName(server: string): string {
    const s = server.trim().toLowerCase();
    if (s === "emby") return "Emby";
    if (s === "jellyfin") return "Jellyfin";
    if (s === "plex") return "Plex";
    return server.trim() || "Media Server";
}

// Local deviation: reuse the unit-tested syncSubtitleKind decision
// (overviewSync.ts) instead of duplicating its failed/already rules.
function recordHasFailure(rec: SyncRecord): boolean {
    return syncSubtitleKind(rec) === "failed";
}

function recordAllAlreadyWatched(rec: SyncRecord): boolean {
    return syncSubtitleKind(rec) === "already";
}

function isLocalOnlyRecord(rec: SyncRecord): boolean {
    const actionable = rec.results.filter((r) => r.outcome.kind !== "no_op");
    return actionable.length === 0 && rec.playback != null;
}

/** Records that render a row in the timeline (actionable sync or local-only). */
function isTimelineRecord(rec: SyncRecord): boolean {
    const actionable = rec.results.filter((r) => r.outcome.kind !== "no_op");
    return actionable.length > 0 || (actionable.length === 0 && rec.playback != null);
}

/**
 * Resolve the display name for a platform target row and whether it duplicates
 * the main title (trimmed equality; empty/legacy-season titles count as dupes).
 */
function resolvePlatformTitle(
    mainTitle: string,
    platformTitle: string | null | undefined,
    platform: SyncPlatform,
    seasonLabel: string | null | undefined,
): { name: string; dupe: boolean } {
    const trimmed = (platformTitle ?? "").trim();
    const name =
        platform === "bangumi"
            ? trimmed || mainTitle
            : cleanTraktTitle(trimmed || mainTitle, seasonLabel);
    const dupe = trimmed.length === 0 || name.trim() === mainTitle.trim();
    return { name, dupe };
}

/** Prefix a Trakt episode range with the record's season (`S1` + `E1–E3`). */
function withSeasonPrefix(range: string, seasonLabel: string | null | undefined): string {
    const trimmed = range.trim();
    const season = seasonLabel?.trim() ?? "";
    if (!trimmed || !season) return trimmed;
    if (/^S\d+/i.test(trimmed)) return trimmed;
    return `${season}${trimmed}`;
}

/** Locale-aware short date used in the day annotation (`12月31日`). */
function formatDayDate(ts: number, locale: string): string {
    const date = new Date(ts);
    try {
        const sameYear = date.getFullYear() === new Date().getFullYear();
        return new Intl.DateTimeFormat(locale, {
            ...(sameYear ? {} : { year: "numeric" }),
            month: "long",
            day: "numeric",
        }).format(date);
    } catch {
        return `${date.getFullYear()}-${pad2(date.getMonth() + 1)}-${pad2(date.getDate())}`;
    }
}

/** Record-level visual tone shared by the timeline node and today ticks. */
function recordTone(rec: SyncRecord): "local" | "err" | "muted" | "ok" {
    if (isLocalOnlyRecord(rec)) return "local";
    if (recordHasFailure(rec)) return "err";
    if (recordAllAlreadyWatched(rec)) return "muted";
    return "ok";
}

/** Single-line episode summary shown in tooltips (`S1 E4`). */
function recordEpisodeLabel(rec: SyncRecord, movieLabel: string): string {
    if (rec.is_movie) return movieLabel;
    const watched = rec.watched_summary?.trim() || "";
    if (rec.season_label && watched) return `${rec.season_label} ${watched}`;
    return rec.season_label || watched;
}

/** Pick the primary watched Bangumi item when multiple subjects exist. */
function pickPrimaryBangumiIndex(bgmItems: SyncPlatformResult[]): number {
    if (bgmItems.length <= 1) return 0;
    // Prefer the entry representing the episode(s) just watched (non-empty
    // `current_summary`); when multiple match, the last one is typically the
    // newest season in multi-season backfill order.
    let bestWithCurrent = -1;
    for (let i = 0; i < bgmItems.length; i += 1) {
        const o = bgmItems[i].outcome;
        if (
            (o.kind === "succeeded" ||
                o.kind === "partial" ||
                o.kind === "already_watched") &&
            o.current_summary?.trim()
        ) {
            bestWithCurrent = i;
        }
    }
    if (bestWithCurrent >= 0) return bestWithCurrent;
    return 0;
}

/** Format the concise episode token shown after a Trakt title. */
function formatTraktEpisode(rec: SyncRecord, currentSummary: string): string {
    if (rec.is_movie) return "";
    const cur = currentSummary.trim();
    const season = rec.season_label?.trim() || "";
    if (!cur) return season;
    if (!season) return cur;
    // Avoid duplicating season if `current_summary` already starts with `S`.
    if (/^S\d+/i.test(cur)) return cur;
    return `${season}${cur}`;
}

/** Strip a legacy trailing season suffix (`Show S1`) from Trakt titles. */
function cleanTraktTitle(title: string, seasonLabel: string | null | undefined): string {
    const trimmed = title.trim();
    const season = seasonLabel?.trim();
    if (!season) return trimmed;
    const suffix = ` ${season}`;
    return trimmed.endsWith(suffix) ? trimmed.slice(0, -suffix.length).trim() : trimmed;
}

/** Condense a failure reason to a short badge label; full reason stays in tooltip. */
function shortErrorBadge(reason: string): string {
    const clean = reason.trim();
    if (!clean) return "Error";
    return clean.length > 14 ? `${clean.slice(0, 13)}…` : clean;
}

function SearchGlyph() {
    return (
        <svg
            className="cap-search-ico"
            width="11"
            height="11"
            viewBox="0 0 16 16"
            fill="none"
            aria-hidden="true"
        >
            <circle cx="7" cy="7" r="4.6" stroke="currentColor" strokeWidth="1.5" />
            <path
                d="M10.6 10.6L13.8 13.8"
                stroke="currentColor"
                strokeWidth="1.5"
                strokeLinecap="round"
            />
        </svg>
    );
}

function CopyGlyph() {
    return (
        <svg width="11" height="11" viewBox="0 0 16 16" fill="none" aria-hidden="true">
            <rect
                x="5"
                y="5"
                width="8"
                height="9"
                rx="1.5"
                stroke="currentColor"
                strokeWidth="1.4"
            />
            <path
                d="M11 5V3.5A1.5 1.5 0 0 0 9.5 2h-5A1.5 1.5 0 0 0 3 3.5v7A1.5 1.5 0 0 0 4.5 12H5"
                stroke="currentColor"
                strokeWidth="1.4"
            />
        </svg>
    );
}

function ChevronGlyph() {
    return (
        <svg
            className="chev-mini"
            width="8"
            height="8"
            viewBox="2 3 8 7"
            fill="none"
            aria-hidden="true"
        >
            <path
                d="M3 4.5L6 7.5L9 4.5"
                stroke="currentColor"
                strokeWidth="1.4"
                strokeLinecap="round"
                strokeLinejoin="round"
            />
        </svg>
    );
}

interface Props {
    addToast: (msg: string, err?: boolean) => void;
    status: ServerStatus;
    staticMotion?: boolean;
    /** True when the dial should pause due to focus loss, minimize, or hidden state. */
    dialPaused?: boolean;
    onOpenBangumiMapping: (prefill?: string) => void;
    onOpenSync: () => void;
    /** Jump to Sync → Records & Notifications, highlighting the notify row. */
    onOpenSyncNotify?: () => void;
    onToggleService?: () => void;
    serviceBusy?: boolean;
    /** One-shot notification jump intent; consumed via `onConsumeTimelineJump`. */
    pendingTimelineJump?: { seq: number } | null;
    onConsumeTimelineJump?: (seq: number) => void;
    /** Platform target rows: compact flow (default) or equal fixed columns. */
    platformColumns?: "compact" | "equal";
    /** Reports whether the facade curtain is open (hiding the spinning dial). */
    onCurtainOpenChange?: (open: boolean) => void;
}

/**
 * Isolated 1-second seconds-precision uptime strip (`UPTIME 14m 28s`) for the
 * running empty state so Overview itself never re-renders every second.
 */
function ServiceUptimeStrip({
    visible,
    stopped,
}: {
    visible: boolean;
    stopped: boolean;
}) {
    const uptime = useServerUptimeOrNull(visible);

    if (!stopped && uptime === null) return null;
    return (
        <div className="empty-arch-strip">
            <div className="empty-arch-cell">
                {stopped ? (
                    <span className="empty-arch-v is-stopped">OFFLINE</span>
                ) : (
                    <>
                        <span className="empty-arch-k">UPTIME</span>
                        <span className="empty-arch-v">
                            {formatUptimeWithSeconds(uptime ?? 0)}
                        </span>
                    </>
                )}
            </div>
        </div>
    );
}

interface DrawerEntry {
    key: string;
    platform: SyncPlatform;
    name: string;
    /** Platform title equals the main title (hidden in the drawer row). */
    dupe: boolean;
    eps: string;
    kind: "ok" | "partial" | "failed";
    badge?: string;
    tip?: string;
    /** Link/mapping halves, decided by `syncPillAction` (https-gated). */
    pill: SyncPillAction;
}

/**
 * Single-tone warm-white trail rail spanning from a day group's first node to
 * its last node. Re-measures while this group's backfill drawer animates
 * open/closed (or the layout actually changes) so the line length always
 * tracks the real node positions.
 */
function DayRail({
    expandedKey,
    staticMotion,
    active,
}: {
    /** Per-group expansion signature; only changing groups restart tracking. */
    expandedKey: string;
    staticMotion: boolean;
    active: boolean;
}) {
    const railRef = useRef<HTMLSpanElement>(null);
    const prevRef = useRef<{ active: boolean; expandedKey: string } | null>(null);

    useLayoutEffect(() => {
        const rail = railRef.current;
        const container = rail?.parentElement;
        const prev = prevRef.current;
        prevRef.current = { active, expandedKey };
        if (!rail || !container || !active) return;
        const expandedChanged = prev !== null && prev.expandedKey !== expandedKey;

        let trackRaf = 0;
        let resizeRaf = 0;
        let lastTop = -1;
        let lastHeight = -1;
        let lastOpacity = "";
        let lastNodeCount = -1;

        const measure = () => {
            const nodes = container.querySelectorAll<HTMLElement>(
                ".tl-axis .tl-node-btn, .tl-axis .tl-node-wrap",
            );
            const nodeCount = nodes.length;
            if (nodeCount === 0) {
                if (lastOpacity !== "0") {
                    rail.style.opacity = "0";
                    lastOpacity = "0";
                    lastNodeCount = 0;
                }
                return;
            }
            const containerRect = container.getBoundingClientRect();
            const first = nodes[0].getBoundingClientRect();
            const last = nodes[nodeCount - 1].getBoundingClientRect();
            const top = first.top + first.height / 2 - containerRect.top;
            const bottom = last.top + last.height / 2 - containerRect.top;
            const height = Math.max(0, bottom - top);
            const opacity = height > 0.5 ? "1" : "0";
            if (
                nodeCount === lastNodeCount &&
                opacity === lastOpacity &&
                Math.abs(top - lastTop) < 0.05 &&
                Math.abs(height - lastHeight) < 0.05
            ) {
                return;
            }
            lastTop = top;
            lastHeight = height;
            lastOpacity = opacity;
            lastNodeCount = nodeCount;
            rail.style.top = `${top}px`;
            rail.style.height = `${height}px`;
            rail.style.opacity = opacity;
        };

        // Coalesce ResizeObserver / window resize / transition-end notifications
        // into their own frame handle so they never collide with or cancel the
        // drawer track loop.
        const scheduleResizeMeasure = () => {
            if (resizeRaf !== 0) return;
            if (typeof window.requestAnimationFrame === "function") {
                resizeRaf = window.requestAnimationFrame(() => {
                    resizeRaf = 0;
                    measure();
                });
            } else {
                measure();
            }
        };

        const stopTrack = () => {
            if (trackRaf !== 0) {
                if (typeof window.cancelAnimationFrame === "function") {
                    window.cancelAnimationFrame(trackRaf);
                }
                trackRaf = 0;
            }
        };

        measure();

        let ro: ResizeObserver | null = null;
        if (typeof ResizeObserver !== "undefined") {
            ro = new ResizeObserver(scheduleResizeMeasure);
            ro.observe(container);
        }
        window.addEventListener("resize", scheduleResizeMeasure);

        // The drawer grid animates `grid-template-rows` on its own; finish the
        // final position as soon as that transition ends instead of polling.
        const onTransitionEnd = (event: TransitionEvent) => {
            if (event.propertyName !== "grid-template-rows") return;
            stopTrack();
            scheduleResizeMeasure();
        };
        container.addEventListener("transitionend", onTransitionEnd);

        // Track this group's drawer transition frame by frame only when its own
        // expansion state changed. An `active` flip just measures once.
        if (
            expandedChanged &&
            typeof window.requestAnimationFrame === "function" &&
            !staticMotion &&
            !prefersReducedMotion()
        ) {
            const start = performance.now();
            const tick = () => {
                measure();
                if (performance.now() - start < 320) {
                    trackRaf = window.requestAnimationFrame(tick);
                } else {
                    trackRaf = 0;
                }
            };
            trackRaf = window.requestAnimationFrame(tick);
        }

        return () => {
            if (typeof window.cancelAnimationFrame === "function") {
                if (trackRaf !== 0) window.cancelAnimationFrame(trackRaf);
                if (resizeRaf !== 0) window.cancelAnimationFrame(resizeRaf);
            }
            ro?.disconnect();
            window.removeEventListener("resize", scheduleResizeMeasure);
            container.removeEventListener("transitionend", onTransitionEnd);
        };
    }, [expandedKey, staticMotion, active]);

    return <span ref={railRef} className="trail-rail" aria-hidden="true" />;
}

export default function Overview({
    addToast,
    status,
    staticMotion = false,
    dialPaused = false,
    onOpenBangumiMapping,
    onOpenSync,
    onOpenSyncNotify,
    onToggleService,
    serviceBusy = false,
    pendingTimelineJump = null,
    onConsumeTimelineJump,
    platformColumns = "compact",
    onCurtainOpenChange,
}: Props) {
    const t = useI18n();
    const locale = useLocale();
    const { focused, minimized, documentVisible } = useWindowActivity();
    const pollsSuspended = minimized || !documentVisible;
    const [recentSyncs, setRecentSyncs] = useState<SyncRecord[]>([]);
    const [todayCutoff, setTodayCutoff] = useState<number>(() => startOfTodayMs());
    const [syncConfigured, setSyncConfigured] = useState(false);
    // False until the first config + recent-sync fetch has settled, so the
    // empty state never flashes "本地桥接已就绪" before the data arrives.
    const [initialLoaded, setInitialLoaded] = useState(false);
    const [expanded, setExpanded] = useState<Record<number, boolean>>({});
    const [copyingId, setCopyingId] = useState<number | null>(null);
    const [flashId, setFlashId] = useState<number | null>(null);
    const [confirmClearSyncs, setConfirmClearSyncs] = useState(false);
    const syncsEpochRef = useRef(0);
    // Latest refresh wins: overlapping refreshes (5s poll, manual,
    // notification click) resolve out of order, and an older
    // response landing last must not overwrite the newer list.
    const syncsSeqRef = useRef(createLatestRequestGuard());
    // Promise of the most recently started refreshSyncs, so a
    // caller superseded by a newer refresh can wait out that
    // refresh instead of settling on its own stale result.
    const syncsLatestRefreshRef = useRef<Promise<
        "ok" | "empty" | "error" | "stale" | "epoch-stale"
    > | null>(null);
    // Whether the latest refresh may be shared by a concurrent
    // poll/focus trigger (upstream coalescing). Jump-triggered
    // refreshes are never coalescable; see refreshSyncs.
    const syncsLatestCoalescableRef = useRef(false);
    const confirmClearTimerRef = useRef<number | undefined>(undefined);
    const syncsSigRef = useRef("");
    const lastConfigErrorRef = useRef<string | null>(null);
    const [curtainPref, setCurtainPref] = useState<CurtainPref>(() => readCurtainPref());
    // Local deviation from upstream: a notification jump reveals the
    // timeline for this visit only (transient override), never
    // rewriting the persisted curtain preference. Any manual toggle
    // clears the override and persists as usual.
    const [curtainTransientOpen, setCurtainTransientOpen] = useState(false);
    const [curtainDragging, setCurtainDragging] = useState(false);
    const [curtainAnimating, setCurtainAnimating] = useState(false);
    const [showPull, setShowPull] = useState(false);
    const showPullRef = useRef(false);
    const stageRef = useRef<HTMLDivElement>(null);
    const pullGeomRef = useRef<{ centerX: number; pullTop: number } | null>(null);
    const pendingStagePointRef = useRef<{ x: number; y: number } | null>(null);
    const pointerMoveRafRef = useRef(0);
    const trailRef = useRef<HTMLElement>(null);
    const curtainRef = useRef<HTMLElement>(null);
    const liftRef = useRef<HTMLButtonElement>(null);
    const dialCoreRef = useRef<HTMLButtonElement>(null);
    const pullRef = useRef<HTMLButtonElement>(null);
    const animTimerRef = useRef<number | null>(null);
    const blockClickRef = useRef(false);
    const blockClickTimerRef = useRef<number | null>(null);
    const upDragRef = useRef<UpDragState | null>(null);
    const downDragRef = useRef<DownDragState | null>(null);
    const activeDragPointerId = useCallback(
        () => upDragRef.current?.pid ?? downDragRef.current?.pid ?? null,
        [],
    );
    const releaseDragCapture = useCallback((el: HTMLElement | null, pid: number) => {
        try {
            if (el?.hasPointerCapture(pid)) el.releasePointerCapture(pid);
        } catch {
            /* capture already gone (implicit release on up/cancel) */
        }
    }, []);
    const progressRef = useRef(0);
    const prevOpenRef = useRef<boolean | null>(null);
    const firstCurtainApplyRef = useRef(true);
    const pendingFocusRef = useRef<"trail" | "lift" | "core" | null>(null);
    const flashTimerRef = useRef<number | null>(null);
    const failCycleRef = useRef<Record<string, number>>({});
    const jumpDoneSeqRef = useRef(0);
    const jumpRunningRef = useRef<number | null>(null);
    const jumpTimerRef = useRef<number | null>(null);
    const consumeJumpRef = useRef(onConsumeTimelineJump);
    // Notification reveal waiting for its refresh to confirm records.
    // The transient override is only set once records are known to
    // exist; generation guards settlements from superseded clicks,
    // and manual toggles / clearing history invalidate the pending
    // reveal outright (the jump effect re-checks the generation
    // after its refresh, so a manual close mid-flight wins).
    const pendingRevealRef = useRef<PendingCurtainReveal | null>(null);
    const revealGenRef = useRef(0);
    // Seq of a jump whose layout-settle gate has been released
    // early: a manual toggle, a poll consuming the reveal, or TTL
    // expiry supersedes the jump while its intent is still
    // unconsumed, and the layout effect must settle to the new
    // open state immediately instead of waiting for the jump's
    // refresh to land (class/inert flip at once; the transform
    // must not lag behind them).
    const releasedJumpSeqRef = useRef(0);
    const releaseJumpGate = useCallback(() => {
        if (jumpRunningRef.current !== null) {
            releasedJumpSeqRef.current = jumpRunningRef.current;
        }
    }, []);
    const invalidatePendingReveal = useCallback(() => {
        revealGenRef.current += 1;
        pendingRevealRef.current = null;
        releaseJumpGate();
    }, [releaseJumpGate]);
    const applyRevealSettlement = useCallback(
        (settled: CurtainRevealSettlement) => {
            pendingRevealRef.current = settled.pending;
            if (settled.expired) {
                // Pending null from expiry must not read as
                // poll-consumed: bump the generation so the jump's
                // own late refresh finishes without reopening.
                revealGenRef.current += 1;
                releaseJumpGate();
            } else if (settled.pending === null && settled.transientOpen === true) {
                // A poll consumed the reveal and opened the
                // curtain; let the layout effect settle now.
                releaseJumpGate();
            }
            if (settled.transientOpen !== null) {
                setCurtainTransientOpen(settled.transientOpen);
            }
        },
        [releaseJumpGate],
    );

    useEffect(() => {
        consumeJumpRef.current = onConsumeTimelineJump;
    }, [onConsumeTimelineJump]);

    const recordsExist = recentSyncs.length > 0;
    const isOpen = isCurtainOpen({
        initialLoaded,
        recordsExist,
        pref: curtainPref,
        transientOpen: curtainTransientOpen,
    });
    // Latest open state for drag teardown: a flip under a live
    // drag runs the layout settle for the new state first and
    // the passive drag cleanup after it, so teardown settling
    // to the drag-start closure value would overwrite that
    // settle and stick the curtain raised over a closed, inert
    // timeline. Layout-updated, so the ref already holds the
    // new state when the passive cleanup runs.
    const isOpenRef = useRef(isOpen);
    useLayoutEffect(() => {
        isOpenRef.current = isOpen;
    }, [isOpen]);
    const recordsExistRef = useRef(recordsExist);
    const curtainAnimatingRef = useRef(curtainAnimating);

    useEffect(() => {
        onCurtainOpenChange?.(isOpen);
    }, [isOpen, onCurtainOpenChange]);

    useEffect(() => {
        return () => {
            onCurtainOpenChange?.(false);
        };
    }, [onCurtainOpenChange]);

    useEffect(() => {
        recordsExistRef.current = recordsExist;
        curtainAnimatingRef.current = curtainAnimating;
        showPullRef.current = showPull;
    }, [recordsExist, curtainAnimating, showPull]);

    const clearAnimTimer = useCallback(() => {
        if (animTimerRef.current !== null) {
            window.clearTimeout(animTimerRef.current);
            animTimerRef.current = null;
        }
    }, []);

    const settleCurtain = useCallback(
        (p: number, animated: boolean) => {
            const el = curtainRef.current;
            if (!el) return;
            const target = clamp01(p);
            progressRef.current = target;
            const useAnim = animated && !staticMotion && !prefersReducedMotion();
            if (animTimerRef.current !== null) {
                window.clearTimeout(animTimerRef.current);
                animTimerRef.current = null;
            }
            el.style.transition = useAnim
                ? "transform 420ms cubic-bezier(0.22, 1, 0.36, 1)"
                : "none";
            el.style.transform = `translate3d(0, ${(-target * 100).toFixed(3)}%, 0)`;
            if (useAnim) {
                setCurtainAnimating(true);
                animTimerRef.current = window.setTimeout(() => {
                    animTimerRef.current = null;
                    setCurtainAnimating(false);
                }, 460);
            } else {
                setCurtainAnimating(false);
            }
        },
        [staticMotion],
    );

    const setCurtainProgress = useCallback((p: number) => {
        const el = curtainRef.current;
        if (!el) return;
        const target = clamp01(p);
        progressRef.current = target;
        el.style.transition = "none";
        el.style.transform = `translate3d(0, ${(-target * 100).toFixed(3)}%, 0)`;
    }, []);

    // Swallow the trailing click of a drag press: the press that
    // dragged (or was abandoned mid-drag) must not also land as a
    // click on the lift/pull/dial control under the release point.
    const suppressNextClick = useCallback(() => {
        blockClickRef.current = true;
        if (blockClickTimerRef.current !== null) {
            window.clearTimeout(blockClickTimerRef.current);
        }
        blockClickTimerRef.current = window.setTimeout(() => {
            blockClickRef.current = false;
            blockClickTimerRef.current = null;
        }, 150);
    }, []);

    // Abandon drag(s) without toggling: pointercancel, window blur
    // (Alt-Tab release never delivers pointerup), a move proving the
    // button was released outside the window before capture, or a
    // fresh pointerdown reusing a zombie drag's pointerId. A drag
    // that never passed its threshold has nothing to settle.
    const cancelCurtainDrags = useCallback(
        (cancelledUp: UpDragState | null, cancelledDown: DownDragState | null) => {
            if (!cancelledUp && !cancelledDown) return;
            if (cancelledUp) {
                upDragRef.current = null;
                releaseDragCapture(cancelledUp.captureEl, cancelledUp.pid);
            }
            if (cancelledDown) {
                downDragRef.current = null;
                releaseDragCapture(cancelledDown.captureEl, cancelledDown.pid);
            }
            if (!upDragRef.current && !downDragRef.current) {
                document.body.style.userSelect = "";
            }
            const moved = Boolean(cancelledUp?.moved || cancelledDown?.moved);
            // A moved drag abandoned without pointerup can still
            // deliver its press's trailing click (pointercancel /
            // zombie-clearing pointerdown): suppress it like a
            // drag-finish release does, or it toggles the control
            // under the pointer the drag just settled away from.
            if (moved) suppressNextClick();
            const target = curtainDragTeardownTarget({
                moved,
                latestOpen: isOpenRef.current,
            });
            if (target === null) return;
            setCurtainDragging(false);
            settleCurtain(target, true);
        },
        [releaseDragCapture, settleCurtain, suppressNextClick],
    );

    // A fresh primary pointerdown with the active drag's pointerId
    // proves that drag's pointerup was missed (a pointer cannot go
    // down twice): clear the zombie so the active-drag gate does not
    // block this real drag. Other buttons of the same mouse pointer
    // must not cancel a live primary drag.
    const clearZombieDragForPointerDown = useCallback(
        (e: ReactPointerEvent<HTMLElement>): boolean => {
            if (!e.isPrimary || e.button !== 0) return false;
            if (activeDragPointerId() !== e.pointerId) return false;
            const moved =
                (upDragRef.current?.moved ?? false) ||
                (downDragRef.current?.moved ?? false);
            cancelCurtainDrags(upDragRef.current, downDragRef.current);
            // A moved zombie settles with an animation whose state
            // change re-runs the drag effect; starting the new drag
            // on this same press would let that cleanup kill it.
            // The press only cancels — the next one drags cleanly.
            return moved;
        },
        [activeDragPointerId, cancelCurtainDrags],
    );

    useLayoutEffect(() => {
        if (!initialLoaded) return;
        // A pending notification jump owns the first settle (and animation).
        // Never let the saved preference drag the curtain back mid-flight.
        if (
            pendingTimelineJump &&
            pendingTimelineJump.seq > jumpDoneSeqRef.current &&
            pendingTimelineJump.seq !== releasedJumpSeqRef.current
        ) {
            return;
        }
        const first = firstCurtainApplyRef.current;
        const target = isOpen ? 1 : 0;
        if (first) {
            firstCurtainApplyRef.current = false;
            settleCurtain(target, false);
            return;
        }
        if (Math.abs(progressRef.current - target) <= 0.001) return;
        settleCurtain(target, true);
    }, [initialLoaded, isOpen, recordsExist, settleCurtain, pendingTimelineJump]);

    useEffect(() => {
        return () => {
            if (animTimerRef.current !== null) {
                window.clearTimeout(animTimerRef.current);
                animTimerRef.current = null;
            }
            if (blockClickTimerRef.current !== null) {
                window.clearTimeout(blockClickTimerRef.current);
                blockClickTimerRef.current = null;
            }
            if (flashTimerRef.current !== null) {
                window.clearTimeout(flashTimerRef.current);
                flashTimerRef.current = null;
            }
            document.body.style.userSelect = "";
        };
    }, []);

    const scrollTrailToTop = useCallback(() => {
        const trail = trailRef.current;
        if (!trail) return;
        if (typeof trail.scrollTo === "function") {
            trail.scrollTo({ top: 0, behavior: "auto" });
        } else {
            trail.scrollTop = 0;
        }
    }, []);

    /** Scroll a rendered record row into view and flash its node for 1.8s. */
    const revealRecord = useCallback(
        (recordId: number) => {
            const trail = trailRef.current;
            if (!trail) return;
            const row = trail.querySelector<HTMLElement>(
                `[data-record-id="${recordId}"]`,
            );
            if (!row) {
                scrollTrailToTop();
                return;
            }
            const trailRect = trail.getBoundingClientRect();
            const rowRect = row.getBoundingClientRect();
            const targetTop =
                trail.scrollTop +
                (rowRect.top - trailRect.top) -
                trailRect.height / 2 +
                rowRect.height / 2;
            const behavior = staticMotion || prefersReducedMotion() ? "auto" : "smooth";
            const top = Math.max(0, targetTop);
            if (typeof trail.scrollTo === "function") {
                trail.scrollTo({ top, behavior });
            } else {
                trail.scrollTop = top;
            }
            setFlashId(recordId);
            if (flashTimerRef.current !== null) {
                window.clearTimeout(flashTimerRef.current);
            }
            flashTimerRef.current = window.setTimeout(() => {
                flashTimerRef.current = null;
                setFlashId(null);
            }, 1800);
        },
        [scrollTrailToTop, staticMotion],
    );

    /** Ensure the timeline is visible (opening the curtain if needed), then jump. */
    const jumpToRecord = useCallback(
        (recordId: number) => {
            if (!isOpen) {
                if (!recordsExist) {
                    scrollTrailToTop();
                    return;
                }
                try {
                    localStorage.setItem(HOME_CURTAIN_KEY, "open");
                } catch {
                    /* ignore */
                }
                invalidatePendingReveal();
                setCurtainTransientOpen(false);
                setShowPull(false);
                setCurtainPref("open");
                window.setTimeout(() => revealRecord(recordId), 0);
                return;
            }
            revealRecord(recordId);
        },
        [isOpen, recordsExist, revealRecord, scrollTrailToTop, invalidatePendingReveal],
    );

    /** Cycle through a day's failure rows (wraps when multiple). */
    const jumpToDayFailure = useCallback(
        (groupKey: string, failures: SyncRecord[]) => {
            if (failures.length === 0) {
                scrollTrailToTop();
                return;
            }
            const idx = (failCycleRef.current[groupKey] ?? 0) % failures.length;
            failCycleRef.current[groupKey] = (idx + 1) % failures.length;
            jumpToRecord(failures[idx].id);
        },
        [jumpToRecord, scrollTrailToTop],
    );

    const handleStageClickCapture = useCallback((e: ReactMouseEvent<HTMLDivElement>) => {
        if (!blockClickRef.current) return;
        blockClickRef.current = false;
        if (blockClickTimerRef.current !== null) {
            window.clearTimeout(blockClickTimerRef.current);
            blockClickTimerRef.current = null;
        }
        e.preventDefault();
        e.stopPropagation();
    }, []);

    const handleStageFocusCapture = useCallback(
        (e: ReactFocusEvent<HTMLDivElement>) => {
            if (!initialLoaded) return;
            const target = e.target as HTMLElement;
            if (isOpen && curtainRef.current?.contains(target)) {
                e.stopPropagation();
                trailRef.current?.focus({ preventScroll: true });
            } else if (!isOpen && trailRef.current?.contains(target)) {
                e.stopPropagation();
                (liftRef.current ?? dialCoreRef.current)?.focus({
                    preventScroll: true,
                });
            } else if (!isOpen && pullRef.current === target) {
                e.stopPropagation();
                dialCoreRef.current?.focus({ preventScroll: true });
            }
        },
        [initialLoaded, isOpen],
    );

    const clearPendingStageMove = useCallback(() => {
        pendingStagePointRef.current = null;
        if (pointerMoveRafRef.current !== 0) {
            if (typeof window.cancelAnimationFrame === "function") {
                window.cancelAnimationFrame(pointerMoveRafRef.current);
            }
            pointerMoveRafRef.current = 0;
        }
    }, []);

    const applyStagePointerMoveFrame = useCallback(() => {
        pointerMoveRafRef.current = 0;
        const point = pendingStagePointRef.current;
        pendingStagePointRef.current = null;
        if (!point) return;
        if (
            !isOpenRef.current ||
            !recordsExistRef.current ||
            curtainAnimatingRef.current ||
            (upDragRef.current?.moved ?? false) ||
            (downDragRef.current?.moved ?? false)
        ) {
            showPullRef.current = false;
            setShowPull((prev) => (prev ? false : prev));
            return;
        }
        const stage = stageRef.current;
        if (!stage) return;
        const rect = stage.getBoundingClientRect();
        const pull = pullRef.current;
        const pullRect = pull?.getBoundingClientRect();
        const overPull =
            showPullRef.current &&
            pullRect !== undefined &&
            point.x >= pullRect.left &&
            point.x <= pullRect.right &&
            point.y >= pullRect.top &&
            point.y <= pullRect.bottom;
        const dx = point.x - (rect.left + rect.width / 2);
        // Layout top, not the transformed rect: the hidden handle is
        // offset by translateY(-4px), which would otherwise flip showPull
        // at the 4px boundary on every pointer move.
        const pullTop = rect.top + (pull?.offsetTop ?? 0);
        const nearTop =
            overPull ||
            (point.y >= pullTop &&
                point.y - pullTop <= CURTAIN_PULL_TRIGGER_HEIGHT &&
                Math.abs(dx) <= CURTAIN_PULL_TRIGGER_HALF_WIDTH);
        showPullRef.current = nearTop;
        setShowPull((prev) => (prev === nearTop ? prev : nearTop));
    }, []);

    // Cache the stage/pull geometry used for the coarse sensing-zone early exit;
    // exact boundaries are still read fresh inside the coalesced frame.
    useEffect(() => {
        if (!isOpen || !recordsExist) {
            pullGeomRef.current = null;
            return;
        }
        const stage = stageRef.current;
        const pull = pullRef.current;
        if (!stage || !pull) return;
        const refresh = () => {
            const rect = stage.getBoundingClientRect();
            pullGeomRef.current = {
                centerX: rect.left + rect.width / 2,
                pullTop: rect.top + pull.offsetTop,
            };
        };
        refresh();
        const invalidateGeom = () => {
            pullGeomRef.current = null;
        };
        window.addEventListener("resize", refresh);
        window.addEventListener("scroll", invalidateGeom, {
            passive: true,
            capture: true,
        });
        let ro: ResizeObserver | null = null;
        if (typeof ResizeObserver !== "undefined") {
            ro = new ResizeObserver(refresh);
            ro.observe(stage);
        }
        return () => {
            window.removeEventListener("resize", refresh);
            window.removeEventListener("scroll", invalidateGeom, {
                capture: true,
            });
            ro?.disconnect();
        };
    }, [isOpen, recordsExist, curtainAnimating]);

    useEffect(() => clearPendingStageMove, [clearPendingStageMove]);

    const handleStagePointerMove = useCallback(
        (e: ReactPointerEvent<HTMLDivElement>) => {
            if (
                !isOpen ||
                !recordsExist ||
                curtainAnimating ||
                (upDragRef.current?.moved ?? false) ||
                (downDragRef.current?.moved ?? false)
            ) {
                clearPendingStageMove();
                showPullRef.current = false;
                setShowPull((prev) => (prev ? false : prev));
                return;
            }
            let geom = pullGeomRef.current;
            if (geom === null) {
                const stage = stageRef.current;
                const pull = pullRef.current;
                if (!stage || !pull) return;
                const rect = stage.getBoundingClientRect();
                geom = {
                    centerX: rect.left + rect.width / 2,
                    pullTop: rect.top + pull.offsetTop,
                };
                pullGeomRef.current = geom;
            }
            // Coarse sensing-zone early exit: the 24px-tall, 72px-wide trigger
            // strip and the 40×32 pull handle both sit inside this box, so
            // events outside it can never change `showPull`.
            const dxCoarse = e.clientX - geom.centerX;
            const dyCoarse = e.clientY - geom.pullTop;
            if (Math.abs(dxCoarse) > 96 || dyCoarse < -32 || dyCoarse > 72) {
                clearPendingStageMove();
                showPullRef.current = false;
                setShowPull((prev) => (prev ? false : prev));
                return;
            }
            pendingStagePointRef.current = { x: e.clientX, y: e.clientY };
            if (pointerMoveRafRef.current !== 0) return;
            if (typeof window.requestAnimationFrame === "function") {
                pointerMoveRafRef.current = window.requestAnimationFrame(
                    applyStagePointerMoveFrame,
                );
            } else {
                applyStagePointerMoveFrame();
            }
        },
        [
            isOpen,
            recordsExist,
            curtainAnimating,
            clearPendingStageMove,
            applyStagePointerMoveFrame,
        ],
    );

    const handleStagePointerLeave = useCallback(() => {
        clearPendingStageMove();
        showPullRef.current = false;
        setShowPull((prev) => (prev ? false : prev));
    }, [clearPendingStageMove]);

    const requestCurtain = useCallback(
        (nextOpen: boolean, focusTarget: "trail" | "lift" | "core" | null) => {
            if (nextOpen && !recordsExist) return;
            // A manual toggle supersedes a pending notification
            // reveal even when it settles on the current state:
            // closing by hand must not be undone when the jump's
            // refresh lands.
            invalidatePendingReveal();
            if (nextOpen === isOpen) return;
            try {
                localStorage.setItem(HOME_CURTAIN_KEY, nextOpen ? "open" : "closed");
            } catch {
                /* ignore */
            }
            if (focusTarget) pendingFocusRef.current = focusTarget;
            setShowPull(false);
            setCurtainTransientOpen(false);
            setCurtainPref(nextOpen ? "open" : "closed");
        },
        [recordsExist, isOpen, invalidatePendingReveal],
    );

    const handleLiftClick = useCallback(() => {
        requestCurtain(true, "trail");
    }, [requestCurtain]);

    const handlePullClick = useCallback(() => {
        if (!recordsExist || !isOpen) return;
        requestCurtain(false, "lift");
    }, [isOpen, recordsExist, requestCurtain]);

    const handlePullPointerDown = useCallback(
        (e: ReactPointerEvent<HTMLButtonElement>) => {
            if (clearZombieDragForPointerDown(e)) return;
            if (
                !canStartCurtainDrag({
                    activePointerId: activeDragPointerId(),
                    isPrimary: e.isPrimary,
                    button: e.button,
                }) ||
                !isOpen ||
                !recordsExist ||
                curtainAnimating
            ) {
                return;
            }
            downDragRef.current = {
                startX: e.clientX,
                startY: e.clientY,
                lastY: e.clientY,
                lastT: performance.now(),
                moved: false,
                pid: e.pointerId,
                captureEl: null,
            };
        },
        [
            isOpen,
            recordsExist,
            curtainAnimating,
            activeDragPointerId,
            clearZombieDragForPointerDown,
        ],
    );

    const handleCurtainPointerDown = useCallback(
        (e: ReactPointerEvent<HTMLElement>) => {
            if (clearZombieDragForPointerDown(e)) return;
            // Only the visible "View timeline" lift control starts a curtain
            // pull. The dial, ticks and blank curtain stay click-only so a
            // slight pointer move can never be mistaken for an upward drag.
            if (
                !canStartCurtainDrag({
                    activePointerId: activeDragPointerId(),
                    isPrimary: e.isPrimary,
                    button: e.button,
                }) ||
                !recordsExist ||
                isOpen ||
                curtainAnimating ||
                !liftRef.current?.contains(e.target as Node)
            ) {
                return;
            }
            upDragRef.current = {
                startX: e.clientX,
                startY: e.clientY,
                lastY: e.clientY,
                lastT: performance.now(),
                moved: false,
                fromLift: true,
                pid: e.pointerId,
                captureEl: null,
            };
        },
        [
            isOpen,
            recordsExist,
            curtainAnimating,
            activeDragPointerId,
            clearZombieDragForPointerDown,
        ],
    );

    useEffect(() => {
        if (!initialLoaded) return;

        const finishToggle = (
            nextOpen: boolean,
            focusTarget: "trail" | "lift" | "core",
            persist: boolean,
        ) => {
            // Any manual drag finish supersedes a pending reveal,
            // even one that settles back to the current state.
            invalidatePendingReveal();
            if (nextOpen !== isOpen) {
                if (persist) {
                    try {
                        localStorage.setItem(
                            HOME_CURTAIN_KEY,
                            nextOpen ? "open" : "closed",
                        );
                    } catch {
                        /* ignore */
                    }
                }
                pendingFocusRef.current = focusTarget;
                setShowPull(false);
                setCurtainTransientOpen(false);
                setCurtainPref(nextOpen ? "open" : "closed");
                return;
            }
            settleCurtain(nextOpen ? 1 : 0, true);
        };

        const onMove = (e: globalThis.PointerEvent) => {
            const up = upDragRef.current;
            const upAction = curtainDragMoveAction({
                activePointerId: up?.pid,
                pointerId: e.pointerId,
                buttons: e.buttons,
            });
            if (up && upAction === "cancel") {
                // Primary button already released: the pointerup was
                // missed (outside the window / Alt-Tab, pre-capture).
                // Cancel the zombie instead of dragging on hover.
                cancelCurtainDrags(up, null);
                return;
            }
            if (up && upAction === "track") {
                const dx = e.clientX - up.startX;
                const dy = e.clientY - up.startY;
                if (!up.moved) {
                    if (Math.hypot(dx, dy) <= 24) return;
                    if (dy >= 0) {
                        upDragRef.current = null;
                        return;
                    }
                    up.moved = true;
                    clearAnimTimer();
                    setCurtainAnimating(false);
                    setCurtainDragging(true);
                    setShowPull(false);
                    document.body.style.userSelect = "none";
                    try {
                        const el = curtainRef.current;
                        if (el) {
                            el.setPointerCapture(up.pid);
                            up.captureEl = el;
                        }
                    } catch {
                        /* ignore */
                    }
                }
                const height = stageRef.current?.clientHeight || 1;
                setCurtainProgress(-dy / height);
                up.lastY = e.clientY;
                up.lastT = performance.now();
                return;
            }

            const down = downDragRef.current;
            const downAction = curtainDragMoveAction({
                activePointerId: down?.pid,
                pointerId: e.pointerId,
                buttons: e.buttons,
            });
            if (down && downAction === "cancel") {
                cancelCurtainDrags(null, down);
                return;
            }
            if (down && downAction === "track") {
                const dyDown = e.clientY - down.startY;
                if (!down.moved) {
                    if (dyDown < 18) return;
                    down.moved = true;
                    clearAnimTimer();
                    setCurtainAnimating(false);
                    setCurtainDragging(true);
                    setShowPull(false);
                    document.body.style.userSelect = "none";
                    try {
                        const el = pullRef.current;
                        if (el) {
                            el.setPointerCapture(down.pid);
                            down.captureEl = el;
                        }
                    } catch {
                        /* ignore */
                    }
                }
                const height = stageRef.current?.clientHeight || 1;
                setCurtainProgress(1 - dyDown / height);
                down.lastY = e.clientY;
                down.lastT = performance.now();
            }
        };

        const onUp = (e: globalThis.PointerEvent) => {
            const up = upDragRef.current;
            const upAction = curtainDragUpAction({
                activePointerId: up?.pid,
                pointerId: e.pointerId,
                button: e.button,
                moved: up?.moved ?? false,
                startedOnToggle: up?.fromLift ?? false,
                releasedOnToggle: releaseInside(liftRef.current, e),
            });
            if (up && upAction !== "ignore") {
                upDragRef.current = null;
                releaseDragCapture(up.captureEl, up.pid);
                if (!downDragRef.current) document.body.style.userSelect = "";
                if (upAction !== "drag-finish") {
                    // Undragged release: toggle only when it lands back
                    // on the lift button; sliding off it first cancels
                    // the click (and its trailing click event), while a
                    // press that started elsewhere on the curtain lets
                    // the click reach its real target (dial core, …).
                    if (upAction === "toggle") {
                        finishToggle(true, "trail", true);
                        suppressNextClick();
                    } else if (upAction === "discard-suppress-click") {
                        suppressNextClick();
                    }
                    return;
                }
                setCurtainDragging(false);
                const height = stageRef.current?.clientHeight || 1;
                const totalUp = up.startY - e.clientY;
                const dt = Math.max(1, performance.now() - up.lastT);
                const velocity = (e.clientY - up.lastY) / dt;
                if (totalUp < 24) {
                    settleCurtain(0, true);
                    suppressNextClick();
                    return;
                }
                const progress = clamp01(totalUp / height);
                const shouldOpen = progress > 0.28 || velocity < -0.3;
                finishToggle(shouldOpen, shouldOpen ? "trail" : "lift", shouldOpen);
                suppressNextClick();
                return;
            }

            const down = downDragRef.current;
            const downAction = curtainDragUpAction({
                activePointerId: down?.pid,
                pointerId: e.pointerId,
                button: e.button,
                moved: down?.moved ?? false,
                // The pull button is the only down-drag start surface.
                startedOnToggle: true,
                releasedOnToggle: releaseInside(pullRef.current, e),
            });
            if (down && downAction !== "ignore") {
                downDragRef.current = null;
                releaseDragCapture(down.captureEl, down.pid);
                if (!upDragRef.current) document.body.style.userSelect = "";
                if (downAction !== "drag-finish") {
                    // Same click rule as the lift side: an undragged
                    // release off the pull button must not close.
                    if (downAction === "toggle") {
                        finishToggle(false, "lift", true);
                    }
                    suppressNextClick();
                    return;
                }
                setCurtainDragging(false);
                const height = stageRef.current?.clientHeight || 1;
                const totalDown = e.clientY - down.startY;
                const dt = Math.max(1, performance.now() - down.lastT);
                const velocity = (e.clientY - down.lastY) / dt;
                if (totalDown < 18) {
                    finishToggle(false, "lift", true);
                    suppressNextClick();
                    return;
                }
                const progress = clamp01(1 - totalDown / height);
                const shouldClose = progress < 0.72 || velocity > 0.3;
                finishToggle(!shouldClose, shouldClose ? "lift" : "trail", shouldClose);
                suppressNextClick();
                return;
            }
        };

        const onCancel = (e: globalThis.PointerEvent) => {
            const up = upDragRef.current;
            const down = downDragRef.current;
            const cancelledUp =
                up && isCurtainDragPointer(up.pid, e.pointerId) ? up : null;
            const cancelledDown =
                !cancelledUp && down && isCurtainDragPointer(down.pid, e.pointerId)
                    ? down
                    : null;
            cancelCurtainDrags(cancelledUp, cancelledDown);
        };

        // Losing window focus mid-drag (Alt-Tab) can swallow the
        // pointerup entirely; abandon any drag instead of leaving a
        // zombie that hover then steers or the gate then blocks on.
        const onBlur = () => {
            cancelCurtainDrags(upDragRef.current, downDragRef.current);
        };

        window.addEventListener("pointermove", onMove);
        window.addEventListener("pointerup", onUp);
        window.addEventListener("pointercancel", onCancel);
        window.addEventListener("blur", onBlur);
        return () => {
            window.removeEventListener("pointermove", onMove);
            window.removeEventListener("pointerup", onUp);
            window.removeEventListener("pointercancel", onCancel);
            window.removeEventListener("blur", onBlur);
            const up = upDragRef.current;
            const down = downDragRef.current;
            upDragRef.current = null;
            downDragRef.current = null;
            if (up) releaseDragCapture(up.captureEl, up.pid);
            if (down) releaseDragCapture(down.captureEl, down.pid);
            document.body.style.userSelect = "";
            // A dependency change (or unmount) mid-drag must not leave
            // the curtain stuck at drag progress with is-dragging set.
            // Settle to the latest open state, not this effect's
            // closure: when the dependency change is the open state
            // flipping under the drag, the layout effect has already
            // settled to the new state and this passive cleanup runs
            // after it — settling to the old state would stick the
            // curtain raised over a closed, inert timeline.
            const moved = Boolean(up?.moved || down?.moved);
            // Same trailing-click rule as cancelCurtainDrags: a
            // moved drag torn down by a dependency change (the
            // open state flipping under it) still has its press's
            // click to come, and it must not toggle the control
            // the teardown just settled away from.
            if (moved) suppressNextClick();
            const target = curtainDragTeardownTarget({
                moved,
                latestOpen: isOpenRef.current,
            });
            if (target !== null) {
                setCurtainDragging(false);
                settleCurtain(target, true);
            }
        };
    }, [
        initialLoaded,
        isOpen,
        recordsExist,
        curtainAnimating,
        settleCurtain,
        setCurtainProgress,
        clearAnimTimer,
        suppressNextClick,
        releaseDragCapture,
        cancelCurtainDrags,
        invalidatePendingReveal,
    ]);

    useEffect(() => {
        if (!initialLoaded) return;
        const prevOpen = prevOpenRef.current;
        prevOpenRef.current = isOpen;
        const target = pendingFocusRef.current;
        pendingFocusRef.current = null;
        let resolved: "trail" | "lift" | "core" | null = target;
        const active = document.activeElement as HTMLElement | null;
        if (!resolved && prevOpen === true && !isOpen) {
            if (
                !active ||
                active === document.body ||
                trailRef.current?.contains(active)
            ) {
                resolved = liftRef.current ? "lift" : "core";
            }
        }
        if (!resolved && prevOpen === false && isOpen) {
            if (active && curtainRef.current?.contains(active)) {
                resolved = "trail";
            }
        }
        if (!resolved) return;
        const id = window.setTimeout(() => {
            if (resolved === "trail") {
                trailRef.current?.focus({ preventScroll: true });
            } else if (resolved === "lift") {
                (liftRef.current ?? dialCoreRef.current)?.focus({
                    preventScroll: true,
                });
            } else {
                dialCoreRef.current?.focus({ preventScroll: true });
            }
        }, 0);
        return () => window.clearTimeout(id);
    }, [initialLoaded, isOpen, recordsExist]);

    // Latest refresh wins, like refreshSyncs below: the 5s poll,
    // the initial load, and a notification click overlap, and an
    // older config snapshot landing last must not flip the
    // sync-configured state (or clear/re-toast the error dedupe)
    // back over the newer read.
    const configSeqRef = useRef(createLatestRequestGuard());
    const refreshConfig = useCallback(async () => {
        const seq = configSeqRef.current.next();
        try {
            const cfg = await invoke<SyncConfigFlags>("get_config");
            if (!configSeqRef.current.isCurrent(seq)) return;
            lastConfigErrorRef.current = null;
            // Local deviation from upstream: the DTO reports enable_host
            // verbatim, so an empty host means Bangumi sync is unconfigured
            // (only a real "." is the all-servers wildcard) even when a
            // token is present.
            const bangumiReady =
                Boolean(cfg.bangumi_enabled) &&
                Boolean(cfg.bangumi_enable_host?.trim()) &&
                Boolean(cfg.bangumi_access_token?.trim());
            const traktReady =
                Boolean(cfg.trakt_enabled) &&
                Boolean(cfg.trakt_token_present) &&
                Boolean(cfg.trakt_enable_host?.trim());
            const next = bangumiReady || traktReady;
            setSyncConfigured((prev) => (prev === next ? prev : next));
        } catch (e) {
            if (!configSeqRef.current.isCurrent(seq)) return;
            const msg = String(e);
            if (lastConfigErrorRef.current !== msg) {
                lastConfigErrorRef.current = msg;
                addToast(msg, true);
            }
        }
    }, [addToast]);

    const refreshSyncs = useCallback(
        (
            trigger: "poll" | "jump" = "poll",
        ): Promise<"ok" | "empty" | "error" | "stale" | "epoch-stale"> => {
            // Upstream coalescing, narrowed to poll/focus triggers:
            // concurrent poll-chain triggers share the in-flight
            // read instead of firing duplicates. A notification
            // jump always starts a fresh read (it must see the
            // just-written record, not a poll snapshot taken before
            // it), and a poll landing while a jump read is held
            // must supersede it so the jump can wait out the newer
            // result and the reveal TTL can settle — so neither
            // side coalesces into a jump-triggered refresh.
            if (trigger === "poll" && syncsLatestCoalescableRef.current) {
                const inFlight = syncsLatestRefreshRef.current;
                if (inFlight) return inFlight;
            }
            const epoch = syncsEpochRef.current;
            const seq = syncsSeqRef.current.next();
            const promise = (async (): Promise<
                "ok" | "empty" | "error" | "stale" | "epoch-stale"
            > => {
                try {
                    // Local deviation from upstream: JSONL history capped at
                    // the 20 most recent records — one unpaginated read, no
                    // page/total/today aggregate from the backend. Latest
                    // refresh wins: overlapping refreshes (5s poll, manual,
                    // notification click) resolve out of order, and an older
                    // response landing last must not overwrite the newer list
                    // (or report its stale existence to the jump settlement).
                    const records = await invoke<SyncRecord[]>("get_recent_syncs");
                    // Epoch moved: history was cleared under this refresh.
                    // Distinct from seq supersession — there is no newer
                    // refresh whose result the caller could wait for, and
                    // the pre-clear snapshot must not be applied.
                    if (epoch !== syncsEpochRef.current) return "epoch-stale";
                    if (!syncsSeqRef.current.isCurrent(seq)) return "stale";
                    setTodayCutoff(startOfTodayMs());
                    // Synchronous mirror: settlements racing this refresh must
                    // not read a pre-render recordsExist.
                    recordsExistRef.current = records.length > 0;
                    if (records.length === 0) {
                        // Nothing to reveal: a transient notification override
                        // must not linger and fire on a later first record. A
                        // pending reveal is only expired here, not dropped —
                        // its own refresh may still find the just-synced record.
                        setCurtainTransientOpen(false);
                        const pending = pendingRevealRef.current;
                        if (pending) {
                            applyRevealSettlement(
                                settlePendingCurtainReveal({
                                    pending,
                                    generation: pending.generation,
                                    outcome: "empty",
                                    authoritative: false,
                                    now: performance.now(),
                                }),
                            );
                        }
                    } else if (pendingRevealRef.current) {
                        // Any refresh finding records (initial load, poll) may
                        // consume a pending notification reveal promptly.
                        const pending = pendingRevealRef.current;
                        applyRevealSettlement(
                            settlePendingCurtainReveal({
                                pending,
                                generation: pending.generation,
                                outcome: "records",
                                authoritative: false,
                                now: performance.now(),
                            }),
                        );
                    }
                    // 5s polling returns the same list most of the time; skip the
                    // state update entirely so `dayGroups` is not recomputed.
                    const sig = syncRecordsSignature(records);
                    if (sig !== syncsSigRef.current) {
                        syncsSigRef.current = sig;
                        setRecentSyncs(records);
                    }
                    return records.length > 0 ? "ok" : "empty";
                } catch {
                    if (epoch !== syncsEpochRef.current) return "epoch-stale";
                    // A superseded refresh failing must not expire the pending
                    // reveal or clear the transient override the newer
                    // refresh is about to settle.
                    if (!syncsSeqRef.current.isCurrent(seq)) return "stale";
                    const pending = pendingRevealRef.current;
                    if (pending) {
                        applyRevealSettlement(
                            settlePendingCurtainReveal({
                                pending,
                                generation: pending.generation,
                                outcome: "failed",
                                authoritative: false,
                                now: performance.now(),
                            }),
                        );
                    }
                    setCurtainTransientOpen((prev) =>
                        transientOpenAfterRefreshFailure(prev, recordsExistRef.current),
                    );
                    return "error";
                }
            })();
            syncsLatestRefreshRef.current = promise;
            syncsLatestCoalescableRef.current = trigger === "poll";
            void promise.finally(() => {
                if (syncsLatestRefreshRef.current === promise) {
                    syncsLatestCoalescableRef.current = false;
                }
            });
            return promise;
        },
        [applyRevealSettlement],
    );

    // One-shot notification jump: reveal the timeline with the real curtain
    // transition even when Overview was already mounted on the dial with a
    // saved `closed` preference. Waits for a fresh `refreshSyncs()` so newly
    // written records are present before opening; static/reduced motion skips
    // the animation. Consumes the intent only after the transition completes.
    // Local deviation: the reveal is transient (this visit only) and
    // never rewrites the persisted preference; a manual toggle or
    // clearing history while the refresh is in flight invalidates the
    // pending reveal and wins over the jump.
    useEffect(() => {
        if (!initialLoaded) return;
        const jump = pendingTimelineJump;
        if (!jump) return;
        if (jump.seq <= jumpDoneSeqRef.current) return;
        if (jumpRunningRef.current === jump.seq) return;
        jumpRunningRef.current = jump.seq;
        const generation = ++revealGenRef.current;
        pendingRevealRef.current = { generation, issuedAt: performance.now() };
        let cancelled = false;
        let timer: number | null = null;

        const finish = () => {
            if (cancelled) return;
            if (jumpRunningRef.current === jump.seq) jumpRunningRef.current = null;
            jumpDoneSeqRef.current = jump.seq;
            consumeJumpRef.current?.(jump.seq);
        };

        const run = async () => {
            let refreshed = await refreshSyncs("jump");
            // Superseded by a newer refresh (the 5s poll overlapping
            // the click): "stale" is not an authoritative empty/
            // failure — settling on it would consume the jump
            // before the poll reads the just-written record, and
            // the poll finding it afterwards would only update the
            // list without revealing. Wait out the latest refresh
            // (which itself may be superseded in turn) and settle
            // on its outcome; the pending reveal's TTL still
            // applies at settlement below.
            while (refreshed === "stale") {
                if (cancelled) return;
                if (generation !== revealGenRef.current) break;
                const latest = syncsLatestRefreshRef.current;
                if (!latest) break;
                const next = await latest;
                if (next === "stale" && syncsLatestRefreshRef.current === latest) {
                    // Superseded without a successor (seq invalidated
                    // outside a refresh): fall back below.
                    refreshed = next;
                    break;
                }
                refreshed = next;
            }
            if (cancelled) return;
            if (refreshed === "epoch-stale") {
                // History was cleared under the jump's refresh; the
                // clear wins and the pre-clear snapshot must not
                // reopen the timeline.
                finish();
                return;
            }
            if (generation !== revealGenRef.current) {
                // Manual toggle / history clear superseded this jump
                // while its refresh was in flight; consume the intent
                // without reopening over the user's action.
                finish();
                return;
            }
            // Errors and epoch races are not proof of an empty history: fall
            // back to the already loaded records so a notification click can
            // never close an open timeline or drop its jump on a transient IPC
            // failure. Only a confirmed empty refresh keeps the dial.
            const hasRecords =
                refreshed === "ok"
                    ? true
                    : refreshed === "empty"
                      ? false
                      : recordsExistRef.current;
            // Authoritative settlement: only this jump's own refresh
            // may drop the reveal on empty/failure or expire it past
            // its TTL. A concurrent poll may already have consumed
            // it (pending null, transient already open).
            const pending = pendingRevealRef.current;
            if (pending) {
                const settled = settlePendingCurtainReveal({
                    pending,
                    generation,
                    outcome: hasRecords
                        ? "records"
                        : refreshed === "empty"
                          ? "empty"
                          : "failed",
                    authoritative: true,
                    now: performance.now(),
                });
                applyRevealSettlement(settled);
                if (settled.transientOpen === false) {
                    settleCurtain(0, false);
                    finish();
                    return;
                }
            }
            if (!hasRecords) {
                setCurtainTransientOpen(false);
                settleCurtain(0, false);
                finish();
                return;
            }
            const wasOpen = isOpenRef.current && progressRef.current > 0.999;
            const animated = !wasOpen && !staticMotion && !prefersReducedMotion();
            firstCurtainApplyRef.current = false;
            setCurtainTransientOpen(true);
            if (wasOpen) {
                settleCurtain(1, false);
                scrollTrailToTop();
                finish();
                return;
            }
            settleCurtain(1, animated);
            window.setTimeout(scrollTrailToTop, 0);
            if (animated) {
                timer = window.setTimeout(() => {
                    timer = null;
                    jumpTimerRef.current = null;
                    finish();
                }, 460);
                jumpTimerRef.current = timer;
            } else {
                finish();
            }
        };
        void run();
        return () => {
            cancelled = true;
            if (timer !== null) window.clearTimeout(timer);
            if (jumpTimerRef.current === timer) jumpTimerRef.current = null;
            if (jumpRunningRef.current === jump.seq) jumpRunningRef.current = null;
        };
    }, [
        initialLoaded,
        pendingTimelineJump,
        refreshSyncs,
        settleCurtain,
        scrollTrailToTop,
        staticMotion,
        applyRevealSettlement,
    ]);

    // The 5s recent-syncs contract stays alive while merely unfocused; only a
    // minimized/hidden window suspends it, and becoming visible or focused
    // again refreshes one round immediately (this effect also owns the initial
    // load, so there is never more than one in-flight refresh chain).
    useEffect(() => {
        if (pollsSuspended) return;
        const init = setTimeout(() => {
            void Promise.all([refreshConfig(), refreshSyncs()]).finally(() =>
                setInitialLoaded(true),
            );
        }, 0);
        // Local deviation from upstream: also refresh the sync-configured
        // flags on the same 5s poll (one extra local get_config invoke, no
        // server request) so toggling sync config updates the empty state
        // without waiting for a remount or visibility change.
        const iv = setInterval(() => {
            void refreshSyncs();
            void refreshConfig();
        }, 5000);
        return () => {
            clearTimeout(init);
            clearInterval(iv);
        };
    }, [pollsSuspended, refreshConfig, refreshSyncs]);

    // Regaining focus (e.g. alt-tab back to a visible window) refreshes one
    // round immediately without restarting the 5 s poll chain; in-flight
    // triggers coalesce in `refreshSyncs`.
    const prevFocusedRef = useRef(focused);
    useEffect(() => {
        const wasFocused = prevFocusedRef.current;
        prevFocusedRef.current = focused;
        if (focused && !wasFocused && !pollsSuspended) {
            void refreshSyncs();
        }
    }, [focused, pollsSuspended, refreshSyncs]);

    const resetConfirmClearSyncs = useCallback(() => {
        window.clearTimeout(confirmClearTimerRef.current);
        confirmClearTimerRef.current = undefined;
        setConfirmClearSyncs(false);
    }, []);
    useEffect(() => {
        return () => {
            window.clearTimeout(confirmClearTimerRef.current);
        };
    }, []);

    const handleClearSyncs = useCallback(async () => {
        syncsEpochRef.current += 1;
        syncsSeqRef.current.invalidate();
        // Initiating the clear cancels any pending notification
        // reveal deterministically, not only on success: the
        // jump's refresh is about to land epoch-stale and consume
        // its intent, and a reveal left behind would be consumed
        // by the next poll finding records (e.g. after this clear
        // fails), opening the curtain late over the user's clear.
        invalidatePendingReveal();
        try {
            await invoke("clear_recent_syncs");
            syncsEpochRef.current += 1;
            syncsSigRef.current = "";
            recordsExistRef.current = false;
            invalidatePendingReveal();
            setCurtainTransientOpen(false);
            setRecentSyncs([]);
            setTodayCutoff(startOfTodayMs());
            resetConfirmClearSyncs();
        } catch (e) {
            addToast(`${t("ov_recent_sync_clear_failed")}: ${String(e)}`, true);
        }
    }, [addToast, resetConfirmClearSyncs, t, invalidatePendingReveal]);

    const handleClearSyncsClick = useCallback(() => {
        if (!confirmClearSyncs) {
            setConfirmClearSyncs(true);
            window.clearTimeout(confirmClearTimerRef.current);
            confirmClearTimerRef.current = window.setTimeout(() => {
                confirmClearTimerRef.current = undefined;
                setConfirmClearSyncs(false);
            }, 3000);
            return;
        }
        resetConfirmClearSyncs();
        void handleClearSyncs();
    }, [confirmClearSyncs, handleClearSyncs, resetConfirmClearSyncs]);

    // Local deviation from upstream: only open https:// sync URLs (see
    // isOpenableSyncUrl); refuse anything else instead of handing it to
    // the OS opener.
    const handleOpenUrl = useCallback(
        async (url: string) => {
            if (!isOpenableSyncUrl(url)) {
                addToast(t("toast_open_failed"), true);
                return;
            }
            try {
                await openUrl(url);
            } catch (e) {
                addToast(`${t("toast_open_failed")}: ${String(e)}`, true);
            }
        },
        [addToast, t],
    );

    const handleCopyDiagnostic = useCallback(
        async (recordId: number) => {
            if (copyingId !== null) return;
            setCopyingId(recordId);
            try {
                const md = await invoke<string>("build_sync_diagnostic_markdown", {
                    recordId,
                });
                await navigator.clipboard.writeText(md);
                addToast(t("ov_diag_copied"));
            } catch {
                addToast(t("ov_diag_copy_failed"), true);
            } finally {
                setCopyingId(null);
            }
        },
        [addToast, copyingId, t],
    );

    const visibleRecords = useMemo(
        () => recentSyncs.filter(isTimelineRecord),
        [recentSyncs],
    );

    const dayGroups = useMemo(() => {
        const today = new Date(todayCutoff);
        const yesterday = new Date(todayCutoff - 24 * 60 * 60 * 1000);
        const groups: {
            key: string;
            label: string;
            dateLabel: string;
            relative: boolean;
            records: SyncRecord[];
        }[] = [];
        for (const rec of visibleRecords) {
            const key = dayKey(rec.timestamp_ms);
            const when = new Date(rec.timestamp_ms);
            let last = groups[groups.length - 1];
            if (!last || last.key !== key) {
                const isToday = isSameDay(when, today);
                const isYesterday = isSameDay(when, yesterday);
                const dateLabel = formatDayDate(rec.timestamp_ms, locale);
                const label = isToday
                    ? t("ov_day_today")
                    : isYesterday
                      ? t("ov_day_yesterday")
                      : dateLabel;
                last = {
                    key,
                    label,
                    dateLabel,
                    relative: isToday || isYesterday,
                    records: [],
                };
                groups.push(last);
            }
            last.records.push(rec);
        }
        return groups;
    }, [visibleRecords, todayCutoff, t, locale]);

    const todayRecords = useMemo(() => {
        const today = new Date(todayCutoff);
        return visibleRecords.filter((rec) =>
            isSameDay(new Date(rec.timestamp_ms), today),
        );
    }, [visibleRecords, todayCutoff]);
    // Keep the quiet digest bounded: show the newest ticks and summarize the
    // rest as "+N" so a busy day cannot push the count/failure jump off-row.
    // Local deviation: the JSONL list holds at most 20 records, so today's
    // total is simply today's visible records (no backend day aggregate).
    const digestTodayTotal = todayRecords.length;
    const todayTickRecords = todayRecords.slice(0, MAX_TODAY_TICKS);
    const hiddenTodayTicks = Math.max(0, digestTodayTotal - todayTickRecords.length);

    const todayFailures = useMemo(
        () => todayRecords.filter(recordHasFailure),
        [todayRecords],
    );

    const handleTodayTickClick = useCallback(
        (rec: SyncRecord) => {
            // Failed ticks cycle through today's failed rows (same cycle state
            // as the day-header failure segment); other ticks jump to the row.
            if (todayFailures.some((item) => item.id === rec.id)) {
                jumpToDayFailure(dayKey(Date.now()), todayFailures);
                return;
            }
            jumpToRecord(rec.id);
        },
        [jumpToDayFailure, jumpToRecord, todayFailures],
    );

    if (!initialLoaded) {
        return <div className="ov-stage" aria-hidden="true" />;
    }

    // ── Home curtain facade (D1 precision dial) ───────────────────────────────
    const title = !status.running
        ? t("ov_empty_stopped_title")
        : recordsExist
          ? t("ov_empty_ready_title")
          : syncConfigured
            ? t("ov_empty_waiting_title")
            : t("ov_empty_ready_title");
    const sub = !status.running
        ? t("ov_empty_stopped_sub")
        : recordsExist
          ? t("ov_home_facade_records_sub")
          : syncConfigured
            ? t("ov_empty_waiting_sub")
            : t("ov_empty_ready_sub");
    const dialTip = status.running ? t("ov_dial_stop_tip") : t("ov_dial_start_tip");
    const stageClass = `ov-stage${isOpen ? " is-open" : " is-closed"}${
        curtainDragging ? " is-dragging" : ""
    }${curtainAnimating ? " is-animating" : ""}${showPull ? " show-pull" : ""}`;

    const dialSpinning =
        status.running && !isOpen && documentVisible && !staticMotion && !dialPaused;
    const dialHeroClass = [
        "dial-hero",
        status.running ? "" : "is-stopped",
        status.running && !dialSpinning ? "is-paused" : "",
        dialSpinning ? "is-spinning" : "",
    ]
        .filter(Boolean)
        .join(" ");

    const dialFacade = (
        <div className="empty-state view-enter">
            <div className={dialHeroClass}>
                {/* Split into independent layers so each spinning ring composites on its own. */}
                <svg
                    className="dial-layer dial-ring-outer dial-spin-ccw"
                    viewBox="0 0 248 248"
                    aria-hidden="true"
                >
                    <circle
                        cx="124"
                        cy="124"
                        r="115"
                        fill="none"
                        stroke="var(--dial-wire)"
                        strokeWidth="1"
                        strokeDasharray="1.8 5.2"
                    />
                </svg>
                <svg
                    className="dial-layer dial-ring-mid dial-spin-cw"
                    viewBox="0 0 248 248"
                    aria-hidden="true"
                >
                    <defs>
                        <linearGradient id="kiseki-dial-grad" x1="0" y1="0" x2="1" y2="1">
                            <stop offset="0%" stopColor="#67BFA4" stopOpacity="0.82" />
                            <stop offset="45%" stopColor="#9880D6" stopOpacity="0.76" />
                            <stop offset="80%" stopColor="#E2B4BC" stopOpacity="0.68" />
                            <stop offset="100%" stopColor="#67BFA4" stopOpacity="0.82" />
                        </linearGradient>
                    </defs>
                    <circle
                        cx="124"
                        cy="124"
                        r="90"
                        fill="none"
                        stroke="url(#kiseki-dial-grad)"
                        strokeWidth="1.35"
                    />
                    <circle cx="124" cy="34" r="5.5" fill="#67BFA4" opacity="0.24" />
                    <circle cx="124" cy="34" r="2.6" fill="#B3F0DD" />
                    <circle cx="201.94" cy="169" r="5.5" fill="#9880D6" opacity="0.24" />
                    <circle cx="201.94" cy="169" r="2.6" fill="#D5C8F7" />
                    <circle cx="46.06" cy="169" r="5.5" fill="#E8B2BC" opacity="0.24" />
                    <circle cx="46.06" cy="169" r="2.6" fill="#FCE7E9" />
                </svg>
                <svg
                    className="dial-layer dial-core-bg"
                    viewBox="0 0 248 248"
                    aria-hidden="true"
                >
                    <circle
                        cx="124"
                        cy="124"
                        r="67"
                        fill="var(--dial-core)"
                        stroke="var(--line)"
                        strokeWidth="1"
                    />
                </svg>
                <span className="tip-wrap dial-core-wrap" data-tip={dialTip}>
                    <button
                        ref={dialCoreRef}
                        type="button"
                        className="dial-core-content"
                        aria-label={dialTip}
                        disabled={serviceBusy}
                        onClick={() => void onToggleService?.()}
                    >
                        <span className="dial-kicker">
                            {status.running ? "LISTEN" : "OFFLINE"}
                        </span>
                        <span className="dial-port-lg">127.0.0.1</span>
                        <span className="dial-prism-line" aria-hidden="true" />
                        <span className="dial-port-sub">:{status.port}</span>
                    </button>
                </span>
            </div>

            <div className="empty-title">{title}</div>
            <div className="empty-sub">{sub}</div>
            <ServiceUptimeStrip
                visible={!pollsSuspended && !staticMotion && !isOpen && status.running}
                stopped={!status.running}
            />
            <div className="empty-action-slot">
                {status.running && todayRecords.length > 0 ? (
                    <div className="digest-row">
                        <span className="digest-label">{t("ov_today_digest")}</span>
                        <span className="tick-track">
                            {todayTickRecords.map((rec) => {
                                const tone = recordTone(rec);
                                const baseTitle = rec.series_title?.trim() || rec.title;
                                const ep = recordEpisodeLabel(
                                    rec,
                                    t("ov_recent_sync_movie"),
                                );
                                const clock = formatClock(rec.timestamp_ms);
                                const failed = tone === "err";
                                const tickTip = [
                                    clock,
                                    [baseTitle, ep].filter(Boolean).join(" · "),
                                    failed ? t("ov_today_tick_failed") : "",
                                ]
                                    .filter(Boolean)
                                    .join("\n");
                                const tickAria = [
                                    clock,
                                    baseTitle,
                                    ep,
                                    failed ? t("ov_today_tick_failed") : "",
                                ]
                                    .filter(Boolean)
                                    .join(" · ");
                                return (
                                    <button
                                        key={rec.id}
                                        type="button"
                                        className={`dtick ${tone}`}
                                        data-tip={tickTip}
                                        aria-label={tickAria}
                                        onClick={() => handleTodayTickClick(rec)}
                                    >
                                        <span className="tick-bar" aria-hidden="true" />
                                    </button>
                                );
                            })}
                        </span>
                        {hiddenTodayTicks > 0 && (
                            <span className="tick-more" aria-hidden="true">
                                +{hiddenTodayTicks}
                            </span>
                        )}
                        <span className="digest-count">
                            {t("ov_day_count", { count: digestTodayTotal })}
                        </span>
                        {todayFailures.length > 0 && (
                            <button
                                type="button"
                                className="digest-fail-btn"
                                data-tip={t("ov_day_fail_jump_tip")}
                                onClick={() =>
                                    jumpToDayFailure(dayKey(Date.now()), todayFailures)
                                }
                            >
                                <span className="day-fail-diamond" aria-hidden="true" />
                                <span>
                                    {t("ov_day_fail_count", {
                                        count: todayFailures.length,
                                    })}
                                </span>
                            </button>
                        )}
                    </div>
                ) : status.running && !recordsExist && !syncConfigured ? (
                    <button
                        type="button"
                        className="btn-text empty-cta-btn"
                        onClick={onOpenSync}
                    >
                        {t("ov_empty_ready_cta")}
                    </button>
                ) : null}
            </div>
            {recordsExist && (
                <button
                    ref={liftRef}
                    type="button"
                    className="curtain-lift"
                    onClick={handleLiftClick}
                >
                    <span className="curtain-lift-grip" aria-hidden="true" />
                    <span className="curtain-lift-row">
                        <svg viewBox="0 0 12 12" fill="none" aria-hidden="true">
                            <path
                                d="M3 7.5L6 4.5L9 7.5"
                                stroke="currentColor"
                                strokeWidth="1.4"
                                strokeLinecap="round"
                                strokeLinejoin="round"
                            />
                        </svg>
                        <span>{t("ov_home_timeline_lift")}</span>
                    </span>
                </button>
            )}
        </div>
    );

    return (
        <div
            ref={stageRef}
            className={stageClass}
            data-records={recordsExist ? "true" : "false"}
            onPointerMove={handleStagePointerMove}
            onPointerLeave={handleStagePointerLeave}
            onClickCapture={handleStageClickCapture}
            onFocusCapture={handleStageFocusCapture}
        >
            <section
                ref={trailRef}
                className="ov-trail"
                tabIndex={-1}
                aria-label="Timeline"
                aria-hidden={!isOpen}
                inert={!isOpen}
            >
                <div className="canvas">
                    <div className="view-enter">
                        {dayGroups.map((group, groupIdx) => {
                            const groupFailures = group.records.filter(recordHasFailure);
                            return (
                                <div className="day-block" key={group.key}>
                                    <div className="day-head">
                                        <div className="day-heading">
                                            <span className="day-tag">{group.label}</span>
                                            <span className="day-date">
                                                {group.relative
                                                    ? t("ov_day_meta", {
                                                          date: group.dateLabel,
                                                          count: group.records.length,
                                                      })
                                                    : t("ov_day_count", {
                                                          count: group.records.length,
                                                      })}
                                                {groupFailures.length > 0 && (
                                                    <button
                                                        type="button"
                                                        className="day-fail-btn"
                                                        data-tip={t(
                                                            "ov_day_fail_jump_tip",
                                                        )}
                                                        onClick={() =>
                                                            jumpToDayFailure(
                                                                group.key,
                                                                groupFailures,
                                                            )
                                                        }
                                                    >
                                                        <span
                                                            className="day-fail-diamond"
                                                            aria-hidden="true"
                                                        />
                                                        <span>
                                                            {t("ov_day_fail_count", {
                                                                count: groupFailures.length,
                                                            })}
                                                        </span>
                                                    </button>
                                                )}
                                            </span>
                                        </div>
                                        {groupIdx === 0 && (
                                            <span
                                                style={{
                                                    display: "inline-flex",
                                                    gap: 14,
                                                    alignItems: "baseline",
                                                }}
                                            >
                                                {onOpenSyncNotify && (
                                                    <button
                                                        type="button"
                                                        className="btn-text dim"
                                                        onClick={onOpenSyncNotify}
                                                    >
                                                        {t("sys_sync_notify_mode")}
                                                    </button>
                                                )}
                                                <button
                                                    type="button"
                                                    className={`btn-text dim tl-clear-btn${
                                                        confirmClearSyncs
                                                            ? " btn-danger"
                                                            : ""
                                                    }`}
                                                    onClick={handleClearSyncsClick}
                                                    onBlur={() => {
                                                        if (confirmClearSyncs) {
                                                            resetConfirmClearSyncs();
                                                        }
                                                    }}
                                                >
                                                    {confirmClearSyncs
                                                        ? t("logs_clear_confirm")
                                                        : t("ov_recent_sync_clear")}
                                                </button>
                                            </span>
                                        )}
                                    </div>

                                    <div className="day-rows">
                                        <DayRail
                                            expandedKey={group.records
                                                .map((rec) =>
                                                    expanded[rec.id] === true ? "1" : "0",
                                                )
                                                .join("")}
                                            staticMotion={staticMotion}
                                            active={isOpen || curtainDragging}
                                        />
                                        {group.records.map((rec) => {
                                            const tone = recordTone(rec);
                                            const isLocalOnly = tone === "local";
                                            const hasFail = tone === "err";
                                            const allAlready = tone === "muted";
                                            const nodeClass = tone === "ok" ? "" : tone;
                                            const rowToneClass = isLocalOnly
                                                ? "is-local"
                                                : hasFail
                                                  ? "is-err"
                                                  : allAlready
                                                    ? "is-muted"
                                                    : "is-ok";
                                            const actionable = rec.results.filter(
                                                (r) => r.outcome.kind !== "no_op",
                                            );

                                            const baseTitle =
                                                rec.series_title?.trim() || rec.title;
                                            const clock = formatClock(rec.timestamp_ms);
                                            const watchedToken = rec.is_movie
                                                ? t("ov_recent_sync_movie")
                                                : displayEpisodeToken(
                                                      rec.watched_summary?.trim() || "",
                                                      t,
                                                  );
                                            const epChip = rec.is_movie
                                                ? watchedToken
                                                : rec.season_label && watchedToken
                                                  ? `${rec.season_label} ${watchedToken}`
                                                  : rec.season_label || watchedToken;

                                            const webUrl =
                                                rec.playback?.web_url?.trim() || null;
                                            // Local deviation: https-only, matching
                                            // handleOpenUrl's isOpenableSyncUrl guard.
                                            const hasLink =
                                                webUrl !== null &&
                                                isOpenableSyncUrl(webUrl);
                                            const srvName = rec.playback
                                                ? serverDisplayName(rec.playback.server)
                                                : "";
                                            const tipPrimary = [
                                                baseTitle,
                                                epChip,
                                                clock,
                                                srvName,
                                            ]
                                                .filter(Boolean)
                                                .join(" · ");
                                            const jumpAriaLabel = hasLink
                                                ? `${tipPrimary} · ${t(
                                                      "ov_node_open_tip",
                                                      { server: srvName },
                                                  )}`
                                                : undefined;

                                            // Pick the primary watched Bangumi item for the main row;
                                            // remaining Bangumi items + all backfilled items go to the
                                            // R1 expandable drawer.
                                            const bgmActionable = actionable.filter(
                                                (r) => r.platform === "bangumi",
                                            );
                                            const primaryBgmIdx =
                                                pickPrimaryBangumiIndex(bgmActionable);
                                            const primaryBgm =
                                                bgmActionable[primaryBgmIdx] ?? null;
                                            const extraBgm = bgmActionable.filter(
                                                (_, idx) => idx !== primaryBgmIdx,
                                            );
                                            const inline = actionable.filter(
                                                (r) =>
                                                    r.platform !== "bangumi" ||
                                                    r === primaryBgm,
                                            );

                                            // Build R1 drawer entries (every backfilled platform entry +
                                            // every extra Bangumi subject, preserving full error states).
                                            const drawerEntries: DrawerEntry[] = [];
                                            const addResultToDrawer = (
                                                r: SyncPlatformResult,
                                                key: string,
                                                isExtra: boolean,
                                            ) => {
                                                const o = r.outcome;
                                                if (o.kind === "no_op") return;
                                                const pill = syncPillAction(
                                                    r.platform,
                                                    o,
                                                );
                                                if (o.kind === "failed") {
                                                    if (!isExtra) return;
                                                    const loc = localizeSyncReason(
                                                        o.reason,
                                                        locale,
                                                    );
                                                    const resolved = resolvePlatformTitle(
                                                        baseTitle,
                                                        o.target_title,
                                                        r.platform,
                                                        rec.season_label,
                                                    );
                                                    drawerEntries.push({
                                                        key,
                                                        platform: r.platform,
                                                        name: resolved.name,
                                                        dupe: resolved.dupe,
                                                        eps: "",
                                                        kind: "failed",
                                                        badge: pill.hasMapping
                                                            ? t("ov_unmatched_short")
                                                            : shortErrorBadge(loc),
                                                        tip: loc,
                                                        pill,
                                                    });
                                                    return;
                                                }
                                                if (o.kind === "already_watched") {
                                                    if (!isExtra) return;
                                                    const resolved = resolvePlatformTitle(
                                                        baseTitle,
                                                        o.target_title,
                                                        r.platform,
                                                        rec.season_label,
                                                    );
                                                    drawerEntries.push({
                                                        key,
                                                        platform: r.platform,
                                                        name: resolved.name,
                                                        dupe: resolved.dupe,
                                                        eps: rec.is_movie
                                                            ? ""
                                                            : o.episodes_summary ||
                                                              t("ov_recent_sync_already"),
                                                        kind: "ok",
                                                        pill,
                                                    });
                                                    return;
                                                }
                                                const hasBf =
                                                    o.backfill_count > 0 ||
                                                    Boolean(o.backfill_summary?.trim());
                                                if (!isExtra && !hasBf) return;
                                                const rawBf =
                                                    o.backfill_summary?.trim() ?? "";
                                                const range =
                                                    r.platform === "trakt"
                                                        ? withSeasonPrefix(
                                                              rawBf,
                                                              rec.season_label,
                                                          )
                                                        : rawBf;
                                                const epsText = rec.is_movie
                                                    ? ""
                                                    : range
                                                      ? t("ov_recent_sync_backfill_eps", {
                                                            range,
                                                        })
                                                      : o.backfill_count > 0
                                                        ? t("ov_recent_sync_plus_eps", {
                                                              count: String(
                                                                  o.backfill_count,
                                                              ),
                                                          })
                                                        : o.episodes_summary || "";
                                                const resolved = resolvePlatformTitle(
                                                    baseTitle,
                                                    o.target_title,
                                                    r.platform,
                                                    rec.season_label,
                                                );
                                                const locReason =
                                                    o.kind === "partial"
                                                        ? localizeSyncReason(
                                                              o.reason,
                                                              locale,
                                                          )
                                                        : undefined;
                                                drawerEntries.push({
                                                    key,
                                                    platform: r.platform,
                                                    name: resolved.name,
                                                    dupe: resolved.dupe,
                                                    eps: epsText,
                                                    kind:
                                                        o.kind === "partial"
                                                            ? "partial"
                                                            : "ok",
                                                    badge:
                                                        o.kind === "partial"
                                                            ? t("ov_recent_sync_partial")
                                                            : undefined,
                                                    tip: locReason,
                                                    pill,
                                                });
                                            };

                                            if (primaryBgm) {
                                                addResultToDrawer(
                                                    primaryBgm,
                                                    `${rec.id}-bf-bgm-main`,
                                                    false,
                                                );
                                            }
                                            extraBgm.forEach((r, idx) =>
                                                addResultToDrawer(
                                                    r,
                                                    `${rec.id}-bf-bgm-${idx}`,
                                                    true,
                                                ),
                                            );
                                            actionable
                                                .filter((r) => r.platform === "trakt")
                                                .forEach((r, idx) =>
                                                    addResultToDrawer(
                                                        r,
                                                        `${rec.id}-bf-trakt-${idx}`,
                                                        false,
                                                    ),
                                                );

                                            const showBackfillPill =
                                                !isLocalOnly &&
                                                (rec.backfill_count > 0 ||
                                                    extraBgm.length > 0);
                                            const drawerHasIssue = drawerEntries.some(
                                                (e) =>
                                                    e.kind === "partial" ||
                                                    e.kind === "failed",
                                            );
                                            const backfillLabel =
                                                rec.backfill_count > 0
                                                    ? t("ov_recent_sync_plus_eps", {
                                                          count: String(
                                                              rec.backfill_count,
                                                          ),
                                                      })
                                                    : t("ov_recent_sync_extra_items", {
                                                          count: String(extraBgm.length),
                                                      });
                                            const backfillHoverRows = drawerEntries.slice(
                                                0,
                                                6,
                                            );
                                            const hiddenBackfillCount =
                                                drawerEntries.length -
                                                backfillHoverRows.length;
                                            const backfillHoverTip =
                                                (backfillHoverRows
                                                    .map((e) =>
                                                        e.eps
                                                            ? `${platformLabel(e.platform)}: ${e.name} ${e.eps}`
                                                            : `${platformLabel(e.platform)}: ${e.name}${
                                                                  e.badge
                                                                      ? ` (${e.badge})`
                                                                      : ""
                                                              }`,
                                                    )
                                                    .join("\n") || backfillLabel) +
                                                (hiddenBackfillCount > 0
                                                    ? `\n… +${hiddenBackfillCount}`
                                                    : "");

                                            const diagEligible =
                                                !isLocalOnly &&
                                                rec.bangumi_diagnostic != null;
                                            const expandedNow = expanded[rec.id] === true;

                                            return (
                                                <div
                                                    className={`tl-row hover-host ${rowToneClass}${
                                                        hasLink ? " has-link" : ""
                                                    }${isLocalOnly ? " is-local-only" : ""}${
                                                        flashId === rec.id
                                                            ? " is-flash"
                                                            : ""
                                                    }`}
                                                    key={rec.id}
                                                    data-record-id={rec.id}
                                                >
                                                    <div className="tl-time">{clock}</div>
                                                    <div className="tl-axis">
                                                        {hasLink ? (
                                                            <button
                                                                type="button"
                                                                className="tl-node-btn"
                                                                data-tip={tipPrimary}
                                                                aria-label={jumpAriaLabel}
                                                                onClick={() =>
                                                                    void handleOpenUrl(
                                                                        webUrl,
                                                                    )
                                                                }
                                                            >
                                                                <span
                                                                    className={`t-node ${nodeClass}`}
                                                                />
                                                            </button>
                                                        ) : (
                                                            <span
                                                                className="tl-node-wrap"
                                                                tabIndex={0}
                                                                role="img"
                                                                aria-label={tipPrimary}
                                                                data-tip={tipPrimary}
                                                            >
                                                                <span
                                                                    className={`t-node ${nodeClass}`}
                                                                />
                                                            </span>
                                                        )}
                                                    </div>
                                                    <div className="tl-main">
                                                        <div className="tl-top">
                                                            <div className="tl-title-wrap">
                                                                <span className="tl-title">
                                                                    {baseTitle}
                                                                </span>
                                                                {epChip &&
                                                                showBackfillPill ? (
                                                                    <span className="ep-compound">
                                                                        <span className="ep-c-left">
                                                                            {epChip}
                                                                        </span>
                                                                        <button
                                                                            type="button"
                                                                            className={`ep-c-right${expandedNow ? " open" : ""}`}
                                                                            data-tip={
                                                                                backfillHoverTip ||
                                                                                backfillLabel
                                                                            }
                                                                            aria-expanded={
                                                                                expandedNow
                                                                            }
                                                                            onClick={() =>
                                                                                setExpanded(
                                                                                    (
                                                                                        prev,
                                                                                    ) => ({
                                                                                        ...prev,
                                                                                        [rec.id]:
                                                                                            !prev[
                                                                                                rec
                                                                                                    .id
                                                                                            ],
                                                                                    }),
                                                                                )
                                                                            }
                                                                        >
                                                                            {drawerHasIssue && (
                                                                                <span
                                                                                    className="bf-err-dot"
                                                                                    aria-hidden="true"
                                                                                />
                                                                            )}
                                                                            <span>
                                                                                {
                                                                                    backfillLabel
                                                                                }
                                                                            </span>
                                                                            {drawerEntries.length >
                                                                                0 && (
                                                                                <ChevronGlyph />
                                                                            )}
                                                                        </button>
                                                                    </span>
                                                                ) : (
                                                                    <>
                                                                        {epChip && (
                                                                            <span className="ep-chip">
                                                                                {epChip}
                                                                            </span>
                                                                        )}
                                                                        {showBackfillPill && (
                                                                            <button
                                                                                type="button"
                                                                                className={`bf-standalone-btn${expandedNow ? " open" : ""}`}
                                                                                data-tip={
                                                                                    backfillHoverTip ||
                                                                                    backfillLabel
                                                                                }
                                                                                aria-expanded={
                                                                                    expandedNow
                                                                                }
                                                                                onClick={() =>
                                                                                    setExpanded(
                                                                                        (
                                                                                            prev,
                                                                                        ) => ({
                                                                                            ...prev,
                                                                                            [rec.id]:
                                                                                                !prev[
                                                                                                    rec
                                                                                                        .id
                                                                                                ],
                                                                                        }),
                                                                                    )
                                                                                }
                                                                            >
                                                                                {drawerHasIssue && (
                                                                                    <span
                                                                                        className="bf-err-dot"
                                                                                        aria-hidden="true"
                                                                                    />
                                                                                )}
                                                                                <span>
                                                                                    {
                                                                                        backfillLabel
                                                                                    }
                                                                                </span>
                                                                                {drawerEntries.length >
                                                                                    0 && (
                                                                                    <ChevronGlyph />
                                                                                )}
                                                                            </button>
                                                                        )}
                                                                    </>
                                                                )}
                                                            </div>
                                                            {diagEligible && (
                                                                <button
                                                                    type="button"
                                                                    className="btn-text hover-diag"
                                                                    data-tip={
                                                                        copyingId ===
                                                                        rec.id
                                                                            ? t(
                                                                                  "ov_diag_copied",
                                                                              )
                                                                            : t(
                                                                                  "ov_diag_copy_tip",
                                                                              )
                                                                    }
                                                                    onClick={() =>
                                                                        void handleCopyDiagnostic(
                                                                            rec.id,
                                                                        )
                                                                    }
                                                                >
                                                                    <CopyGlyph />
                                                                    {t("ov_diag_copy")}
                                                                </button>
                                                            )}
                                                        </div>

                                                        {!isLocalOnly && (
                                                            <div
                                                                className={`tl-targets${
                                                                    platformColumns ===
                                                                    "equal"
                                                                        ? " is-equal"
                                                                        : ""
                                                                }`}
                                                            >
                                                                {inline.map((r, idx) => {
                                                                    const pLabel =
                                                                        platformLabel(
                                                                            r.platform,
                                                                        );
                                                                    const pIcon =
                                                                        r.platform ===
                                                                        "bangumi" ? (
                                                                            <BangumiIcon
                                                                                size={14}
                                                                                className="plat-icon"
                                                                            />
                                                                        ) : (
                                                                            <TraktIcon
                                                                                size={14}
                                                                                className="plat-icon"
                                                                            />
                                                                        );
                                                                    const key = `${rec.id}-t-${r.platform}-${idx}`;
                                                                    const colClass =
                                                                        r.platform ===
                                                                        "bangumi"
                                                                            ? "tcol-1"
                                                                            : "tcol-2";
                                                                    const o = r.outcome;
                                                                    if (
                                                                        o.kind === "no_op"
                                                                    )
                                                                        return null;

                                                                    // Failed outcome: unmatched integrates search into
                                                                    // Bangumi pill and mapping jump into `未匹配` tag.
                                                                    if (
                                                                        o.kind ===
                                                                        "failed"
                                                                    ) {
                                                                        const localizedReason =
                                                                            localizeSyncReason(
                                                                                o.reason,
                                                                                locale,
                                                                            );
                                                                        // Link/mapping halves come from the unit-tested
                                                                        // helper: only https URLs render as buttons, a
                                                                        // dead subject/search URL falls through to the
                                                                        // other half, and the mapping jump survives
                                                                        // beside a static pill when neither links.
                                                                        const pill =
                                                                            syncPillAction(
                                                                                r.platform,
                                                                                o,
                                                                            );
                                                                        if (
                                                                            pill.hasMapping
                                                                        ) {
                                                                            const pillLinkUrl =
                                                                                pill.linkUrl;
                                                                            const searchTip =
                                                                                pill.linkIsSearch
                                                                                    ? t(
                                                                                          "ov_search_in_bgm",
                                                                                          {
                                                                                              title: baseTitle,
                                                                                          },
                                                                                      )
                                                                                    : undefined;
                                                                            return (
                                                                                <span
                                                                                    key={
                                                                                        key
                                                                                    }
                                                                                    className={`tl-target-item ${colClass}`}
                                                                                >
                                                                                    <span className="unmatched-group">
                                                                                        {pill.linkIsSearch &&
                                                                                        pillLinkUrl ? (
                                                                                            <button
                                                                                                type="button"
                                                                                                className="cap-search-btn"
                                                                                                data-tip={
                                                                                                    searchTip
                                                                                                }
                                                                                                onClick={() =>
                                                                                                    void handleOpenUrl(
                                                                                                        pillLinkUrl,
                                                                                                    )
                                                                                                }
                                                                                            >
                                                                                                {
                                                                                                    pIcon
                                                                                                }
                                                                                                <span>
                                                                                                    {
                                                                                                        pLabel
                                                                                                    }
                                                                                                </span>
                                                                                                <SearchGlyph />
                                                                                            </button>
                                                                                        ) : pillLinkUrl ? (
                                                                                            <button
                                                                                                type="button"
                                                                                                className="cap-search-btn"
                                                                                                data-tip={t(
                                                                                                    "ov_node_open_tip",
                                                                                                    {
                                                                                                        server: pLabel,
                                                                                                    },
                                                                                                )}
                                                                                                onClick={() =>
                                                                                                    void handleOpenUrl(
                                                                                                        pillLinkUrl,
                                                                                                    )
                                                                                                }
                                                                                            >
                                                                                                {
                                                                                                    pIcon
                                                                                                }
                                                                                                <span>
                                                                                                    {
                                                                                                        pLabel
                                                                                                    }
                                                                                                </span>
                                                                                            </button>
                                                                                        ) : (
                                                                                            <span className="mini-cap">
                                                                                                {
                                                                                                    pIcon
                                                                                                }
                                                                                                <span>
                                                                                                    {
                                                                                                        pLabel
                                                                                                    }
                                                                                                </span>
                                                                                            </span>
                                                                                        )}
                                                                                        <button
                                                                                            type="button"
                                                                                            className="warn-btn"
                                                                                            data-tip={t(
                                                                                                "ov_recent_sync_open_mapping_tip",
                                                                                            )}
                                                                                            onClick={() =>
                                                                                                onOpenBangumiMapping(
                                                                                                    pill.mappingHint,
                                                                                                )
                                                                                            }
                                                                                        >
                                                                                            {t(
                                                                                                "ov_unmatched_short",
                                                                                            )}
                                                                                        </button>
                                                                                    </span>
                                                                                </span>
                                                                            );
                                                                        }
                                                                        const linkTarget =
                                                                            pill.linkUrl;
                                                                        return (
                                                                            <span
                                                                                key={key}
                                                                                className={`tl-target-item ${colClass}`}
                                                                            >
                                                                                <span className="unmatched-group">
                                                                                    {linkTarget ? (
                                                                                        <button
                                                                                            type="button"
                                                                                            className="cap-search-btn"
                                                                                            data-tip={t(
                                                                                                "ov_node_open_tip",
                                                                                                {
                                                                                                    server: pLabel,
                                                                                                },
                                                                                            )}
                                                                                            onClick={() =>
                                                                                                void handleOpenUrl(
                                                                                                    linkTarget,
                                                                                                )
                                                                                            }
                                                                                        >
                                                                                            {
                                                                                                pIcon
                                                                                            }
                                                                                            <span>
                                                                                                {
                                                                                                    pLabel
                                                                                                }
                                                                                            </span>
                                                                                        </button>
                                                                                    ) : (
                                                                                        <span className="mini-cap">
                                                                                            {
                                                                                                pIcon
                                                                                            }
                                                                                            <span>
                                                                                                {
                                                                                                    pLabel
                                                                                                }
                                                                                            </span>
                                                                                        </span>
                                                                                    )}
                                                                                    <span
                                                                                        className="bf-badge-err"
                                                                                        data-tip={
                                                                                            localizedReason
                                                                                        }
                                                                                    >
                                                                                        {shortErrorBadge(
                                                                                            localizedReason,
                                                                                        )}
                                                                                    </span>
                                                                                </span>
                                                                            </span>
                                                                        );
                                                                    }

                                                                    const resolvedTitle =
                                                                        resolvePlatformTitle(
                                                                            baseTitle,
                                                                            o.target_title,
                                                                            r.platform,
                                                                            rec.season_label,
                                                                        );
                                                                    const targetName =
                                                                        resolvedTitle.name;
                                                                    const titleDupe =
                                                                        resolvedTitle.dupe;
                                                                    const epToken =
                                                                        rec.is_movie
                                                                            ? ""
                                                                            : r.platform ===
                                                                                "bangumi"
                                                                              ? o.current_summary?.trim() ||
                                                                                ""
                                                                              : formatTraktEpisode(
                                                                                    rec,
                                                                                    o.current_summary ||
                                                                                        "",
                                                                                );
                                                                    const alreadyNote =
                                                                        o.kind ===
                                                                        "already_watched"
                                                                            ? t(
                                                                                  "ov_recent_sync_already",
                                                                              )
                                                                            : "";
                                                                    const partialReason =
                                                                        o.kind ===
                                                                        "partial"
                                                                            ? localizeSyncReason(
                                                                                  o.reason,
                                                                                  locale,
                                                                              )
                                                                            : "";
                                                                    const targetTip = [
                                                                        pLabel,
                                                                        titleDupe
                                                                            ? ""
                                                                            : targetName,
                                                                        epToken,
                                                                        alreadyNote,
                                                                        partialReason,
                                                                    ]
                                                                        .filter(Boolean)
                                                                        .join(" · ");

                                                                    const inner = (
                                                                        <>
                                                                            <span className="mini-cap">
                                                                                {pIcon}
                                                                                <span>
                                                                                    {
                                                                                        pLabel
                                                                                    }
                                                                                </span>
                                                                            </span>
                                                                            <span
                                                                                className={`t2-text${
                                                                                    titleDupe
                                                                                        ? " is-dupe"
                                                                                        : ""
                                                                                }`}
                                                                            >
                                                                                {!titleDupe && (
                                                                                    <>
                                                                                        <span className="t2-name">
                                                                                            {
                                                                                                targetName
                                                                                            }
                                                                                        </span>
                                                                                        {epToken && (
                                                                                            <span className="t2-sep">
                                                                                                ·
                                                                                            </span>
                                                                                        )}
                                                                                    </>
                                                                                )}
                                                                                {epToken && (
                                                                                    <span className="t2-ep">
                                                                                        {
                                                                                            epToken
                                                                                        }
                                                                                    </span>
                                                                                )}
                                                                                {alreadyNote && (
                                                                                    <>
                                                                                        {(epToken ||
                                                                                            !titleDupe) && (
                                                                                            <span className="t2-sep">
                                                                                                ·
                                                                                            </span>
                                                                                        )}
                                                                                        <span className="t2-muted-note">
                                                                                            {
                                                                                                alreadyNote
                                                                                            }
                                                                                        </span>
                                                                                    </>
                                                                                )}
                                                                            </span>
                                                                        </>
                                                                    );

                                                                    const mainLinkUrl =
                                                                        syncPillAction(
                                                                            r.platform,
                                                                            o,
                                                                        ).linkUrl;
                                                                    const mainEl =
                                                                        mainLinkUrl ? (
                                                                            <button
                                                                                type="button"
                                                                                className={`t2-link${
                                                                                    o.kind ===
                                                                                    "already_watched"
                                                                                        ? " muted"
                                                                                        : ""
                                                                                }`}
                                                                                data-tip={
                                                                                    targetTip
                                                                                }
                                                                                onClick={() =>
                                                                                    void handleOpenUrl(
                                                                                        mainLinkUrl,
                                                                                    )
                                                                                }
                                                                            >
                                                                                {inner}
                                                                            </button>
                                                                        ) : (
                                                                            <span
                                                                                className={`t2-link is-static${
                                                                                    o.kind ===
                                                                                    "already_watched"
                                                                                        ? " muted"
                                                                                        : ""
                                                                                }`}
                                                                                data-tip={
                                                                                    targetTip
                                                                                }
                                                                            >
                                                                                {inner}
                                                                            </span>
                                                                        );

                                                                    if (
                                                                        o.kind ===
                                                                        "partial"
                                                                    ) {
                                                                        return (
                                                                            <span
                                                                                key={key}
                                                                                className={`tl-target-item ${colClass}`}
                                                                            >
                                                                                <span className="unmatched-group">
                                                                                    {
                                                                                        mainEl
                                                                                    }
                                                                                    <span
                                                                                        className="bf-badge-warn"
                                                                                        data-tip={
                                                                                            partialReason
                                                                                        }
                                                                                    >
                                                                                        {t(
                                                                                            "ov_recent_sync_partial",
                                                                                        )}
                                                                                    </span>
                                                                                </span>
                                                                            </span>
                                                                        );
                                                                    }
                                                                    return (
                                                                        <span
                                                                            key={key}
                                                                            className={`tl-target-item ${colClass}`}
                                                                        >
                                                                            {mainEl}
                                                                        </span>
                                                                    );
                                                                })}
                                                            </div>
                                                        )}

                                                        {!isLocalOnly &&
                                                            drawerEntries.length > 0 && (
                                                                <div
                                                                    className={`bf-collapse${
                                                                        expandedNow
                                                                            ? " open"
                                                                            : ""
                                                                    }`}
                                                                    aria-hidden={
                                                                        !expandedNow
                                                                    }
                                                                    inert={!expandedNow}
                                                                >
                                                                    <div className="bf-collapse-inner">
                                                                        <div className="bf-drawer">
                                                                            {drawerEntries.map(
                                                                                (
                                                                                    entry,
                                                                                ) => {
                                                                                    const smIcon =
                                                                                        entry.platform ===
                                                                                        "bangumi" ? (
                                                                                            <BangumiIcon
                                                                                                size={
                                                                                                    13
                                                                                                }
                                                                                                className="plat-icon-sm"
                                                                                            />
                                                                                        ) : (
                                                                                            <TraktIcon
                                                                                                size={
                                                                                                    13
                                                                                                }
                                                                                                className="plat-icon-sm"
                                                                                            />
                                                                                        );
                                                                                    const entryLinkUrl =
                                                                                        entry
                                                                                            .pill
                                                                                            .linkUrl;
                                                                                    const mainAction =
                                                                                        entryLinkUrl
                                                                                            ? {
                                                                                                  label: entry.name,
                                                                                                  onClick:
                                                                                                      () =>
                                                                                                          void handleOpenUrl(
                                                                                                              entryLinkUrl,
                                                                                                          ),
                                                                                              }
                                                                                            : null;
                                                                                    const mappingAction =
                                                                                        entry
                                                                                            .pill
                                                                                            .hasMapping
                                                                                            ? {
                                                                                                  label: t(
                                                                                                      "ov_unmatched_short",
                                                                                                  ),
                                                                                                  onClick:
                                                                                                      () =>
                                                                                                          onOpenBangumiMapping(
                                                                                                              entry
                                                                                                                  .pill
                                                                                                                  .mappingHint,
                                                                                                          ),
                                                                                              }
                                                                                            : null;
                                                                                    const rowLabel =
                                                                                        [
                                                                                            platformLabel(
                                                                                                entry.platform,
                                                                                            ),
                                                                                            entry.name,
                                                                                            entry.badge,
                                                                                            entry.eps,
                                                                                        ]
                                                                                            .filter(
                                                                                                Boolean,
                                                                                            )
                                                                                            .join(
                                                                                                " ",
                                                                                            );
                                                                                    const rowBody =
                                                                                        (
                                                                                            <>
                                                                                                <span className="bf-subrow-left">
                                                                                                    {
                                                                                                        smIcon
                                                                                                    }
                                                                                                    {!entry.dupe && (
                                                                                                        <span className="sr-only">
                                                                                                            {platformLabel(
                                                                                                                entry.platform,
                                                                                                            )}
                                                                                                        </span>
                                                                                                    )}
                                                                                                    {entry.dupe ? (
                                                                                                        <span className="bf-subrow-plat">
                                                                                                            {platformLabel(
                                                                                                                entry.platform,
                                                                                                            )}
                                                                                                        </span>
                                                                                                    ) : (
                                                                                                        <span className="bf-subrow-name">
                                                                                                            {
                                                                                                                entry.name
                                                                                                            }
                                                                                                        </span>
                                                                                                    )}
                                                                                                </span>
                                                                                                <span className="bf-subrow-right">
                                                                                                    {entry.badge &&
                                                                                                        !(
                                                                                                            mainAction &&
                                                                                                            mappingAction
                                                                                                        ) && (
                                                                                                            <span
                                                                                                                className={
                                                                                                                    entry.kind ===
                                                                                                                    "failed"
                                                                                                                        ? "bf-badge-err"
                                                                                                                        : "bf-badge-warn"
                                                                                                                }
                                                                                                                data-tip={
                                                                                                                    entry.tip ||
                                                                                                                    undefined
                                                                                                                }
                                                                                                            >
                                                                                                                {
                                                                                                                    entry.badge
                                                                                                                }
                                                                                                            </span>
                                                                                                        )}
                                                                                                    {entry.eps && (
                                                                                                        <span className="bf-subrow-eps">
                                                                                                            {
                                                                                                                entry.eps
                                                                                                            }
                                                                                                        </span>
                                                                                                    )}
                                                                                                </span>
                                                                                            </>
                                                                                        );
                                                                                    if (
                                                                                        !mainAction &&
                                                                                        !mappingAction
                                                                                    ) {
                                                                                        return (
                                                                                            <span
                                                                                                key={
                                                                                                    entry.key
                                                                                                }
                                                                                                className="bf-subrow is-static"
                                                                                                tabIndex={
                                                                                                    0
                                                                                                }
                                                                                                data-tip={
                                                                                                    entry.tip ||
                                                                                                    rowLabel
                                                                                                }
                                                                                            >
                                                                                                {
                                                                                                    rowBody
                                                                                                }
                                                                                            </span>
                                                                                        );
                                                                                    }
                                                                                    if (
                                                                                        mainAction &&
                                                                                        mappingAction
                                                                                    ) {
                                                                                        return (
                                                                                            <span
                                                                                                key={
                                                                                                    entry.key
                                                                                                }
                                                                                                className="bf-subrow bf-subrow-dual"
                                                                                                data-tip={
                                                                                                    entry.tip ||
                                                                                                    (entryLinkUrl
                                                                                                        ? entry
                                                                                                              .pill
                                                                                                              .linkIsSearch
                                                                                                            ? t(
                                                                                                                  "ov_search_in_bgm",
                                                                                                                  {
                                                                                                                      title: entry.name,
                                                                                                                  },
                                                                                                              )
                                                                                                            : t(
                                                                                                                  "ov_node_open_tip",
                                                                                                                  {
                                                                                                                      server: platformLabel(
                                                                                                                          entry.platform,
                                                                                                                      ),
                                                                                                                  },
                                                                                                              )
                                                                                                        : rowLabel)
                                                                                                }
                                                                                            >
                                                                                                <button
                                                                                                    type="button"
                                                                                                    className="bf-subrow-action"
                                                                                                    aria-label={
                                                                                                        rowLabel
                                                                                                    }
                                                                                                    onClick={
                                                                                                        mainAction.onClick
                                                                                                    }
                                                                                                >
                                                                                                    {
                                                                                                        rowBody
                                                                                                    }
                                                                                                </button>
                                                                                                <button
                                                                                                    type="button"
                                                                                                    className="bf-badge-err bf-subrow-map"
                                                                                                    aria-label={`${platformLabel(
                                                                                                        entry.platform,
                                                                                                    )} ${t(
                                                                                                        "ov_recent_sync_open_mapping_tip",
                                                                                                    )}`}
                                                                                                    onClick={
                                                                                                        mappingAction.onClick
                                                                                                    }
                                                                                                >
                                                                                                    {
                                                                                                        mappingAction.label
                                                                                                    }
                                                                                                </button>
                                                                                            </span>
                                                                                        );
                                                                                    }
                                                                                    const action =
                                                                                        mainAction ??
                                                                                        mappingAction;
                                                                                    if (
                                                                                        !action
                                                                                    ) {
                                                                                        return null;
                                                                                    }
                                                                                    return (
                                                                                        <button
                                                                                            key={
                                                                                                entry.key
                                                                                            }
                                                                                            type="button"
                                                                                            className="bf-subrow"
                                                                                            data-tip={
                                                                                                entry.tip ||
                                                                                                (entryLinkUrl
                                                                                                    ? entry
                                                                                                          .pill
                                                                                                          .linkIsSearch
                                                                                                        ? t(
                                                                                                              "ov_search_in_bgm",
                                                                                                              {
                                                                                                                  title: entry.name,
                                                                                                              },
                                                                                                          )
                                                                                                        : t(
                                                                                                              "ov_node_open_tip",
                                                                                                              {
                                                                                                                  server: platformLabel(
                                                                                                                      entry.platform,
                                                                                                                  ),
                                                                                                              },
                                                                                                          )
                                                                                                    : rowLabel)
                                                                                            }
                                                                                            aria-label={
                                                                                                rowLabel
                                                                                            }
                                                                                            onClick={
                                                                                                action.onClick
                                                                                            }
                                                                                        >
                                                                                            {
                                                                                                rowBody
                                                                                            }
                                                                                        </button>
                                                                                    );
                                                                                },
                                                                            )}
                                                                        </div>
                                                                    </div>
                                                                </div>
                                                            )}
                                                    </div>
                                                </div>
                                            );
                                        })}
                                    </div>
                                </div>
                            );
                        })}
                    </div>
                </div>
            </section>

            <button
                ref={pullRef}
                type="button"
                className="curtain-pull"
                aria-label={t("ov_home_curtain_pull")}
                aria-hidden={!isOpen || !recordsExist}
                disabled={!isOpen || !recordsExist}
                tabIndex={isOpen && recordsExist ? undefined : -1}
                onPointerDown={handlePullPointerDown}
                onClick={handlePullClick}
            >
                <svg
                    width="24"
                    height="16"
                    viewBox="0 0 24 16"
                    fill="none"
                    aria-hidden="true"
                >
                    <path
                        d="M4 0v7.2c0 2.5 2 4.5 4.5 4.5h7c2.5 0 4.5-2 4.5-4.5V0"
                        stroke="currentColor"
                        strokeWidth="1.1"
                        strokeLinecap="round"
                    />
                </svg>
            </button>

            <section
                ref={curtainRef}
                className="ov-curtain"
                aria-hidden={isOpen}
                inert={isOpen}
                onPointerDown={handleCurtainPointerDown}
            >
                <div className="mist-top" aria-hidden="true" />
                {dialFacade}
            </section>
        </div>
    );
}
