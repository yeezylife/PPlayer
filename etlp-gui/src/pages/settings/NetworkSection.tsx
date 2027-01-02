import { useState, useEffect, useCallback, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useI18n } from "../../i18n";
import { NumberRow, TagListRow, ToggleRow, UnifiedProxyRow } from "./rows";
import { usePathCommitText } from "./pathCommitText";
import { isImeComposing } from "../../keyboardLogic";
import { createLatestRequestGuard } from "../sharedGateLogic";
import { suppressNextFocusRegainStale } from "./gatePlumbing";
import { mapBackendError, type ConfigDto, type UpdateFn } from "./types";

// ── Network ────────────────────────────────────────────────────────────────────

function NetworkSection({
    cfg,
    update,
    onCommitUnifiedProxy,
    addToast,
}: {
    cfg: ConfigDto;
    update: UpdateFn;
    onCommitUnifiedProxy: (value: string | null) => Promise<boolean>;
    addToast: (msg: string, err?: boolean) => void;
}) {
    const t = useI18n();
    return (
        <>
            <div className="settings-group-title" style={{ marginTop: 0 }}>
                {t("net_proxy_section")}
            </div>
            <div className="settings-group">
                <UnifiedProxyRow
                    proxyHttp={cfg.proxy_http}
                    proxyHttps={cfg.proxy_https}
                    onCommitUnified={onCommitUnifiedProxy}
                />
                <ToggleRow
                    label={t("net_proxy_enabled")}
                    desc={t("net_proxy_enabled_desc")}
                    checked={cfg.proxy_enabled}
                    onChange={(v) => update("dev", "proxy_enabled", v)}
                />
                <ToggleRow
                    label={t("net_skip_tls")}
                    desc={t("net_skip_tls_desc")}
                    checked={cfg.skip_certificate_verify}
                    onChange={(v) => update("dev", "skip_certificate_verify", v)}
                />
            </div>
            <div className="settings-group-title">{t("net_redirect")}</div>
            <div className="settings-group">
                <TagListRow
                    label={t("net_redirect_hosts")}
                    desc={t("net_redirect_hosts_desc")}
                    tags={cfg.redirect_check_host}
                    placeholder="cdn.example.com"
                    gateKey="dev.redirect_check_host"
                    onAdd={async (h) => {
                        const ok = await update("dev", "redirect_check_host", [
                            ...cfg.redirect_check_host,
                            h,
                        ]);
                        return ok
                            ? { accepted: true }
                            : { accepted: false, message: t("tag_add_failed") };
                    }}
                    onRemove={(i) =>
                        update(
                            "dev",
                            "redirect_check_host",
                            cfg.redirect_check_host.filter((_, j) => j !== i),
                        )
                    }
                />
            </div>
            <DownloadSettings cfg={cfg} update={update} addToast={addToast} />
        </>
    );
}

// ── Download ───────────────────────────────────────────────────────────────────

