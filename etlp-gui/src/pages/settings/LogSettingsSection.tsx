import { useI18n } from "../../i18n";
import { NumberRow, SelectRow, ToggleRow } from "./rows";
import {
    LOG_MAX_FILES_MAX,
    LOG_MAX_SIZE_MAX,
    LOG_MAX_SIZE_MIN,
    type ConfigDto,
    type UpdateFn,
} from "./types";

// ── Log Settings ──────────────────────────────────────────────────────────────

function LogSettingsSection({
    cfg,
    update,
    addToast,
}: {
    cfg: ConfigDto;
    update: UpdateFn;
    addToast: (msg: string, err?: boolean) => void;
}) {
    const t = useI18n();
    const LOG_LEVELS = [
        { value: "error", label: t("log_error") },
        { value: "warn", label: t("log_warn") },
        { value: "info", label: t("log_info") },
        { value: "debug", label: t("log_debug") },
        { value: "trace", label: t("log_trace") },
    ];

    return (
        <>
            <div className="settings-group-title" style={{ marginTop: 0 }}>
                {t("sys_logs_title")}
            </div>
            <div className="settings-group">
                <SelectRow
                    label={t("sys_log_level")}
                    desc={t("sys_log_level_desc")}
                    value={cfg.log_level}
                    options={LOG_LEVELS}
                    onChange={(v) => update("dev", "log_level", v)}
                />
                <NumberRow
                    label={t("sys_log_max_size")}
                    desc={t("sys_log_max_size_desc")}
                    value={cfg.log_max_size_mb}
                    min={LOG_MAX_SIZE_MIN}
                    max={LOG_MAX_SIZE_MAX}
                    unit="MB"
                    onCommit={(v) => update("dev", "log_max_size_mb", v)}
                    onClamp={(bound) =>
                        addToast(
                            bound === "max"
                                ? t("sys_log_max_size_capped")
                                : t("sys_log_max_size_floored"),
                        )
                    }
                />
                <NumberRow
                    label={t("sys_log_max_files")}
                    desc={t("sys_log_max_files_desc")}
                    value={cfg.log_max_files}
                    min={1}
                    max={LOG_MAX_FILES_MAX}
                    unit={(count) => t("unit_files", { count })}
                    onCommit={(v) => update("dev", "log_max_files", v)}
                    onClamp={(bound) => {
                        if (bound === "max") addToast(t("sys_log_max_files_capped"));
                    }}
                />
                <ToggleRow
                    label={t("sys_log_mask")}
                    desc={t("sys_log_mask_desc")}
                    checked={cfg.mix_log}
                    onChange={(v) => update("dev", "mix_log", v)}
                />
            </div>
        </>
    );
}

export default LogSettingsSection;
