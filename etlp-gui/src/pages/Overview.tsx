import { useState, useEffect, useCallback, useRef, useMemo } from "react";
import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useI18n, useLocale } from "../i18n";
import { localizeSyncReason } from "../syncReason";
import { useDocumentVisible } from "../hooks/useDocumentVisible";
import { KisekiStaticLogo } from "../components/KisekiLogo";
import { formatUptimeShort } from "../uptime";
import { isOpenableSyncUrl, syncSubtitleKind } from "./overviewSync";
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
}

interface SyncConfigFlags {
    bangumi_enabled: boolean;
    bangumi_enable_host: string;
    bangumi_access_token: string;
    trakt_enabled: boolean;
    trakt_enable_host: string;
    player: string;
    /**
     * Whether a Trakt token is already stored, reported by `get_config`.
     * Read from config instead of `get_trakt_account_status` so the Overview
     * never performs a network call (or consumes a single-use refresh token)
     * just to decide which empty state to show; that command is local-only
     * unless an explicit Settings action asks it to refresh.
     */
    trakt_token_present?: boolean;
}

const BGM_SEARCH_PREFIX = "https://bgm.tv/subject_search/";

// Local deviation from upstream: the backend caps the JSONL sync
// history list at the 20 most recent records (SYNC_HISTORY_MAX);
// there is no pagination / load-more.

const pad2 = (n: number) => String(n).padStart(2, "0");

function formatClock(ts: number): string {
    if (!ts) return "";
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
    return p === "bangumi" ? "BGM" : "Trakt";
}

function displayEpisodeToken(token: string, t: ReturnType<typeof useI18n>): string {
    return token === "电影" ? t("ov_recent_sync_movie") : token;
}

/// Resolve the v2 episode range (`E1–6`) shown on a record's backfill chip
/// from the per-platform outcomes. Prefer the outcome whose backfill count
/// matches the record-level total (BGM/Trakt may backfill different amounts).
function recordBackfillRange(rec: SyncRecord): string | null {
    if (rec.backfill_count <= 0) return null;
    let fallback: string | null = null;
    for (const r of rec.results) {
        const o = r.outcome;
        if (o.kind !== "succeeded" && o.kind !== "partial") continue;
        const summary = o.backfill_summary?.trim();
        if (!summary) continue;
        const range = summary.replace(/E(\d+)\s*[–-]\s*E?(\d+)/g, "E$1–$2");
        if (o.backfill_count === rec.backfill_count) return range;
        if (fallback === null) fallback = range;
    }
    return fallback;
}

function decodeSearchUrl(url: string): string {
    if (!url.startsWith(BGM_SEARCH_PREFIX)) return url;
    try {
        const parsed = new URL(url);
        return `${parsed.origin}${decodeURIComponent(parsed.pathname)}${parsed.search}${parsed.hash}`;
    } catch {
        return url;
    }
}

/** Vector external-link arrow (zero emoji in UI chrome). */
function ExtArrow() {
    return (
        <svg
            className="ico ext-arrow"
            viewBox="0 0 16 16"
            aria-hidden="true"
            focusable="false"
        >
            <path d="M5.5 3.5h7v7" />
            <path d="M12.5 3.5 4 12" />
        </svg>
    );
}

function SearchGlyph() {
    return (
        <svg className="ico" viewBox="0 0 16 16" aria-hidden="true" focusable="false">
            <circle cx="7" cy="7" r="4.4" />
            <path d="m10.4 10.4 3 3" />
        </svg>
    );
}

function CopyGlyph() {
    return (
        <svg className="ico" viewBox="0 0 16 16" aria-hidden="true" focusable="false">
            <rect x="5.5" y="5.5" width="8" height="8" rx="1.4" />
            <path d="M10.5 5.5V3.8A1.3 1.3 0 0 0 9.2 2.5H3.8A1.3 1.3 0 0 0 2.5 3.8v5.4a1.3 1.3 0 0 0 1.3 1.3h1.7" />
        </svg>
    );
}

function ChevronGlyph() {
    return (
        <svg className="ico" viewBox="0 0 16 16" aria-hidden="true" focusable="false">
            <path d="M4 6l4 4 4-4" />
        </svg>
    );
}

interface Props {
    addToast: (msg: string, err?: boolean) => void;
    status: ServerStatus;
    onOpenBangumiMapping: (prefill?: string) => void;
    onOpenSync: () => void;
}

