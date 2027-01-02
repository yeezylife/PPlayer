import { useI18n } from "../../i18n";
import { NumberRow, PlayerPathRow, SegmentedRow, SelectRow, ToggleRow } from "./rows";
import type { ConfigDto, UpdateFn } from "./types";

// ── Player ─────────────────────────────────────────────────────────────────────

function PlayerSection({
    cfg,
    update,
    addToast,
}: {
    cfg: ConfigDto;
    update: UpdateFn;
    addToast: (msg: string, err?: boolean) => void;
}) {
    const t = useI18n();

    const PLAYERS = [
        { value: "mpv", label: "mpv" },
        { value: "iina", label: "IINA (macOS)" },
        { value: "vlc", label: "VLC" },
        { value: "mpc-hc", label: "MPC-HC (Windows)" },
        { value: "potplayer", label: "PotPlayer (Windows)" },
        { value: "dandanplay", label: "弹弹Play" },
    ];

    return (
        <>
            <div className="settings-group">
                <SelectRow
                    label={t("pl_type")}
                    desc={t("pl_type_desc")}
                    value={cfg.player}
                    options={PLAYERS}
                    onChange={(v) => update("emby", "player", v)}
                />
                <PlayerPathRow
                    value={cfg.player_path}
                    onCommit={(v) => update("dev", "player_path", v || null)}
                    addToast={addToast}
                />
                <div className="settings-note">{t("pl_progress_support")}</div>
            </div>
            <div className="settings-group-title">{t("pl_startup")}</div>
            <div className="settings-group">
                <ToggleRow
                    label={t("pl_fullscreen")}
                    desc={t("pl_fullscreen_desc")}
                    checked={cfg.fullscreen}
                    onChange={(v) => update("emby", "fullscreen", v)}
                />
                <ToggleRow
                    label={t("pl_mute")}
                    desc={t("pl_mute_desc")}
                    checked={cfg.disable_audio}
                    onChange={(v) => update("emby", "disable_audio", v)}
                />
                <ToggleRow
                    label={t("pl_pretty_title")}
                    desc={t("pl_pretty_title_desc")}
                    checked={cfg.pretty_title}
                    onChange={(v) => update("dev", "pretty_title", v)}
                />
                <ToggleRow
                    label={t("pl_kill_start")}
                    desc={t("pl_kill_start_desc")}
                    checked={cfg.kill_process_at_start}
                    onChange={(v) => update("dev", "kill_process_at_start", v)}
                />
            </div>
            <div className="settings-group-title">{t("pl_playback")}</div>
            <div className="settings-group">
                <NumberRow
                    label={t("pl_completion_percent")}
                    desc={t("pl_completion_percent_desc")}
                    value={cfg.completion_percent ?? 90}
                    min={1}
                    max={100}
                    unit="%"
                    onCommit={(v) => update("dev", "completion_percent", v)}
                    onClamp={() => addToast(t("pl_completion_percent_invalid"), true)}
                />
                <NumberRow
                    label={t("pl_resume_rewind_sec")}
                    desc={t("pl_resume_rewind_sec_desc")}
                    value={cfg.resume_rewind_sec ?? 2}
                    min={0}
                    max={60}
                    unit="s"
                    onCommit={(v) => update("dev", "resume_rewind_sec", v)}
                    onClamp={() => addToast(t("pl_resume_rewind_sec_invalid"), true)}
                />
                <SegmentedRow
                    label={t("pl_chapters_priority")}
                    desc={t("pl_chapters_priority_desc")}
                    value={cfg.chapters_priority || "fallback"}
                    options={[
                        { value: "fallback", label: t("pl_chapters_priority_fallback") },
                        { value: "override", label: t("pl_chapters_priority_override") },
                        { value: "off", label: t("pl_chapters_priority_off") },
                    ]}
                    onChange={(v) => update("dev", "chapters_priority", v)}
                />
            </div>
            <div className="settings-group-title">{t("pl_playlist")}</div>
            <div className="settings-group">
                <NumberRow
                    label={t("vp_max_eps")}
                    desc={t("vp_max_eps_desc")}
                    value={cfg.item_limit}
                    min={0}
                    unit={(count) => t("unit_eps", { count })}
                    onCommit={(v) => update("playlist", "item_limit", v)}
                />
            </div>
        </>
    );
}

export default PlayerSection;
