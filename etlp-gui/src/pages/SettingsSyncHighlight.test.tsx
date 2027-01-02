// @vitest-environment jsdom
import { StrictMode, act, useCallback, useState } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { I18nProvider } from "../i18n/provider";
import { loadDisplay } from "../display";
import Settings from "./Settings";

const invokeMock = vi.fn();

vi.mock("@tauri-apps/api/core", () => ({
    invoke: (...args: unknown[]) => invokeMock(...args),
}));

vi.mock("@tauri-apps/api/event", () => ({
    listen: vi.fn().mockResolvedValue(() => {}),
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
    open: vi.fn(),
}));

vi.mock("@tauri-apps/plugin-opener", () => ({
    openUrl: vi.fn(),
}));

const STUB_CONFIG = {
    listen_port: 58000,
    player: "mpv",
    fullscreen: false,
    disable_audio: false,
    player_path: "",
    mix_log: true,
    log_level: "info",
    log_max_size_mb: 50,
    log_max_files: 7,
    kill_process_at_start: false,
    proxy_http: "",
    proxy_https: "",
    proxy_enabled: false,
    skip_certificate_verify: false,
    redirect_check_host: [],
    version_prefer: [],
    subtitle_priority: [],
    sub_extract_priority: [],
    pretty_title: true,
    version_prefer_for_playlist: true,
    disable_progress_report: false,
    completion_percent: 90,
    resume_rewind_sec: 0,
    chapters_priority: "fallback",
    item_limit: 0,
    version_filter: "",
    speed_limit_mb: 0,
    download_dir: "",
    silent_start: true,
    check_update: true,
    update_channel: "stable",
    sync_notify_mode: "failure_only",
    persist_recent_syncs: true,
    recent_sync_limit: 100,
    trakt_client_id: "",
    trakt_client_secret: "",
    trakt_user_name: "",
    trakt_enabled: false,
    trakt_enable_host: ".",
    trakt_allow_duplicate: false,
    trakt_duplicate_throttle_secs: 600,
    trakt_token_present: false,
    bangumi_access_token: "",
    bangumi_enabled: false,
    bangumi_enable_host: ".",
    bangumi_username: "",
    bangumi_private: false,
    bangumi_genres: "",
    bangumi_subject_map: "",
    bangumi_mark_watching: false,
    bangumi_auto_mark_subject_watched: false,
    bangumi_history_follow_media_server: false,
    bangumi_allow_duplicate: false,
    bangumi_duplicate_throttle_secs: 600,
    bangumi_date_preference: "emby",
    tmdb_api_key: "",
    config_path: "config.toml",
};

const noopUpdateInstall = {
    downloading: false,
    error: null,
    startInstall: vi.fn().mockResolvedValue(undefined),
};

describe("Settings SyncRecordsSection jump highlight", () => {
    let container: HTMLDivElement;

    beforeEach(() => {
        (
            globalThis as unknown as { IS_REACT_ACT_ENVIRONMENT?: boolean }
        ).IS_REACT_ACT_ENVIRONMENT = true;
        vi.useFakeTimers();
        invokeMock.mockReset();
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") return Promise.resolve(STUB_CONFIG);
            if (cmd === "get_autostart") return Promise.resolve(false);
            return Promise.resolve(null);
        });
        container = document.createElement("div");
        document.body.appendChild(container);
    });

    afterEach(() => {
        vi.useRealTimers();
        container.remove();
    });

    it("highlights the sync notification row after async config load under StrictMode and clears after 1600ms", async () => {
        const consumed: number[] = [];

        function Host() {
            const [jump, setJump] = useState<{ seq: number } | null>({ seq: 1 });
            const handleConsume = useCallback((seq: number) => {
                consumed.push(seq);
                setJump((cur) => (cur?.seq === seq ? null : cur));
            }, []);
            return (
                <I18nProvider lang="zh-CN">
                    <Settings
                        section="sync-records"
                        addToast={() => {}}
                        display={loadDisplay()}
                        onDisplayChange={() => {}}
                        onAbout={() => {}}
                        updateInstall={noopUpdateInstall}
                        pendingSyncNotifyJump={jump}
                        onConsumeSyncNotifyJump={handleConsume}
                        staticMotion
                    />
                </I18nProvider>
            );
        }

        const root = createRoot(container);
        await act(async () => {
            root.render(
                <StrictMode>
                    <Host />
                </StrictMode>,
            );
        });

        // Flush config loading timer (0ms) + async invoke promises.
        await act(async () => {
            vi.advanceTimersByTime(10);
            await Promise.resolve();
            await Promise.resolve();
        });

        // Flush activation macrotask (0ms).
        await act(async () => {
            vi.advanceTimersByTime(10);
        });

        expect(consumed).toEqual([1]);
        expect(container.querySelector(".row.is-highlight")).not.toBeNull();

        // Highlight clears after ~1600ms.
        await act(async () => {
            vi.advanceTimersByTime(1600);
        });
        expect(container.querySelector(".row.is-highlight")).toBeNull();

        await act(async () => {
            root.unmount();
        });
    });
});
