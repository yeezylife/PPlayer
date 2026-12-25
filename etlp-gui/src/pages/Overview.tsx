import { useState, useEffect, useCallback, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useI18n } from "../i18n";
import { useDocumentVisible } from "../hooks/useDocumentVisible";
import type { UpdateInfo, UpdateInstallState, UpdateProgressEvent } from "../App";

interface ServerStatus {
    running: boolean;
    port: number;
    /** Seconds since the service started, or null while stopped. */
    uptime_secs: number | null;
}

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
}

interface SyncConfigFlags {
    bangumi_enabled: boolean;
    bangumi_enable_host: string;
    bangumi_access_token: string;
    trakt_enabled: boolean;
    trakt_enable_host: string;
    trakt_client_id: string;
}

function formatSyncTime(ts: number): string {
    if (!ts) return "";
    const d = new Date(ts);
    const pad = (n: number) => String(n).padStart(2, "0");
    const time = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
    // Local deviation from upstream: prefix MM-DD for non-today records so
    // entries spanning multiple days stay distinguishable.
    const now = new Date();
    const sameDay =
        d.getFullYear() === now.getFullYear() &&
        d.getMonth() === now.getMonth() &&
        d.getDate() === now.getDate();
    return sameDay ? time : `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${time}`;
}

function platformLabel(p: SyncPlatform): string {
    return p === "bangumi" ? "BGM" : "Trakt";
}

function recordHasFailure(rec: SyncRecord): boolean {
    return rec.results.some(
        (r) => r.outcome.kind === "failed" || r.outcome.kind === "partial",
    );
}

function recordAllAlreadyWatched(rec: SyncRecord): boolean {
    const actionable = rec.results.filter((r) => r.outcome.kind !== "no_op");
    return (
        actionable.length > 0 &&
        actionable.every((r) => r.outcome.kind === "already_watched")
    );
}

function displayEpisodeToken(token: string, t: ReturnType<typeof useI18n>): string {
    return token === "电影" ? t("ov_recent_sync_movie") : token;
}

/** Whole-number percent for a progress frame, or null when indeterminate. */
function progressPercent(p: UpdateProgressEvent | null): number | null {
    if (!p || p.total <= 0) return null;
    return Math.min(100, Math.round((p.received / p.total) * 100));
}

function formatAvailableBanner(t: ReturnType<typeof useI18n>, version: string): string {
    const raw = t("ov_update_available", { version });
    return version.startsWith("nightly") ? raw.replace(`v${version}`, version) : raw;
}

interface Props {
    addToast: (msg: string, err?: boolean) => void;
    /** Pending update info from the app-level check, or null when none. */
    update: UpdateInfo | null;
    onDismissUpdate: () => void;
    updateInstall: UpdateInstallState;
}

// Re-anchor the local uptime clock to the backend only when it drifts beyond
// this, so the per-second ticker stays smooth between 5s status polls while
// still self-correcting against wall-clock changes or a service restart.
const UPTIME_RESYNC_MS = 2000;

