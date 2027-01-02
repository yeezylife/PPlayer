import { useState, useEffect, useRef } from "react";
import { useI18n } from "../../i18n";
import { SegmentedRow, ToggleRow } from "./rows";
import type { ConfigDto, UpdateFn } from "./types";

// ── Sync Records & Notifications ──────────────────────────────────────────────

function SyncRecordsSection({
    cfg,
    update,
    pendingSyncNotifyJump,
    onConsumeSyncNotifyJump,
    staticMotion,
}: {
    cfg: ConfigDto;
    update: UpdateFn;
    pendingSyncNotifyJump?: { seq: number } | null;
    onConsumeSyncNotifyJump?: (seq: number) => void;
    staticMotion: boolean;
}) {
    const t = useI18n();
    const notifyRowRef = useRef<HTMLDivElement>(null);
    const [highlightNotify, setHighlightNotify] = useState(false);
    const activateTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const highlightTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const handledSeqRef = useRef<number | null>(null);

    useEffect(() => {
        return () => {
            if (activateTimerRef.current) {
                clearTimeout(activateTimerRef.current);
                activateTimerRef.current = null;
                // If unmounted before activation fired (e.g. React StrictMode
                // dev remount), allow the remount to handle the pending jump.
                handledSeqRef.current = null;
            }
            if (highlightTimerRef.current) {
                clearTimeout(highlightTimerRef.current);
                highlightTimerRef.current = null;
            }
        };
    }, []);

    useEffect(() => {
        if (!pendingSyncNotifyJump) return;
        const seq = pendingSyncNotifyJump.seq;
        if (handledSeqRef.current === seq) return;
        handledSeqRef.current = seq;

        const row = notifyRowRef.current;
        if (row && typeof row.scrollIntoView === "function") {
            row.scrollIntoView({
                behavior: staticMotion ? "auto" : "smooth",
                block: "center",
            });
        }
        if (activateTimerRef.current) {
            clearTimeout(activateTimerRef.current);
        }
        if (highlightTimerRef.current) {
            clearTimeout(highlightTimerRef.current);
        }
        activateTimerRef.current = setTimeout(() => {
            activateTimerRef.current = null;
            setHighlightNotify(true);
            onConsumeSyncNotifyJump?.(seq);
        }, 0);
        highlightTimerRef.current = setTimeout(() => {
            setHighlightNotify(false);
            highlightTimerRef.current = null;
        }, 1600);
    }, [pendingSyncNotifyJump, onConsumeSyncNotifyJump, staticMotion]);

    return (
        <>
            <div className="settings-group-title" style={{ marginTop: 0 }}>
                {t("sys_notifications")}
            </div>
            <div className="settings-group">
                <SegmentedRow
                    rowRef={notifyRowRef}
                    highlighted={highlightNotify}
                    label={t("sys_sync_notify_mode")}
                    desc={t("sys_sync_notify_mode_desc")}
                    value={cfg.sync_notify_mode || "failure_only"}
                    options={[
                        { value: "off", label: t("sys_sync_notify_off") },
                        {
                            value: "failure_only",
                            label: t("sys_sync_notify_failure_only"),
                        },
                        { value: "all", label: t("sys_sync_notify_all") },
                    ]}
                    onChange={(v) => void update("gui", "sync_notify_mode", v)}
                />
                {/* Local deviation: sync history is the local JSONL
                    store (display cap 20), always recorded; there is
                    no upstream persist/limit setting to expose. The
                    toggle kept here is the local playback history. */}
                <ToggleRow
                    label={t("sys_local_playback_history")}
                    desc={t("sys_local_playback_history_desc")}
                    checked={cfg.local_playback_history}
                    onChange={(v) => update("gui", "local_playback_history", v)}
                />
            </div>
        </>
    );
}

export default SyncRecordsSection;
