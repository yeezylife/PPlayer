import { useState, useEffect, useCallback, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { useI18n } from "../../i18n";
import { useReportInterfaceBusy } from "../../hooks/useUiActivityReporter";
import { ButtonRow, ChevronIcon, ConfirmModal, RestoreProgressModal } from "./rows";
import {
    savedCustomHostStore,
    suppressNextFocusRegainStale,
    useAnyConfigGateBusy,
    useConfigGateOwner,
} from "./gatePlumbing";
import {
    delay,
    formatBytes,
    mapBackendError,
    mapRestoreError,
    randomBetween,
    type BackupEntry,
    type RestoreProgressState,
} from "./types";
import { clearSavedCustomHosts } from "../hostScope";
import { isImeComposing } from "../../keyboardLogic";
import {
    createLatestRequestGuard,
    releaseAllSharedGates,
    releaseSharedGate,
    tryAcquireAllSharedGates,
    tryAcquireGateIfRegistryIdle,
} from "../sharedGateLogic";
import { configFileGate, configGateRegistry } from "../configGates";

// ── Config (config file actions + backup / restore / reset) ──────────────────

function ConfigSection({
    addToast,
    onConfigRestored,
}: {
    addToast: (msg: string, err?: boolean) => void;
    onConfigRestored: () => Promise<boolean | void>;
}) {
    const t = useI18n();
    const [busy, setBusy] = useState(false);
    useReportInterfaceBusy(busy);
    // Restore/reset replace the whole config file, so they must
    // exclude every gated writer (subject-map, Trakt credentials,
    // tag lists) and vice versa: they acquire the entire gate
    // registry, which disables those writers for the duration,
    // and refuse while any of them — or a scalar patch shared-
    // holding the config-file gate — is in flight instead of
    // racing it last-writer-wins. Restart acquires the registry
    // the same way (it reloads the file into the server and
    // refreshes the snapshot), which also excludes the service
    // start/stop toggle holding its registered gate from `App`.
    // Backup/delete — and launching
    // the config editor, which seeds a missing file — take only
    // the config-file gate exclusively, but only while the whole
    // registry is idle (`tryAcquireGateIfRegistryIdle`): a gated
    // writer in its pre-patch phase (an import still fetching, a
    // queued HostScope commit, a Trakt switch) holds its field
    // gate, so either action refuses instead of inserting itself
    // ahead of the writer's patch — which would then fail
    // against the held config-file gate, or let a backup capture
    // the switch's intermediate state. Writers starting after
    // the acquisition check the config-file gate first, so
    // holding it alone excludes them; acquiring their field
    // gates too would clear a recorded credential failure a
    // queued Trakt action must still be invalidated by.
    // `configWriteBlocked` is the rendered twin (buttons
    // disabled, including for a previous mount's write this
    // section never saw start); the gate acquisitions in the
    // handlers are the authority.
    const gateOwner = useConfigGateOwner();
    const configWriteBlocked = useAnyConfigGateBusy();
    const [backups, setBackups] = useState<BackupEntry[]>([]);
    const [expanded, setExpanded] = useState(false);
    const [restoreProgress, setRestoreProgress] = useState<RestoreProgressState | null>(
        null,
    );
    // Pending destructive actions awaiting confirmation.
    const [restoreTarget, setRestoreTarget] = useState<BackupEntry | null>(null);
    const [importPath, setImportPath] = useState<string | null>(null);
    const [deleteTarget, setDeleteTarget] = useState<BackupEntry | null>(null);
    const [confirmReset, setConfirmReset] = useState(false);

    // Latest refresh wins: the mount read and a post-backup/
    // restore/delete re-read can overlap, and the older list
    // landing last must not resurrect a deleted backup (or hide
    // a fresh one).
    const backupsSeqRef = useRef(createLatestRequestGuard());
    const refreshBackups = useCallback(async () => {
        const seq = backupsSeqRef.current.next();
        try {
            const list = await invoke<BackupEntry[]>("list_config_backups");
            if (backupsSeqRef.current.isCurrent(seq)) setBackups(list);
        } catch {
            if (backupsSeqRef.current.isCurrent(seq)) setBackups([]);
        }
    }, []);

    useEffect(() => {
        const id = setTimeout(() => void refreshBackups(), 0);
        return () => clearTimeout(id);
    }, [refreshBackups]);

    const fmtTime = (ms: number) => (ms > 0 ? new Date(ms).toLocaleString() : "—");

    const handleOpenFolder = async () => {
        try {
            await invoke("open_config_folder");
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        }
    };

    const handleEditConfig = async () => {
        // Registry-idle config-file hold, like backup/delete:
        // `edit_config` seeds the file when it is missing, so
        // launching it must refuse while any writer — scalar
        // patch, gated writer in its pre-patch phase,
        // restore/reset — is in flight, and block writers for
        // the launch. The hold covers only the invoke (the
        // backend spawns the editor and returns); the user's
        // later hand-edit in that editor is outside any gate,
        // as it always was. Settlement reloads like a writer's:
        // a seeded file is a config change a remounted snapshot
        // must not miss.
        if (
            !tryAcquireGateIfRegistryIdle(configGateRegistry, configFileGate, {
                owner: gateOwner,
            })
        ) {
            addToast(t("cfg_write_in_progress"), true);
            return;
        }
        try {
            await invoke("edit_config");
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        } finally {
            releaseSharedGate(configFileGate);
        }
    };

    const handleRestart = async () => {
        // Gated like restore/reset: restarting while a patch or
        // gated write is in flight would load the pre-write file
        // into the server and refresh the snapshot under the
        // writer; a writer starting mid-restart would patch the
        // file the restart is loading. The registry includes the
        // service gate, so a start/stop toggle from the top bar
        // or Overview dial excludes — and is excluded by — this.
        const heldGates = tryAcquireAllSharedGates(configGateRegistry.gates.values(), {
            owner: gateOwner,
        });
        if (!heldGates) {
            addToast(t("cfg_write_in_progress"), true);
            return;
        }
        setBusy(true);
        try {
            const port = await invoke<number>("restart_server");
            addToast(t("toast_restarted", { port }));
            await onConfigRestored();
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        } finally {
            setBusy(false);
            releaseAllSharedGates(heldGates);
        }
    };

    const handleBackup = async () => {
        // Registry-idle config-file hold (see the section
        // comment): refuses while any writer — scalar patch,
        // gated writer in its pre-patch phase, restore/reset —
        // is in flight, and blocks all of them for the capture.
        // Read-only against the config, so its settlement owes
        // no reload.
        if (
            !tryAcquireGateIfRegistryIdle(configGateRegistry, configFileGate, {
                owner: gateOwner,
                reloadOnSettle: false,
            })
        ) {
            addToast(t("cfg_write_in_progress"), true);
            return;
        }
        setBusy(true);
        try {
            await invoke<BackupEntry>("backup_config");
            addToast(t("cfg_backup_done"));
            setExpanded(true);
            await refreshBackups();
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        } finally {
            setBusy(false);
            releaseSharedGate(configFileGate);
        }
    };

    const handleImport = async () => {
        setBusy(true);
        // Dialog-close focus regain must not condemn unrelated
        // in-flight derivations (see gatePlumbing).
        const disarmSuppression = suppressNextFocusRegainStale();
        try {
            const selected = await openDialog({
                multiple: false,
                directory: false,
                filters: [{ name: "Backup", extensions: ["zip"] }],
            });
            if (typeof selected === "string") {
                setImportPath(selected);
            }
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        } finally {
            disarmSuppression();
            setBusy(false);
        }
    };

    // Recorded residual (2026-12-31): this progress is
    // simulated, and doRestore holds every gate until it
    // finishes even if the restore itself landed sooner; a
    // failure notice also dies with an unmount. Accepted as a
    // display-only cost — the gates are the correctness part.
    const runRestoreProgress = async (isCancelled: () => boolean) => {
        let progress = 0;
        setRestoreProgress({ status: "running", progress });

        while (progress < 100) {
            await delay(randomBetween(160, 360));
            if (isCancelled()) return;
            progress = Math.min(100, progress + randomBetween(4, 11));
            setRestoreProgress({ status: "running", progress });
        }

        if (isCancelled()) return;
        setRestoreProgress({ status: "waiting", progress: 100 });
    };

    const doRestore = async (path: string) => {
        // Whole-file write: exclude every gated writer, or refuse
        // with feedback while one is in flight (its write would
        // otherwise land on — or be overwritten by — the restored
        // file, and its snapshot would swallow the restore). The
        // gates stay held through the reload, so writers re-enable
        // only against the restored snapshot; a Trakt action
        // queued behind the held credential gate drains after.
        const heldGates = tryAcquireAllSharedGates(configGateRegistry.gates.values(), {
            owner: gateOwner,
        });
        if (!heldGates) {
            addToast(t("cfg_write_in_progress"), true);
            return;
        }
        setBusy(true);
        setRestoreProgress({ status: "running", progress: 0 });
        let progressCancelled = false;
        const restoreTask = invoke("restore_config", { path });
        const progressTask = runRestoreProgress(() => progressCancelled);

        try {
            await restoreTask;
            await progressTask;
            await onConfigRestored();
            addToast(t("cfg_restore_done"));
            await refreshBackups();
            setRestoreProgress(null);
        } catch (e) {
            progressCancelled = true;
            setRestoreProgress({
                status: "failed",
                progress: 100,
                error: mapRestoreError(e, t),
            });
            void progressTask;
            // A restore can fail after the file was already
            // replaced; reload before the gates release (finally)
            // so writers never re-enable against the pre-restore
            // snapshot. This mount's own settlement triggers no
            // observer reload.
            await onConfigRestored();
        } finally {
            setBusy(false);
            // The file may have been replaced even on failure
            // (write landed, apply failed): remembered HostScope
            // switch-back targets were keyed to the old file and
            // must not resurrect over the restored one.
            clearSavedCustomHosts(savedCustomHostStore);
            releaseAllSharedGates(heldGates);
        }
    };

    const doDelete = async (path: string) => {
        // Registry-idle config-file hold, like backup: deleting
        // the archive a restore is reading (or while any writer
        // is in flight, pre-patch phase included) must refuse
        // instead of racing it. The confirm modal outlives the
        // rendered disabled state, so this handler check — not
        // the button — is the authority.
        if (
            !tryAcquireGateIfRegistryIdle(configGateRegistry, configFileGate, {
                owner: gateOwner,
                reloadOnSettle: false,
            })
        ) {
            addToast(t("cfg_write_in_progress"), true);
            return;
        }
        setBusy(true);
        try {
            await invoke("delete_config_backup", { path });
            await refreshBackups();
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        } finally {
            setBusy(false);
            releaseSharedGate(configFileGate);
        }
    };

    const doReveal = async (path: string) => {
        try {
            await invoke("reveal_config_backup", { path });
        } catch (e) {
            addToast(mapBackendError(e, t), true);
        }
    };

    const doReset = async () => {
        setConfirmReset(false);
        // Whole-file write, gated exactly like doRestore above.
        const heldGates = tryAcquireAllSharedGates(configGateRegistry.gates.values(), {
            owner: gateOwner,
        });
        if (!heldGates) {
            addToast(t("cfg_write_in_progress"), true);
            return;
        }
        setBusy(true);
        try {
            await invoke("reset_config");
            // Local deviation: reload like restore does, so resetting
            // from the invalid-config error state recovers Settings
            // instead of leaving cfg null until remount.
            await onConfigRestored();
            addToast(t("cfg_reset_done"));
        } catch (e) {
            addToast(mapBackendError(e, t), true);
            // Same as doRestore: a reset that failed after writing
            // must refresh the snapshot before the gates release.
            await onConfigRestored();
        } finally {
            setBusy(false);
            clearSavedCustomHosts(savedCustomHostStore);
            releaseAllSharedGates(heldGates);
        }
    };

    return (
        <>
            {/* Config file */}
            <div className="settings-group-title" style={{ marginTop: 0 }}>
                {t("cfg_file_title")}
            </div>
            <div className="settings-group">
                <div className="row">
                    <div className="row-label">
                        <div>{t("ov_config_file")}</div>
                        <div className="row-desc">{t("ov_config_file_desc")}</div>
                    </div>
                    <div className="row-control">
                        <button className="btn" onClick={() => void handleOpenFolder()}>
                            {t("open_dir")}
                        </button>
                        <button
                            className="btn"
                            disabled={busy || configWriteBlocked}
                            onClick={() => void handleEditConfig()}
                        >
                            {t("ov_edit_config")}
                        </button>
                    </div>
                </div>
                <ButtonRow
                    label={t("ov_restart")}
                    desc={t("ov_restart_desc")}
                    button={t("ov_restart")}
                    disabled={busy || configWriteBlocked}
                    onClick={() => void handleRestart()}
                />
            </div>

            {/* Backup & restore */}
            <div className="settings-group-title">{t("cfg_backup_title")}</div>
            <div className="settings-group">
                <ButtonRow
                    label={t("cfg_backup_now")}
                    desc={t("cfg_backup_now_desc")}
                    button={busy ? t("cfg_backup_busy") : t("cfg_backup_now")}
                    disabled={busy || configWriteBlocked}
                    onClick={() => void handleBackup()}
                />
                <div
                    className="row"
                    style={{ flexDirection: "column", alignItems: "stretch" }}
                >
                    <div
                        className="row-label"
                        role="button"
                        tabIndex={0}
                        aria-expanded={expanded}
                        style={{
                            display: "flex",
                            flexDirection: "row",
                            justifyContent: "space-between",
                            alignItems: "center",
                            cursor: "pointer",
                            width: "100%",
                        }}
                        onClick={() => setExpanded((v) => !v)}
                        onKeyDown={(e) => {
                            if (isImeComposing(e)) return;
                            if (e.key === "Enter" || e.key === " ") {
                                e.preventDefault();
                                setExpanded((v) => !v);
                            }
                        }}
                    >
                        <div>
                            <div>{t("cfg_backup_list")}</div>
                            <div className="row-desc">
                                {t("cfg_backup_list_desc", { count: backups.length })}
                            </div>
                        </div>
                        <span className="backup-chevron">
                            <ChevronIcon open={expanded} />
                        </span>
                    </div>
                    {expanded && (
                        <div className="backup-list">
                            {backups.length === 0 && (
                                <div className="row-desc">{t("cfg_backup_empty")}</div>
                            )}
                            {backups.map((b) => (
                                <div key={b.path} className="backup-item">
                                    <div style={{ minWidth: 0 }}>
                                        <div className="code backup-item-name">
                                            {b.name}
                                        </div>
                                        <div className="row-desc">
                                            {fmtTime(b.created_ms)} ·{" "}
                                            {formatBytes(b.size)}
                                        </div>
                                    </div>
                                    <div
                                        className="row-control"
                                        style={{ flexShrink: 0 }}
                                    >
                                        <button
                                            className="btn"
                                            onClick={() => void doReveal(b.path)}
                                        >
                                            {t("cfg_view")}
                                        </button>
                                        <button
                                            className="btn"
                                            disabled={busy || configWriteBlocked}
                                            onClick={() => setRestoreTarget(b)}
                                        >
                                            {t("cfg_restore")}
                                        </button>
                                        <button
                                            className="btn btn-danger"
                                            disabled={busy || configWriteBlocked}
                                            onClick={() => setDeleteTarget(b)}
                                        >
                                            {t("cfg_delete")}
                                        </button>
                                    </div>
                                </div>
                            ))}
                        </div>
                    )}
                </div>
                <ButtonRow
                    label={t("cfg_import")}
                    desc={t("cfg_import_desc")}
                    button={busy ? t("cfg_importing") : t("cfg_import")}
                    disabled={busy || configWriteBlocked}
                    onClick={() => void handleImport()}
                />
            </div>

            {/* Reset */}
            <div className="settings-group-title">{t("cfg_reset_title")}</div>
            <div className="settings-group">
                <ButtonRow
                    label={t("cfg_reset")}
                    desc={t("cfg_reset_desc")}
                    button={t("cfg_reset")}
                    danger
                    disabled={busy || configWriteBlocked}
                    onClick={() => setConfirmReset(true)}
                />
            </div>

            {restoreTarget && (
                <ConfirmModal
                    title={t("cfg_restore_confirm_title")}
                    message={t("cfg_restore_confirm_message", {
                        name: restoreTarget.name,
                    })}
                    confirmLabel={t("cfg_restore")}
                    cancelLabel={t("cache_confirm_cancel")}
                    onConfirm={() => {
                        const path = restoreTarget.path;
                        setRestoreTarget(null);
                        void doRestore(path);
                    }}
                    onCancel={() => setRestoreTarget(null)}
                />
            )}

            {importPath && (
                <ConfirmModal
                    title={t("cfg_import_confirm_title")}
                    message={t("cfg_import_confirm_message")}
                    confirmLabel={t("cfg_restore")}
                    cancelLabel={t("cache_confirm_cancel")}
                    onConfirm={() => {
                        const path = importPath;
                        setImportPath(null);
                        void doRestore(path);
                    }}
                    onCancel={() => setImportPath(null)}
                />
            )}

            {deleteTarget && (
                <ConfirmModal
                    title={t("cfg_delete_confirm_title")}
                    message={t("cfg_delete_confirm_message", {
                        name: deleteTarget.name,
                    })}
                    confirmLabel={t("cfg_delete")}
                    cancelLabel={t("cache_confirm_cancel")}
                    danger
                    onConfirm={() => {
                        const path = deleteTarget.path;
                        setDeleteTarget(null);
                        void doDelete(path);
                    }}
                    onCancel={() => setDeleteTarget(null)}
                />
            )}

            {confirmReset && (
                <ConfirmModal
                    title={t("cfg_reset_confirm_title")}
                    message={t("cfg_reset_confirm_message")}
                    confirmLabel={t("cfg_reset")}
                    cancelLabel={t("cache_confirm_cancel")}
                    danger
                    onConfirm={() => void doReset()}
                    onCancel={() => setConfirmReset(false)}
                />
            )}

            {restoreProgress && (
                <RestoreProgressModal
                    state={restoreProgress}
                    onDismiss={() => setRestoreProgress(null)}
                />
            )}
        </>
    );
}

export default ConfigSection;
