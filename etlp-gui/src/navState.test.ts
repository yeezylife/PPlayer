import { describe, expect, it } from "vitest";
import {
    DEFAULTS_SUB,
    LEGACY_LAST_TAB_KEY,
    NAV_STATE_KEY,
    loadNavState,
    migrateLegacyTab,
    resolveLogSource,
} from "./navState";

function memoryStorage(entries: Record<string, string>): Pick<Storage, "getItem"> {
    return {
        getItem: (key: string) => (key in entries ? entries[key] : null),
    };
}

describe("navState migration", () => {
    it("defaults fresh installs to overview with valid default sub-tabs", () => {
        expect(loadNavState(memoryStorage({}))).toEqual({
            section: "overview",
            subs: { ...DEFAULTS_SUB },
        });
    });

    it("preserves existing prefs sub-tabs (system, network, config) and migrates download -> network", () => {
        for (const sub of ["system", "network", "config"] as const) {
            const state = loadNavState(
                memoryStorage({
                    [NAV_STATE_KEY]: JSON.stringify({
                        section: "prefs",
                        subs: { prefs: sub },
                    }),
                }),
            );
            expect(state.section).toBe("prefs");
            expect(state.subs.prefs).toBe(sub);
        }

        const migratedDownload = loadNavState(
            memoryStorage({
                [NAV_STATE_KEY]: JSON.stringify({
                    section: "prefs",
                    subs: { prefs: "download" },
                }),
            }),
        );
        expect(migratedDownload.section).toBe("prefs");
        expect(migratedDownload.subs.prefs).toBe("network");
    });

    it("migrates legacy etlp-last-tab leaf ids onto valid sections and sub-tabs", () => {
        expect(migrateLegacyTab("download")).toEqual({
            section: "prefs",
            sub: "network",
        });
        expect(migrateLegacyTab("system")).toEqual({
            section: "prefs",
            sub: "system",
        });
        expect(migrateLegacyTab("network")).toEqual({
            section: "prefs",
            sub: "network",
        });
        expect(migrateLegacyTab("config")).toEqual({
            section: "prefs",
            sub: "config",
        });

        const loaded = loadNavState(memoryStorage({ [LEGACY_LAST_TAB_KEY]: "download" }));
        expect(loaded.section).toBe("prefs");
        expect(loaded.subs.prefs).toBe("network");
    });

    it("supports new sub-tabs (appearance, sync records, log settings) and falls back on unknown ids", () => {
        const loaded = loadNavState(
            memoryStorage({
                [NAV_STATE_KEY]: JSON.stringify({
                    section: "sync",
                    subs: {
                        sync: "records",
                        logs: "settings",
                        prefs: "appearance",
                        play: "nonexistent",
                    },
                }),
            }),
        );
        expect(loaded.section).toBe("sync");
        expect(loaded.subs.sync).toBe("records");
        expect(loaded.subs.logs).toBe("settings");
        expect(loaded.subs.prefs).toBe("appearance");
        expect(loaded.subs.play).toBe("player");
    });
});

describe("resolveLogSource", () => {
    it("only app/mpv sub-pages switch the source; settings retains it", () => {
        expect(resolveLogSource("app", "mpv")).toBe("app");
        expect(resolveLogSource("mpv", "app")).toBe("mpv");
        // Entering Log Settings from mpv must not flip the
        // viewer to app (buffer-destroying source change), and
        // returning must not flip it back.
        expect(resolveLogSource("settings", "mpv")).toBe("mpv");
        expect(resolveLogSource("settings", "app")).toBe("app");
        expect(resolveLogSource(undefined, "mpv")).toBe("mpv");
    });
});