/**
 * Calm service metadata line for the running empty states
 * (`127.0.0.1:{port} · 运行中 · {player} · {uptime}`).
 *
 * Keeps its own 1-second ticker so Overview itself never re-renders every
 * second; the ticker only exists while this empty state is on screen.
 */
function ServiceMetaLine({
    port,
    uptimeSecs,
    player,
    visible,
}: {
    port: number;
    uptimeSecs: number | null;
    player: string;
    visible: boolean;
}) {
    const t = useI18n();
    const [uptime, setUptime] = useState(uptimeSecs ?? 0);

    useEffect(() => {
        if (uptimeSecs == null) {
            const reset = setTimeout(() => setUptime(0), 0);
            return () => clearTimeout(reset);
        }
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
    }, [uptimeSecs, visible]);

    return (
        <div className="empty-meta">
            {`127.0.0.1:${port} · ${t("ov_running")} · ${player}`}
            {uptimeSecs != null ? ` · ${formatUptimeShort(uptime)}` : ""}
        </div>
    );
}

/** Cheap identity signature so unchanged poll results keep the same state. */
function syncsSignature(list: SyncRecord[]): string {
    return list
        .map(
            (rec) =>
                `${rec.id}:${rec.timestamp_ms}:${rec.results.length}:${
                    rec.bangumi_diagnostic != null ? 1 : 0
                }`,
        )
        .join("|");
}