export default function Overview({
    addToast,
    update,
    onDismissUpdate,
    updateInstall,
}: Props) {
    const t = useI18n();
    const documentVisible = useDocumentVisible();
    const [status, setStatus] = useState<ServerStatus>({
        running: false,
        port: 58000,
        uptime_secs: null,
    });
    const [busy, setBusy] = useState(false);
    // Local anchor for the per-second display, derived from the backend's
    // authoritative uptime. Never persisted: the in-process service dies with
    // the app, so a fresh launch must start from the real (possibly zero)
    // uptime, not a stale client timestamp.
    const [startTime, setStartTime] = useState<Date | null>(null);
    const [elapsed, setElapsed] = useState("");
    const [recentSyncs, setRecentSyncs] = useState<SyncRecord[]>([]);
    const [syncEnabled, setSyncEnabled] = useState(false);

    const { downloading, progress, error: downloadErr, startInstall } = updateInstall;

    const doInstallUpdate = useCallback(async () => {
        if (!update || downloading) return;
        await startInstall(update.latest, update.channel ?? null);
    }, [update, downloading, startInstall]);

    // Anchor `startTime` to `now - uptime`, keeping the existing anchor when it
    // is already within tolerance so the local ticker does not jump each poll.
    const syncUptime = useCallback((s: ServerStatus) => {
        if (s.running && s.uptime_secs != null) {
            const anchor = Date.now() - s.uptime_secs * 1000;
            setStartTime((prev) =>
                prev && Math.abs(prev.getTime() - anchor) < UPTIME_RESYNC_MS
                    ? prev
                    : new Date(anchor),
            );
        } else {
            setStartTime(null);
        }
    }, []);

    // Local deviation from upstream: `*_enabled` defaults to true, so gating
    // on it alone shows an empty card to users who never configured sync.
    // Require a configured + enabled platform instead (the card also shows
    // whenever records exist; see render below). Note the DTO reports an
    // empty Bangumi enable_host as "." (wildcard), same as Settings' own
    // completeness check treats it.
    const refreshSyncEnabled = useCallback(async () => {
        try {
            const cfg = await invoke<SyncConfigFlags>("get_config");
            const bangumiConfigured =
                cfg.bangumi_enabled &&
                cfg.bangumi_enable_host.trim() !== "" &&
                cfg.bangumi_access_token.trim() !== "";
            const traktConfigured =
                cfg.trakt_enabled &&
                cfg.trakt_enable_host.trim() !== "" &&
                cfg.trakt_client_id.trim() !== "";
            setSyncEnabled(bangumiConfigured || traktConfigured);
        } catch {
            /* ignore */
        }
    }, []);

    // Local deviation from upstream: generation counter so a refresh that
    // started before a clear cannot resurrect the cleared list.
    const syncsGenerationRef = useRef(0);

    // Local deviation from upstream: fetch status and syncs independently so
    // one failing invoke does not freeze the other display.
    const refreshStatus = useCallback(async () => {
        const generation = syncsGenerationRef.current;
        try {
            const s = await invoke<ServerStatus>("get_server_status");
            setStatus(s);
            syncUptime(s);
        } catch {
            /* ignore */
        }
        try {
            const syncs = await invoke<SyncRecord[]>("get_recent_syncs");
            if (syncsGenerationRef.current === generation) {
                setRecentSyncs(syncs);
            }
        } catch {
            /* ignore */
        }
    }, [syncUptime]);

    const handleClearSyncs = useCallback(async () => {
        // Invalidate any in-flight refresh before clearing (see generation ref).
        syncsGenerationRef.current += 1;
        try {
            await invoke("clear_recent_syncs");
            setRecentSyncs([]);
        } catch (e) {
            // Local deviation from upstream: surface clear failures via toast
            // instead of silently keeping the list.
            addToast(String(e), true);
        }
    }, [addToast]);

    const handleOpenSyncUrl = useCallback(
        async (url: string) => {
            try {
                await openUrl(url);
            } catch (e) {
                addToast(`${t("toast_open_failed")}: ${String(e)}`, true);
            }
        },
        [addToast, t],
    );

    useEffect(() => {
        if (!documentVisible) return;
        // Defer the initial fetch past the synchronous effect body.
        const init = setTimeout(() => {
            void refreshSyncEnabled();
            void refreshStatus();
        }, 0);
        const iv = setInterval(refreshStatus, 5000);
        return () => {
            clearTimeout(init);
            clearInterval(iv);
        };
    }, [refreshStatus, refreshSyncEnabled, documentVisible]);

    useEffect(() => {
        if (!startTime) {
            const clear = setTimeout(() => setElapsed(""), 0);
            return () => clearTimeout(clear);
        }
        if (!documentVisible) return;
        const updateElapsed = () => {
            const secs = Math.max(
                0,
                Math.floor((Date.now() - startTime.getTime()) / 1000),
            );
            const h = Math.floor(secs / 3600);
            const m = Math.floor((secs % 3600) / 60);
            const s = secs % 60;
            setElapsed(h > 0 ? `${h}h ${m}m ${s}s` : m > 0 ? `${m}m ${s}s` : `${s}s`);
        };
        const init = setTimeout(updateElapsed, 0);
        const iv = setInterval(updateElapsed, 1000);
        return () => {
            clearTimeout(init);
            clearInterval(iv);
        };
    }, [startTime, documentVisible]);

    // Show a localized failure label plus the raw backend detail (kept for
    // diagnosis), e.g. "Failed to start service: bind ...".
    const failToast = useCallback(
        (key: Parameters<typeof t>[0], e: unknown) =>
            addToast(`${t(key)}: ${String(e)}`, true),
        [addToast, t],
    );

    const handleStart = useCallback(async () => {
        setBusy(true);
        try {
            const port = await invoke<number>("start_server");
            setStatus({ running: true, port, uptime_secs: 0 });
            setStartTime(new Date());
            addToast(t("toast_started", { port }));
        } catch (e) {
            failToast("toast_start_failed", e);
        } finally {
            setBusy(false);
        }
    }, [addToast, t, failToast]);

    const handleStop = useCallback(async () => {
        setBusy(true);
        try {
            await invoke("stop_server");
            setStatus((s) => ({ ...s, running: false, uptime_secs: null }));
            setStartTime(null);
            addToast(t("toast_stopped"));
        } catch (e) {
            failToast("toast_stop_failed", e);
        } finally {
            setBusy(false);
        }
    }, [addToast, t, failToast]);

    return (
        <>
            <div className="page-title">{t("page_overview")}</div>

            {downloading ? (
                <div className="update-banner update-banner-progress">
                    <span className="update-banner-dot" />
                    <div className="update-progress-body">
                        <span className="update-progress-label">
                            {(() => {
                                const phase = progress?.phase ?? "download";
                                const pct = progressPercent(progress);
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
                                progressPercent(progress) === null ? " indeterminate" : ""
                            }`}
                        >
                            <div
                                className="update-progress-fill"
                                style={
                                    progressPercent(progress) !== null
                                        ? {
                                              width: `${progressPercent(progress)}%`,
                                          }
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
                        {downloadErr
                            ? `${t("ov_update_failed")}: ${downloadErr}`
                            : formatAvailableBanner(t, update.latest)}
                    </span>
                    <button
                        className="update-banner-btn"
                        onClick={() => void doInstallUpdate()}
                    >
                        {t("ov_update_action")}
                    </button>
                    <button
                        className="update-banner-close"
                        title={t("ov_update_dismiss")}
                        onClick={onDismissUpdate}
                    >
                        ✕
                    </button>
                </div>
            ) : null}

            {/* Hero card */}
            <div className="overview-hero">
                <div className="overview-hero-header">
                    <div>
                        <div className="overview-hero-title">{t("ov_service")}</div>
                        <div style={{ marginTop: 8 }}>
                            <span
                                className={`status-badge ${status.running ? "running" : "stopped"}`}
                            >
                                <span className="status-dot" />
                                {status.running ? t("ov_running") : t("ov_stopped")}
                            </span>
                        </div>
                    </div>
                    <div className="overview-actions">
                        {!status.running ? (
                            <button
                                className="btn btn-primary"
                                onClick={handleStart}
                                disabled={busy}
                            >
                                {t("ov_start")}
                            </button>
                        ) : (
                            <button
                                className="btn btn-danger"
                                onClick={handleStop}
                                disabled={busy}
                            >
                                {t("ov_stop")}
                            </button>
                        )}
                    </div>
                </div>

                <div className="overview-meta">
                    <div className="meta-item">
                        <div className="meta-label">{t("ov_port")}</div>
                        <div className="meta-value">{status.port}</div>
                        <div className="meta-sub">{t("ov_port_desc")}</div>
                    </div>
                    <div className="meta-item">
                        <div className="meta-label">{t("ov_uptime")}</div>
                        <div className="meta-value">{elapsed || "—"}</div>
                        <div className="meta-sub">{t("ov_uptime_desc")}</div>
                    </div>
                    <div className="meta-item">
                        <div className="meta-label">{t("ov_address")}</div>
                        <div className="meta-value">127.0.0.1</div>
                        <div className="meta-sub">{t("ov_address_desc")}</div>
                    </div>
                </div>
            </div>

            {/* Recent syncs: shown when a sync platform is configured, or
                while records exist (e.g. after disabling sync). Local
                deviation from upstream's enabled-only gate. */}
            {(syncEnabled || recentSyncs.length > 0) && (
                <div className="overview-hero">
                    {(() => {
                        const errorCount = recentSyncs.filter(recordHasFailure).length;
                        return (
                            <div className="overview-hero-header recent-sync-header">
                                <div className="recent-sync-header-left">
                                    <div className="overview-hero-title">
                                        {t("ov_recent_sync")}
                                    </div>
                                    {errorCount > 0 && (
                                        <span className="recent-sync-err-badge">
                                            {t("ov_recent_sync_errors", {
                                                count: String(errorCount),
                                            })}
                                        </span>
                                    )}
                                </div>
                                {recentSyncs.length > 0 && (
                                    <div className="recent-sync-header-right">
                                        <span className="recent-sync-hint">
                                            {t("ov_recent_sync_hint")}
                                        </span>
                                        <button
                                            className="recent-sync-clear"
                                            onClick={() => void handleClearSyncs()}
                                        >
                                            {t("ov_recent_sync_clear")}
                                        </button>
                                    </div>
                                )}
                            </div>
                        );
                    })()}

                    {recentSyncs.length === 0 ? (
                        <div className="recent-sync-empty">
                            {t("ov_recent_sync_empty")}
                        </div>
                    ) : (
                        <div className="recent-sync-list">
                            {recentSyncs.map((rec) => {
                                const actionable = rec.results.filter(
                                    (r) => r.outcome.kind !== "no_op",
                                );
                                const hasFail = recordHasFailure(rec);
                                const allAlready = recordAllAlreadyWatched(rec);
                                const dotClass = hasFail
                                    ? "is-fail"
                                    : allAlready
                                      ? "is-muted"
                                      : "is-ok";
                                const baseTitle = rec.series_title?.trim() || rec.title;
                                const watchedToken = displayEpisodeToken(
                                    rec.watched_summary?.trim() || "",
                                    t,
                                );
                                const watchedBadge = rec.is_movie
                                    ? watchedToken || t("ov_recent_sync_movie")
                                    : rec.season_label && watchedToken
                                      ? `${rec.season_label} ${watchedToken}`
                                      : rec.season_label || watchedToken;

                                const bgmCount = actionable.filter(
                                    (r) => r.platform === "bangumi",
                                ).length;
                                const firstFailure = actionable.find(
                                    (r) =>
                                        r.outcome.kind === "failed" ||
                                        r.outcome.kind === "partial",
                                );
                                const failureReason =
                                    firstFailure &&
                                    (firstFailure.outcome.kind === "failed" ||
                                        firstFailure.outcome.kind === "partial")
                                        ? `${platformLabel(firstFailure.platform)} ${firstFailure.outcome.reason}`
                                        : "";

                                const subParts: string[] = [];
                                const timeStr = formatSyncTime(rec.timestamp_ms);
                                if (timeStr) subParts.push(timeStr);
                                if (hasFail && failureReason) {
                                    subParts.push(failureReason);
                                } else if (allAlready) {
                                    subParts.push(t("ov_recent_sync_already"));
                                } else if (!watchedToken && rec.backfill_count > 0) {
                                    subParts.push(t("ov_recent_sync_backfill"));
                                } else {
                                    subParts.push(t("ov_recent_sync_completed"));
                                    if (bgmCount > 1) {
                                        subParts.push(
                                            t("ov_recent_sync_multi_bgm", {
                                                count: String(bgmCount),
                                            }),
                                        );
                                    }
                                }

                                return (
                                    <div key={rec.id} className="recent-sync-row">
                                        <div className="recent-sync-left">
                                            <span
                                                className={`recent-sync-dot ${dotClass}`}
                                            />
                                            <div className="recent-sync-main">
                                                <div className="recent-sync-title-row">
                                                    <span className="recent-sync-title">
                                                        {baseTitle}
                                                    </span>
                                                    {watchedBadge && (
                                                        <span className="recent-sync-ep-badge">
                                                            {watchedBadge}
                                                        </span>
                                                    )}
                                                    {rec.backfill_count > 0 && (
                                                        <span className="recent-sync-bf-badge">
                                                            {t(
                                                                "ov_recent_sync_plus_eps",
                                                                {
                                                                    count: String(
                                                                        rec.backfill_count,
                                                                    ),
                                                                },
                                                            )}
                                                        </span>
                                                    )}
                                                </div>
                                                <div
                                                    className={`recent-sync-sub${hasFail ? " is-fail" : ""}`}
                                                >
                                                    {subParts.join(" · ")}
                                                </div>
                                                <div className="recent-sync-details">
                                                    {actionable.map((r, idx) => {
                                                        const pLabel = platformLabel(
                                                            r.platform,
                                                        );
                                                        const targetName =
                                                            r.platform === "bangumi"
                                                                ? r.outcome.kind !==
                                                                  "no_op"
                                                                    ? r.outcome
                                                                          .target_title
                                                                    : ""
                                                                : rec.is_movie
                                                                  ? baseTitle
                                                                  : rec.season_label ||
                                                                    baseTitle;

                                                        if (r.outcome.kind === "failed") {
                                                            return (
                                                                <div
                                                                    key={`${rec.id}-d-${r.platform}-${idx}`}
                                                                    className="recent-sync-detail-line is-fail"
                                                                >
                                                                    {pLabel} ✗{" "}
                                                                    {r.outcome.reason}
                                                                </div>
                                                            );
                                                        }
                                                        if (
                                                            r.outcome.kind ===
                                                            "already_watched"
                                                        ) {
                                                            const cur =
                                                                displayEpisodeToken(
                                                                    r.outcome
                                                                        .current_summary ||
                                                                        r.outcome
                                                                            .episodes_summary,
                                                                    t,
                                                                );
                                                            return (
                                                                <div
                                                                    key={`${rec.id}-d-${r.platform}-${idx}`}
                                                                    className="recent-sync-detail-line"
                                                                >
                                                                    {pLabel} ✓{" "}
                                                                    {targetName}
                                                                    {cur && (
                                                                        <>
                                                                            {" "}
                                                                            <span className="recent-sync-cur">
                                                                                {cur}
                                                                            </span>
                                                                        </>
                                                                    )}
                                                                    {" · "}
                                                                    {t(
                                                                        "ov_recent_sync_already",
                                                                    )}
                                                                </div>
                                                            );
                                                        }
                                                        if (
                                                            r.outcome.kind ===
                                                                "succeeded" ||
                                                            r.outcome.kind === "partial"
                                                        ) {
                                                            const mark =
                                                                r.outcome.kind ===
                                                                "partial"
                                                                    ? "⚠"
                                                                    : "✓";
                                                            const cur =
                                                                displayEpisodeToken(
                                                                    r.outcome
                                                                        .current_summary,
                                                                    t,
                                                                );
                                                            const bf =
                                                                r.outcome
                                                                    .backfill_summary;
                                                            const fallback =
                                                                !cur && !bf
                                                                    ? displayEpisodeToken(
                                                                          r.outcome
                                                                              .episodes_summary,
                                                                          t,
                                                                      )
                                                                    : "";
                                                            return (
                                                                <div
                                                                    key={`${rec.id}-d-${r.platform}-${idx}`}
                                                                    className={`recent-sync-detail-line${r.outcome.kind === "partial" ? " is-partial" : ""}`}
                                                                >
                                                                    {pLabel} {mark}{" "}
                                                                    {targetName}
                                                                    {(cur ||
                                                                        fallback) && (
                                                                        <>
                                                                            {" "}
                                                                            <span className="recent-sync-cur">
                                                                                {cur ||
                                                                                    fallback}
                                                                            </span>
                                                                        </>
                                                                    )}
                                                                    {bf && (
                                                                        <>
                                                                            {" "}
                                                                            <span className="recent-sync-bf">
                                                                                +{bf}
                                                                            </span>
                                                                        </>
                                                                    )}
                                                                    {r.outcome.kind ===
                                                                        "partial" &&
                                                                        ` · ${r.outcome.reason}`}
                                                                </div>
                                                            );
                                                        }
                                                        return null;
                                                    })}
                                                </div>
                                            </div>
                                        </div>

                                        <div className="recent-sync-badges">
                                            {actionable.map((r, idx) => {
                                                if (r.outcome.kind === "no_op") {
                                                    return null;
                                                }
                                                const pLabel = platformLabel(r.platform);
                                                const isOk =
                                                    r.outcome.kind === "succeeded";
                                                const isAlready =
                                                    r.outcome.kind === "already_watched";
                                                const isPartial =
                                                    r.outcome.kind === "partial";
                                                const mark =
                                                    isOk || isAlready
                                                        ? "✓"
                                                        : isPartial
                                                          ? "⚠"
                                                          : "✗";
                                                const cls = isOk
                                                    ? "recent-sync-pill is-ok"
                                                    : isAlready
                                                      ? "recent-sync-pill is-already"
                                                      : isPartial
                                                        ? "recent-sync-pill is-partial"
                                                        : "recent-sync-pill is-fail";
                                                const pillTarget =
                                                    r.outcome.kind === "failed"
                                                        ? r.outcome.reason
                                                        : r.platform === "bangumi"
                                                          ? r.outcome.target_title
                                                          : rec.is_movie
                                                            ? t("ov_recent_sync_movie")
                                                            : rec.season_label ||
                                                              baseTitle;
                                                const pillText = isAlready
                                                    ? `${pLabel} · ${pillTarget} · ${t("ov_recent_sync_already")}`
                                                    : `${pLabel} · ${pillTarget}`;
                                                const url = r.outcome.url;

                                                const inner = (
                                                    <>
                                                        <span className="recent-sync-pill-mark">
                                                            {mark}
                                                        </span>
                                                        <span className="recent-sync-pill-text">
                                                            {pillText}
                                                        </span>
                                                        {url && (
                                                            <span className="recent-sync-pill-arrow">
                                                                ↗
                                                            </span>
                                                        )}
                                                    </>
                                                );

                                                return url ? (
                                                    <button
                                                        key={`${rec.id}-p-${r.platform}-${idx}`}
                                                        type="button"
                                                        className={`${cls} is-link`}
                                                        title={url}
                                                        onClick={() =>
                                                            void handleOpenSyncUrl(url)
                                                        }
                                                    >
                                                        {inner}
                                                    </button>
                                                ) : (
                                                    <span
                                                        key={`${rec.id}-p-${r.platform}-${idx}`}
                                                        className={cls}
                                                    >
                                                        {inner}
                                                    </span>
                                                );
                                            })}
                                        </div>
                                    </div>
                                );
                            })}
                        </div>
                    )}
                </div>
            )}
        </>
    );
}
