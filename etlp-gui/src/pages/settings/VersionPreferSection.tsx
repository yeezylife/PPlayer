import { invoke } from "@tauri-apps/api/core";
import { useI18n } from "../../i18n";
import { TagListRow, TextareaRow, ToggleRow } from "./rows";
import { reorder, type ConfigDto, type UpdateFn } from "./types";

// ── Version prefer ─────────────────────────────────────────────────────────────

function VersionPreferSection({ cfg, update }: { cfg: ConfigDto; update: UpdateFn }) {
    const t = useI18n();
    return (
        <>
            <div className="settings-group-title" style={{ marginTop: 0 }}>
                {t("vp_priority")}
            </div>
            <div className="settings-group">
                <TagListRow
                    gateKey="dev.version_prefer"
                    label={t("vp_keywords")}
                    desc={t("vp_keywords_desc")}
                    tags={cfg.version_prefer}
                    placeholder={t("vp_keywords_placeholder")}
                    onAdd={async (tag) => {
                        const ok = await update("dev", "version_prefer", [
                            ...cfg.version_prefer,
                            tag,
                        ]);
                        return ok
                            ? { accepted: true }
                            : { accepted: false, message: t("tag_add_failed") };
                    }}
                    onRemove={(i) =>
                        update(
                            "dev",
                            "version_prefer",
                            cfg.version_prefer.filter((_, j) => j !== i),
                        )
                    }
                    onReorder={(from, to) =>
                        update(
                            "dev",
                            "version_prefer",
                            reorder(cfg.version_prefer, from, to),
                        )
                    }
                />
                <ToggleRow
                    label={t("vp_playlist")}
                    desc={t("vp_playlist_desc")}
                    checked={cfg.version_prefer_for_playlist}
                    onChange={(v) => update("dev", "version_prefer_for_playlist", v)}
                />
                <TextareaRow
                    label={t("vp_filter")}
                    desc={t("vp_filter_desc")}
                    value={cfg.version_filter}
                    placeholder={t("vp_filter_placeholder")}
                    collapsible
                    onCommit={(v) => update("playlist", "version_filter", v)}
                    validate={async (v) => {
                        if (!v.trim()) return null;
                        try {
                            await invoke("validate_regex", { pattern: v });
                            return { ok: true, text: t("vp_filter_valid") };
                        } catch (e) {
                            const detail = typeof e === "string" ? e : "";
                            return {
                                ok: false,
                                text: detail
                                    ? `${t("vp_filter_invalid")}: ${detail}`
                                    : t("vp_filter_invalid"),
                            };
                        }
                    }}
                />
            </div>
            <div className="settings-group-title">{t("vp_subtitle")}</div>
            <div className="settings-group">
                <TagListRow
                    gateKey="dev.subtitle_priority"
                    label={t("vp_sub_priority")}
                    desc={t("vp_sub_priority_desc")}
                    tags={cfg.subtitle_priority}
                    placeholder={t("vp_sub_priority_placeholder")}
                    onAdd={async (tag) => {
                        const ok = await update("dev", "subtitle_priority", [
                            ...cfg.subtitle_priority,
                            tag,
                        ]);
                        return ok
                            ? { accepted: true }
                            : { accepted: false, message: t("tag_add_failed") };
                    }}
                    onRemove={(i) =>
                        update(
                            "dev",
                            "subtitle_priority",
                            cfg.subtitle_priority.filter((_, j) => j !== i),
                        )
                    }
                    onReorder={(from, to) =>
                        update(
                            "dev",
                            "subtitle_priority",
                            reorder(cfg.subtitle_priority, from, to),
                        )
                    }
                />
                <TagListRow
                    gateKey="dev.sub_extract_priority"
                    label={t("vp_sub_extract")}
                    desc={t("vp_sub_extract_desc")}
                    tags={cfg.sub_extract_priority}
                    placeholder={t("vp_sub_extract_placeholder")}
                    onAdd={async (tag) => {
                        const ok = await update("dev", "sub_extract_priority", [
                            ...cfg.sub_extract_priority,
                            tag,
                        ]);
                        return ok
                            ? { accepted: true }
                            : { accepted: false, message: t("tag_add_failed") };
                    }}
                    onRemove={(i) =>
                        update(
                            "dev",
                            "sub_extract_priority",
                            cfg.sub_extract_priority.filter((_, j) => j !== i),
                        )
                    }
                    onReorder={(from, to) =>
                        update(
                            "dev",
                            "sub_extract_priority",
                            reorder(cfg.sub_extract_priority, from, to),
                        )
                    }
                />
            </div>
        </>
    );
}

export default VersionPreferSection;