export default function Overview({
    addToast,
    status,
    onOpenBangumiMapping,
    onOpenSync,
}: Props) {
    const t = useI18n();
    const locale = useLocale();
    const documentVisible = useDocumentVisible();
    const [recentSyncs, setRecentSyncs] = useState<SyncRecord[]>([]);
    const [flags, setFlags] = useState<{
        syncConfigured: boolean;
        player: string;
    }>({
        syncConfigured: false,
        player: "mpv",
    });
    // False until the first config + recent-sync fetch has settled, so the
    // empty state never flashes "本地桥接已就绪" before the data arrives.
    const [initialLoaded, setInitialLoaded] = useState(false);
    const [expanded, setExpanded] = useState<Record<number, boolean>>({});
    const [copyingId, setCopyingId] = useState<number | null>(null);
    const syncsEpochRef = useRef(0);
    const syncsSigRef = useRef("");
    const lastConfigErrorRef = useRef<string | null>(null);

    const refreshConfig = useCallback(async () => {
        try {
            const cfg = await invoke<SyncConfigFlags>("get_config");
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
            const next = {
                syncConfigured: bangumiReady || traktReady,
                player: cfg.player || "mpv",
            };
            setFlags((prev) =>
                prev.syncConfigured === next.syncConfigured && prev.player === next.player
                    ? prev
                    : next,
            );
        } catch (e) {
            const msg = String(e);
            if (lastConfigErrorRef.current !== msg) {
                lastConfigErrorRef.current = msg;
                addToast(msg, true);
            }
        }
    }, [addToast]);

    const refreshSyncs = useCallback(async () => {
        const epoch = syncsEpochRef.current;
        try {
            const records = await invoke<SyncRecord[]>("get_recent_syncs");
            if (epoch !== syncsEpochRef.current) return;
            // 5s polling returns the same list most of the time; skip the
            // state update entirely so `dayGroups` is not recomputed.
            const sig = syncsSignature(records);
            if (sig === syncsSigRef.current) return;
            syncsSigRef.current = sig;
            setRecentSyncs(records);
        } catch {
            /* ignore */
        }
    }, []);

    useEffect(() => {
        if (!documentVisible) return;
        // Defer the initial fetch past the synchronous effect body.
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
    }, [documentVisible, refreshConfig, refreshSyncs]);

    const handleClearSyncs = useCallback(async () => {
        syncsEpochRef.current += 1;
        try {
            await invoke("clear_recent_syncs");
            syncsEpochRef.current += 1;
            syncsSigRef.current = "";
            setRecentSyncs([]);
        } catch (e) {
            addToast(`${t("ov_recent_sync_clear_failed")}: ${String(e)}`, true);
        }
    }, [addToast, t]);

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

    const syncEnabled = flags.syncConfigured;

    // Group visible records by calendar day, preserving newest-first order.
    const dayGroups = useMemo(() => {
        const today = new Date();
        const yesterday = new Date(
            today.getFullYear(),
            today.getMonth(),
            today.getDate() - 1,
        );
        const groups: { key: string; label: string; records: SyncRecord[] }[] = [];
        for (const rec of recentSyncs) {
            const key = dayKey(rec.timestamp_ms);
            const when = new Date(rec.timestamp_ms);
            let last = groups[groups.length - 1];
            if (!last || last.key !== key) {
                const label = isSameDay(when, today)
                    ? t("ov_day_today")
                    : isSameDay(when, yesterday)
                      ? t("ov_day_yesterday")
                      : `${when.getFullYear()}-${pad2(when.getMonth() + 1)}-${pad2(when.getDate())}`;
                last = { key, label, records: [] };
                groups.push(last);
            }
            last.records.push(rec);
        }
        return groups;
    }, [recentSyncs, t]);

    // ── Quiet branded empty state (three contexts) ───────────────────────────
    if (recentSyncs.length === 0) {
        // Hold a neutral, text-free shell until the first config + syncs fetch
        // has settled: otherwise the very first paint flashes the "bridge
        // ready" copy before the real sync flags are known.
        if (!initialLoaded) {
            return <div className="empty-state" aria-hidden="true" />;
        }
        const title = !status.running
            ? t("ov_empty_stopped_title")
            : syncEnabled
              ? t("ov_empty_waiting_title")
              : t("ov_empty_ready_title");
        const sub = !status.running
            ? t("ov_empty_stopped_sub")
            : syncEnabled
              ? t("ov_empty_waiting_sub")
              : t("ov_empty_ready_sub");
        return (
            <div className="empty-state view-enter">
                <KisekiStaticLogo size={48} className="empty-logo" />
                <div className="empty-title">{title}</div>
                <div className="empty-sub">{sub}</div>
                {status.running && (
                    <>
                        <ServiceMetaLine
                            port={status.port}
                            uptimeSecs={status.uptime_secs}
                            player={flags.player}
                            visible={documentVisible}
                        />
                        {!syncEnabled && (
                            <button
                                type="button"
                                className="btn-text"
                                onClick={onOpenSync}
                            >
                                {t("ov_empty_ready_cta")}
                            </button>
                        )}
                    </>
                )}
            </div>
        );
    }

    return (
        <div className="view-enter">
            {dayGroups.map((group, groupIdx) => (
                <div className="day-block" key={group.key}>
                    <div className="day-head">
                        <span className="day-tag">{group.label}</span>
                        {groupIdx === 0 && (
                            <button
                                type="button"
                                className="btn-text dim"
                                onClick={() => void handleClearSyncs()}
                            >
                                {t("ov_recent_sync_clear")}
                            </button>
                        )}
                    </div>

                    {group.records.map((rec) => {
                        const actionable = rec.results.filter(
                            (r) => r.outcome.kind !== "no_op",
                        );
                        const subtitleKind = syncSubtitleKind(rec);
                        const nodeClass =
                            subtitleKind === "failed"
                                ? "err"
                                : subtitleKind === "already"
                                  ? "muted"
                                  : "";

                        const baseTitle = rec.series_title?.trim() || rec.title;
                        const watchedToken = rec.is_movie
                            ? t("ov_recent_sync_movie")
                            : displayEpisodeToken(rec.watched_summary?.trim() || "", t);
                        const epChip = rec.is_movie
                            ? watchedToken
                            : rec.season_label && watchedToken
                              ? `${rec.season_label} ${watchedToken}`
                              : rec.season_label || watchedToken;
                        const backfillRange = recordBackfillRange(rec);

                        // Multiple Bangumi subjects: the first stays inline, the
                        // rest collapse into the backfill drawer.
                        const bgmActionable = actionable.filter(
                            (r) => r.platform === "bangumi",
                        );
                        const extraBgm =
                            bgmActionable.length > 1 ? bgmActionable.slice(1) : [];
                        const inline = actionable.filter(
                            (r) => !(r.platform === "bangumi" && extraBgm.includes(r)),
                        );

                        const diagEligible = rec.bangumi_diagnostic != null;
                        const expandedNow = expanded[rec.id] === true;

                        return (
                            <div className="tl-row hover-host" key={rec.id} tabIndex={0}>
                                <div className="tl-time">
                                    {formatClock(rec.timestamp_ms)}
                                </div>
                                <div className="tl-axis">
                                    <span className={`t-node ${nodeClass}`} />
                                </div>
                                <div className="tl-main">
                                    <div className="tl-top">
                                        <div className="tl-title-wrap">
                                            <span className="tl-title">{baseTitle}</span>
                                            {epChip && (
                                                <span className="ep-chip">{epChip}</span>
                                            )}
                                            {rec.backfill_count > 0 && (
                                                <span className="ep-chip dim">
                                                    {t("ov_recent_sync_backfill_eps", {
                                                        range:
                                                            backfillRange ??
                                                            t("ov_recent_sync_plus_eps", {
                                                                count: String(
                                                                    rec.backfill_count,
                                                                ),
                                                            }).replace(/^\+\s*/, ""),
                                                    })}
                                                </span>
                                            )}
                                        </div>
                                        {diagEligible && (
                                            <button
                                                type="button"
                                                className="btn-text hover-diag"
                                                title={t("ov_diag_copy_tip")}
                                                onClick={() =>
                                                    void handleCopyDiagnostic(rec.id)
                                                }
                                            >
                                                <CopyGlyph />
                                                {t("ov_diag_copy")}
                                            </button>
                                        )}
                                    </div>

                                    <div className="tl-targets">
                                        {inline.map((r, idx) => {
                                            const pLabel = platformLabel(r.platform);
                                            const key = `${rec.id}-t-${r.platform}-${idx}`;
                                            const o = r.outcome;
                                            if (o.kind === "no_op") return null;

                                            if (o.kind === "failed") {
                                                const canJump = Boolean(o.open_mapping);
                                                const localizedReason =
                                                    localizeSyncReason(o.reason, locale);
                                                const detail = o.open_mapping
                                                    ? localizedReason
                                                          .replace(
                                                              /（可加\s*ID\s*映射）|\(ID mapping available\)/g,
                                                              "",
                                                          )
                                                          .trim() || localizedReason
                                                    : localizedReason;
                                                return (
                                                    <span
                                                        key={key}
                                                        style={{
                                                            display: "inline-flex",
                                                            gap: 14,
                                                            alignItems: "center",
                                                        }}
                                                    >
                                                        {canJump ? (
                                                            <button
                                                                type="button"
                                                                className="target-link err"
                                                                title={t(
                                                                    "ov_recent_sync_open_mapping_tip",
                                                                )}
                                                                aria-label={`${pLabel} · ${t("ov_target_unmatched")} — ${t("ov_recent_sync_open_mapping_tip")}`}
                                                                onClick={() =>
                                                                    onOpenBangumiMapping(
                                                                        o.mapping_hint ??
                                                                            undefined,
                                                                    )
                                                                }
                                                            >
                                                                <span className="plat">
                                                                    {pLabel}
                                                                </span>
                                                                {t("ov_target_unmatched")}
                                                            </button>
                                                        ) : (
                                                            <span className="target-link err">
                                                                <span className="plat">
                                                                    {pLabel}
                                                                </span>
                                                                {detail}
                                                            </span>
                                                        )}
                                                        {o.search_url &&
                                                            isOpenableSyncUrl(
                                                                o.search_url,
                                                            ) && (
                                                                <button
                                                                    type="button"
                                                                    className="target-link link-hit"
                                                                    title={decodeSearchUrl(
                                                                        o.search_url,
                                                                    )}
                                                                    aria-label={t(
                                                                        "ov_recent_sync_search_bangumi",
                                                                        {
                                                                            target:
                                                                                o.target_title ||
                                                                                baseTitle,
                                                                        },
                                                                    )}
                                                                    onClick={() =>
                                                                        void handleOpenUrl(
                                                                            o.search_url as string,
                                                                        )
                                                                    }
                                                                >
                                                                    <SearchGlyph />
                                                                    {t(
                                                                        "ov_target_search",
                                                                    )}
                                                                </button>
                                                            )}
                                                    </span>
                                                );
                                            }

                                            // Local deviation from upstream: a
                                            // Trakt movie has no distinct
                                            // target title (Bangumi shows its
                                            // subject title), so label it
                                            // with the movie token instead of
                                            // repeating baseTitle.
                                            const targetName =
                                                r.platform === "bangumi"
                                                    ? o.target_title
                                                    : rec.is_movie
                                                      ? t("ov_recent_sync_movie")
                                                      : rec.season_label || baseTitle;
                                            const note =
                                                o.kind === "already_watched"
                                                    ? t("ov_recent_sync_already")
                                                    : o.kind === "partial"
                                                      ? `${t("ov_recent_sync_partial")} · ${localizeSyncReason(o.reason, locale)}`
                                                      : displayEpisodeToken(
                                                            o.current_summary?.trim() ||
                                                                "",
                                                            t,
                                                        );

                                            if (o.url && isOpenableSyncUrl(o.url)) {
                                                const tip =
                                                    r.platform === "bangumi" ||
                                                    !o.url.startsWith(BGM_SEARCH_PREFIX)
                                                        ? o.url
                                                        : decodeSearchUrl(o.url);
                                                return (
                                                    <button
                                                        key={key}
                                                        type="button"
                                                        className={`target-link link-hit${
                                                            o.kind === "already_watched"
                                                                ? " muted"
                                                                : ""
                                                        }`}
                                                        title={tip}
                                                        aria-label={`${pLabel} · ${targetName} — ${t("ov_recent_sync_open_link_tip")}`}
                                                        onClick={() =>
                                                            void handleOpenUrl(
                                                                o.url as string,
                                                            )
                                                        }
                                                    >
                                                        <span className="plat">
                                                            {pLabel}
                                                        </span>
                                                        {targetName}
                                                        {note && (
                                                            <span className="note">
                                                                · {note}
                                                            </span>
                                                        )}
                                                        <ExtArrow />
                                                    </button>
                                                );
                                            }

                                            return (
                                                <span
                                                    key={key}
                                                    className={`target-link${
                                                        o.kind === "already_watched"
                                                            ? " muted"
                                                            : ""
                                                    }`}
                                                >
                                                    <span className="plat">{pLabel}</span>
                                                    {targetName}
                                                    {note && (
                                                        <span className="note">
                                                            · {note}
                                                        </span>
                                                    )}
                                                </span>
                                            );
                                        })}

                                        {extraBgm.length > 0 && (
                                            <button
                                                type="button"
                                                className={`bf-toggle${
                                                    expandedNow ? " open" : ""
                                                }`}
                                                onClick={() =>
                                                    setExpanded((prev) => ({
                                                        ...prev,
                                                        [rec.id]: !prev[rec.id],
                                                    }))
                                                }
                                            >
                                                {t("ov_target_backfill_items", {
                                                    count: String(extraBgm.length),
                                                })}
                                                <ChevronGlyph />
                                            </button>
                                        )}
                                    </div>

                                    {extraBgm.length > 0 && (
                                        <div
                                            className={`bf-collapse${
                                                expandedNow ? " open" : ""
                                            }`}
                                        >
                                            <div className="bf-collapse-inner">
                                                <div className="bf-drawer">
                                                    {extraBgm.map((r, idx) => {
                                                        const o = r.outcome;
                                                        if (o.kind === "no_op")
                                                            return null;
                                                        if (o.kind === "failed") {
                                                            return (
                                                                <span
                                                                    key={`${rec.id}-bf-${idx}`}
                                                                    className="bf-subrow"
                                                                >
                                                                    <span className="bf-subrow-name">
                                                                        {o.target_title}
                                                                    </span>
                                                                    <span className="bf-subrow-tail">
                                                                        <span className="bf-subrow-eps">
                                                                            {localizeSyncReason(
                                                                                o.reason,
                                                                                locale,
                                                                            )}
                                                                        </span>
                                                                    </span>
                                                                </span>
                                                            );
                                                        }
                                                        const eps =
                                                            o.kind === "already_watched"
                                                                ? o.episodes_summary
                                                                : o.backfill_summary
                                                                  ? `+${o.backfill_summary}`
                                                                  : o.episodes_summary;
                                                        const url = o.url;
                                                        const content = (
                                                            <>
                                                                <span className="bf-subrow-name">
                                                                    {o.target_title}
                                                                </span>
                                                                <span className="bf-subrow-tail">
                                                                    {eps && (
                                                                        <span className="bf-subrow-eps">
                                                                            {eps}
                                                                        </span>
                                                                    )}
                                                                    {url && <ExtArrow />}
                                                                </span>
                                                            </>
                                                        );
                                                        if (
                                                            !url ||
                                                            !isOpenableSyncUrl(url)
                                                        ) {
                                                            return (
                                                                <span
                                                                    key={`${rec.id}-bf-${idx}`}
                                                                    className="bf-subrow"
                                                                >
                                                                    {content}
                                                                </span>
                                                            );
                                                        }
                                                        return (
                                                            <button
                                                                key={`${rec.id}-bf-${idx}`}
                                                                type="button"
                                                                className="bf-subrow link-hit"
                                                                title={url}
                                                                onClick={() =>
                                                                    void handleOpenUrl(
                                                                        url,
                                                                    )
                                                                }
                                                            >
                                                                {content}
                                                            </button>
                                                        );
                                                    })}
                                                </div>
                                            </div>
                                        </div>
                                    )}
                                </div>
                            </div>
                        );
                    })}
                </div>
            ))}
        </div>
    );
}
