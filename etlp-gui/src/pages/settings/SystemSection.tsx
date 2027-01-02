import { useState, useEffect, useCallback, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useI18n } from "../../i18n";
import type { UpdateInstallState } from "../../App";
import { useReportInterfaceBusy } from "../../hooks/useUiActivityReporter";
import { useUpdateProgress } from "../../hooks/useUpdateProgress";
import { mapUpdateError } from "../../updateHelpers";
import { createLatestRequestGuard } from "../sharedGateLogic";
import { updateGate } from "../configGates";
import { useSharedGateBusy } from "./gatePlumbing";
import { ButtonRow, ConfirmModal, NumberRow, SegmentedRow, ToggleRow } from "./rows";
import {
    LISTEN_PORT_MAX,
    LISTEN_PORT_MIN,
    formatBytes,
    mapBackendError,
    progressPercent,
    type ConfigDto,
    type UpdateFn,
    type UpdateInfo,
} from "./types";

function SystemUpdateProgress() {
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
    const text = pct !== null && phase !== "install" ? `${label} ${pct}%` : label;

    return (
        <div className="update-result-row update-result-progress">
            <span className="update-progress-label">{text}</span>
            <div
                className={`update-progress-track${pct === null ? " indeterminate" : ""}`}
            >
                <div
                    className="update-progress-fill"
                    style={pct !== null ? { width: `${pct}%` } : undefined}
                />
            </div>
        </div>
    );
}

// ── System ────────────────────────────────────────────────────────────────────

function SystemSection({
    cfg,
    update,
    autostart,
    onAutostart,
    addToast,
    onAbout,
    updateInstall,
}: {
    cfg: ConfigDto;
    update: UpdateFn;
    autostart: boolean;
    onAutostart: (v: boolean) => void;
    addToast: (msg: string, err?: boolean) => void;
    onAbout: () => void;
    updateInstall: UpdateInstallState;
}) {
    const t = useI18n();

    // ── Cache ────────────────────────────────────────────────────────────────
    const [cacheSize, setCacheSize] = useState<number | null>(null);
    const [confirmClear, setConfirmClear] = useState(false);

    // Latest refresh wins (mount read vs. post-clear re-read).
    const cacheSizeSeqRef = useRef(createLatestRequestGuard());
    const refreshCacheSize = useCallback(async () => {
        const seq = cacheSizeSeqRef.current.next();
        try {
            const size = await invoke<number>("get_cache_size");
            if (cacheSizeSeqRef.current.isCurrent(seq)) setCacheSize(size);
        } catch {
            if (cacheSizeSeqRef.current.isCurrent(seq)) setCacheSize(null);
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
            // Recorded residual (2026-12-31): the stopped check
            // and the clear are two invokes (TOCTOU — the service
            // can start between them; the backend re-checks and
            // refuses), and busy state here is component-local,
            // so a remount can re-enter. Consequence is a refused
            // or repeated clear, not corruption. Accepted.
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
    useReportInterfaceBusy(checking);
    const { downloading: downloadingUpdate, startInstall: startInstallUpdate } =
        updateInstall;
    // Rendered twin of the registered update-install gate: the
    // install button disables while a whole-registry holder
    // (restart/restore/reset) excludes an install. App's
    // synchronous acquisition stays the authority — a refusal
    // there toasts instead of installing.
    const updateGateBusy = useSharedGateBusy(updateGate);

    // Latest check wins: the button disables while checking,
    // but two clicks in one tick (or a channel switch mid-check,
    // which invalidates below) can still overlap invokes, and
    // the older verdict must not land over the newer state.
    const checkUpdateSeqRef = useRef(createLatestRequestGuard());
    const doCheckUpdate = async () => {
        const seq = checkUpdateSeqRef.current.next();
        setChecking(true);
        setUpdateResult(null);
        try {
            // The automatic-check cooldown lives in the backend
            // (startup check + persisted stamp); a manual check here
            // is a plain invoke.
            const info = await invoke<UpdateInfo>("check_update");
            if (checkUpdateSeqRef.current.isCurrent(seq)) setUpdateResult(info);
        } catch (e) {
            if (checkUpdateSeqRef.current.isCurrent(seq)) {
                addToast(mapUpdateError(e, t) ?? t("cfg_update_check_failed"), true);
            }
        } finally {
            if (checkUpdateSeqRef.current.isCurrent(seq)) setChecking(false);
        }
    };

    const doInstallUpdate = async () => {
        if (!updateResult?.has_update || downloadingUpdate) return;
        await startInstallUpdate(updateResult.latest, updateResult.channel ?? null);
    };

    return (
        <>
            {/* Startup */}
            <div className="settings-group-title" style={{ marginTop: 0 }}>
                {t("sys_startup")}
            </div>
            <div className="settings-group">
                <ToggleRow
                    label={t("sys_autostart")}
                    desc={t("sys_autostart_desc")}
                    checked={autostart}
                    onChange={onAutostart}
                />
                <ToggleRow
                    label={t("sys_silent_start")}
                    desc={
                        autostart
                            ? t("sys_silent_start_desc")
                            : t("sys_silent_start_disabled_desc")
                    }
                    checked={cfg.silent_start}
                    disabled={!autostart}
                    onChange={(v) => update("gui", "silent_start", v)}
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
                        // A check in flight describes the old
                        // channel; its verdict must not land as
                        // the new channel's. Invalidating also
                        // strands its `finally`, so clear the
                        // checking state here.
                        checkUpdateSeqRef.current.invalidate();
                        setChecking(false);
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
                    <SystemUpdateProgress />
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
                                    disabled={updateGateBusy}
                                    onClick={() => void doInstallUpdate()}
                                >
                                    {t("cfg_update_install")}
                                </button>
                            )}
                            <button
                                className="update-result-close"
                                data-tip={t("close_label")}
                                aria-label={t("close_label")}
                                onClick={() => setUpdateResult(null)}
                            >
                                ×
                            </button>
                        </div>
                    </div>
                ) : null}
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

export default SystemSection;