/** Download folder + speed limit; rendered inside the network section. */
function DownloadSettings({
    cfg,
    update,
    addToast,
}: {
    cfg: ConfigDto;
    update: UpdateFn;
    addToast: (msg: string, err?: boolean) => void;
}) {
    const t = useI18n();
    // Keyed by the checked text, like PlayerPathRow: an
    // in-flight result for text an external change replaced
    // never marks the current directory.
    const [pathCheck, setPathCheck] = useState<{
        path: string;
        valid: boolean;
    } | null>(cfg.download_dir ? { path: cfg.download_dir, valid: true } : null);
    const [defaultDir, setDefaultDir] = useState("");
    const debounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const validateSeqRef = useRef(createLatestRequestGuard());
    // Follow external changes (restore/reset, another writer):
    // without this the row kept showing — and on blur committed
    // back — the pre-restore directory, silently undoing the
    // restore. Only when the field is not dirty: text the user
    // typed but has not committed is theirs to keep (the
    // recorded input-row residual), so a prop change landing
    // mid-edit does not overwrite it. A refused commit (stale
    // snapshot / busy gate) reverts the picked/typed text to
    // the config value, like PlayerPathRow.
    const { local, setLocal, commit } = usePathCommitText({
        value: cfg.download_dir,
        followExternalWhenDirty: false,
        onCommit: (val) => update("gui", "download_dir", val || null),
        onExternalSync: (dir) => setPathCheck(dir ? { path: dir, valid: true } : null),
        onRevert: (dir) => setPathCheck(dir ? { path: dir, valid: true } : null),
    });
    const pathValid = pathCheck?.path === local ? pathCheck.valid : null;

    useEffect(() => {
        // The placeholder falls back to the generic hint on
        // failure, but the failure itself must not be silent:
        // an unhandled rejection here read as "no default".
        invoke<string>("default_download_dir").then(setDefaultDir, (e: unknown) => {
            addToast(mapBackendError(e, t), true);
        });
    }, [addToast, t]);

    const validatePath = useCallback(async (p: string) => {
        const seq = validateSeqRef.current.next();
        if (!p.trim()) {
            setPathCheck(null);
            return;
        }
        try {
            const exists = await invoke<boolean>("path_exists", { path: p });
            if (validateSeqRef.current.isCurrent(seq)) {
                setPathCheck({ path: p, valid: exists });
            }
        } catch {
            if (validateSeqRef.current.isCurrent(seq)) setPathCheck(null);
        }
    }, []);

    const handleChange = (p: string) => {
        setLocal(p);
        validateSeqRef.current.invalidate();
        if (debounceRef.current) clearTimeout(debounceRef.current);
        debounceRef.current = setTimeout(() => void validatePath(p), 400);
    };

    const handlePick = async () => {
        // Dialog-close focus regain must not stale-refuse the commit.
        const disarmSuppression = suppressNextFocusRegainStale();
        let picked: string | null;
        try {
            picked = await invoke<string | null>("pick_folder").finally(
                disarmSuppression,
            );
        } catch (e) {
            // A dialog that fails to open is not a cancel: say
            // so instead of silently doing nothing. The finally
            // above already disarmed the focus suppression.
            addToast(mapBackendError(e, t), true);
            return;
        }
        if (picked) {
            validateSeqRef.current.invalidate();
            setLocal(picked);
            setPathCheck({ path: picked, valid: true });
            void commit(picked);
        }
    };

    return (
        <>
            <div className="settings-group-title">{t("net_download_section")}</div>
            <div className="settings-group">
                <div
                    className="row"
                    style={{
                        flexDirection: "column",
                        alignItems: "stretch",
                        gap: 0,
                    }}
                >
                    <div
                        style={{
                            display: "flex",
                            alignItems: "center",
                            gap: 12,
                            minHeight: 54,
                        }}
                    >
                        <div className="row-label">
                            <div>{t("dl_folder")}</div>
                            <div className="row-desc">{t("dl_folder_desc")}</div>
                        </div>
                        <div
                            className="row-control"
                            style={{ flexShrink: 1, minWidth: 0, gap: 6 }}
                        >
                            <input
                                className={`input code${
                                    pathValid === false ? " error" : ""
                                }`}
                                style={{ flex: 1, minWidth: 140 }}
                                value={local}
                                placeholder={defaultDir || t("dl_placeholder")}
                                onChange={(e) => handleChange(e.target.value)}
                                onBlur={() => {
                                    if (local !== cfg.download_dir) void commit(local);
                                }}
                                onKeyDown={(e) => {
                                    // IME composing: Enter/Escape belong to the IME.
                                    if (isImeComposing(e)) return;
                                    if (e.key === "Enter")
                                        (e.target as HTMLInputElement).blur();
                                }}
                            />
                            <button
                                className="btn"
                                style={{ whiteSpace: "nowrap", flexShrink: 0 }}
                                onClick={() => void handlePick()}
                            >
                                {t("dl_browse")}
                            </button>
                        </div>
                    </div>
                    {pathValid === false && (
                        <div
                            className="path-error-hint"
                            style={{ paddingLeft: 16, paddingBottom: 8 }}
                        >
                            {t("dl_path_error")}
                        </div>
                    )}
                </div>
                <NumberRow
                    label={t("sys_speed_limit")}
                    desc={t("sys_speed_limit_desc")}
                    value={cfg.speed_limit_mb}
                    min={0}
                    unit="MB/s"
                    onCommit={(v) => update("gui", "speed_limit_mb", v)}
                />
                <div className="settings-note">{t("sys_download_note")}</div>
            </div>
        </>
    );
}

export default NetworkSection;
