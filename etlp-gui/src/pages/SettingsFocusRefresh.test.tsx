// @vitest-environment jsdom
import { act, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { loadDisplay } from "../display";
import { I18nProvider } from "../i18n/provider";
import Settings, { type SectionTab } from "./Settings";
import {
    clearConfigSnapshotStale,
    configSnapshotGeneration,
    isConfigSnapshotStale,
    suppressNextFocusRegainStale,
    useConfigSnapshotStaleRecorder,
} from "./settings/gatePlumbing";

const { invokeMock, focusHolder } = vi.hoisted(() => ({
    invokeMock: vi.fn(),
    focusHolder: {
        cb: null as ((event: { payload: boolean }) => void) | null,
    },
}));

vi.mock("@tauri-apps/api/core", () => ({
    invoke: (...args: unknown[]) => invokeMock(...args),
}));

vi.mock("@tauri-apps/api/event", () => ({
    listen: vi.fn().mockResolvedValue(() => {}),
}));

vi.mock("@tauri-apps/api/window", () => ({
    getCurrentWindow: () => ({
        isFocused: () => Promise.resolve(true),
        isMinimized: () => Promise.resolve(false),
        onFocusChanged: (cb: (event: { payload: boolean }) => void) => {
            focusHolder.cb = cb;
            return Promise.resolve(() => {});
        },
        onResized: () => Promise.resolve(() => {}),
        onMoved: () => Promise.resolve(() => {}),
    }),
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
    open: vi.fn(),
}));

vi.mock("@tauri-apps/plugin-opener", () => ({
    openUrl: vi.fn(),
}));

const noopUpdateInstall = {
    downloading: false,
    error: null,
    startInstall: vi.fn().mockResolvedValue(undefined),
};

/**
 * The resident half of the app shell: `AppInner` stays mounted
 * across Overview/Logs/Settings navigation and records focus
 * regains there, while Settings unmounts. Tests render Settings
 * inside this so a focus cycle exercises the production
 * recording path, and can swap Settings out (Overview) without
 * losing the recorder.
 */
function ResidentShell({ children }: { children: ReactNode }) {
    useConfigSnapshotStaleRecorder();
    return <>{children}</>;
}

function stubConfig(fullscreen: boolean) {
    return {
        player: "mpv",
        player_path: "/old/mpv",
        fullscreen,
        disable_audio: false,
        pretty_title: true,
        kill_process_at_start: false,
        completion_percent: 90,
        resume_rewind_sec: 2,
        chapters_priority: "fallback",
        item_limit: 0,
        proxy_http: "",
        proxy_https: "",
        proxy_enabled: false,
        skip_certificate_verify: false,
        redirect_check_host: [] as string[],
        download_dir: "/old/downloads",
        speed_limit_mb: 0,
    };
}

describe("Settings snapshot focus refresh", () => {
    let container: HTMLDivElement;
    let root: Root;
    let toasts: string[];

    beforeEach(() => {
        Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
        vi.useFakeTimers();
        invokeMock.mockReset();
        focusHolder.cb = null;
        toasts = [];
        container = document.createElement("div");
        document.body.appendChild(container);
        root = createRoot(container);
    });

    afterEach(async () => {
        await act(async () => {
            root.unmount();
        });
        container.remove();
        vi.useRealTimers();
    });

    function renderSection(section: SectionTab) {
        return act(async () => {
            root.render(
                <I18nProvider lang="zh-CN">
                    <ResidentShell>
                        <Settings
                            section={section}
                            addToast={(msg) => toasts.push(msg)}
                            display={loadDisplay()}
                            onDisplayChange={() => {}}
                            onAbout={() => {}}
                            updateInstall={noopUpdateInstall}
                            staticMotion
                        />
                    </ResidentShell>
                </I18nProvider>,
            );
        });
    }

    /** Navigate to Overview: Settings unmounts, the resident shell stays. */
    function renderOverview() {
        return act(async () => {
            root.render(
                <I18nProvider lang="zh-CN">
                    <ResidentShell>
                        <div>overview</div>
                    </ResidentShell>
                </I18nProvider>,
            );
        });
    }

    async function flushLoad() {
        await act(async () => {
            vi.advanceTimersByTime(10);
            await Promise.resolve();
            await Promise.resolve();
            await Promise.resolve();
        });
    }

    async function focusCycle() {
        await act(async () => {
            focusHolder.cb?.({ payload: false });
        });
        await act(async () => {
            focusHolder.cb?.({ payload: true });
        });
    }

    function fullscreenToggle(): HTMLInputElement {
        const rows = Array.from(container.querySelectorAll<HTMLElement>(".row"));
        const row = rows.find((r) => r.textContent?.includes("全屏"));
        const toggle = row?.querySelector<HTMLInputElement>("input[type='checkbox']");
        if (!toggle) throw new Error("fullscreen toggle not found");
        return toggle;
    }

    function calls(cmd: string) {
        return invokeMock.mock.calls.filter((c) => c[0] === cmd);
    }

    it("hand edit during Appearance reloads on section entry and blocks stale writes", async () => {
        let resolveSecondLoad!: (cfg: unknown) => void;
        let getConfigCount = 0;
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") {
                getConfigCount += 1;
                if (getConfigCount === 1) {
                    return Promise.resolve(stubConfig(false));
                }
                return new Promise((resolve) => {
                    resolveSecondLoad = resolve;
                });
            }
            if (cmd === "get_autostart") return Promise.resolve(false);
            if (cmd === "list_system_fonts") return Promise.resolve([]);
            return Promise.resolve(null);
        });

        await renderSection("player");
        await flushLoad();
        expect(getConfigCount).toBe(1);
        expect(fullscreenToggle().checked).toBe(false);

        // Hand-edit config.toml while on Appearance: no config load
        // there (broken config must not block/toast on Appearance),
        // but staleness is recorded.
        await renderSection("appearance");
        await flushLoad();
        await focusCycle();
        await flushLoad();
        expect(getConfigCount).toBe(1);

        // Entering a config-backed section reloads instead of
        // reusing the pre-edit snapshot.
        await renderSection("player");
        await flushLoad();
        expect(getConfigCount).toBe(2);
        expect(fullscreenToggle().checked).toBe(false);

        // A write against the still-stale snapshot refuses instead
        // of landing a value derived from the pre-edit table.
        await act(async () => {
            fullscreenToggle().click();
        });
        expect(calls("update_config_field")).toHaveLength(0);
        expect(toasts.length).toBeGreaterThan(0);

        // The reload lands with the hand-edited value; writes work
        // against the fresh snapshot again.
        await act(async () => {
            resolveSecondLoad(stubConfig(true));
            await Promise.resolve();
            await Promise.resolve();
        });
        expect(fullscreenToggle().checked).toBe(true);
        await act(async () => {
            fullscreenToggle().click();
            await Promise.resolve();
            await Promise.resolve();
        });
        expect(calls("update_config_field")).toHaveLength(1);
        expect(calls("update_config_field")[0][1]).toMatchObject({
            section: "emby",
            key: "fullscreen",
            value: false,
        });
    });

    it("focus regain on a config section reloads immediately", async () => {
        let fullscreen = false;
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") {
                return Promise.resolve(stubConfig(fullscreen));
            }
            if (cmd === "get_autostart") return Promise.resolve(false);
            return Promise.resolve(null);
        });

        await renderSection("player");
        await flushLoad();
        expect(fullscreenToggle().checked).toBe(false);

        fullscreen = true;
        await focusCycle();
        await flushLoad();
        expect(calls("get_config")).toHaveLength(2);
        expect(fullscreenToggle().checked).toBe(true);
    });

    it("write queued before a focus regain refuses when it executes after it", async () => {
        let resolvePatch!: () => void;
        let patchCount = 0;
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") {
                return Promise.resolve(stubConfig(false));
            }
            if (cmd === "get_autostart") return Promise.resolve(false);
            if (cmd === "update_config_field") {
                patchCount += 1;
                if (patchCount === 1) {
                    return new Promise<void>((resolve) => {
                        resolvePatch = resolve;
                    });
                }
                return Promise.resolve(null);
            }
            return Promise.resolve(null);
        });

        await renderSection("player");
        await flushLoad();

        // First toggle patches (in flight); second toggle queues
        // behind it on the per-field chain with a value captured
        // from the pre-edit snapshot.
        await act(async () => {
            fullscreenToggle().click();
        });
        await act(async () => {
            fullscreenToggle().click();
        });
        expect(patchCount).toBe(1);

        // Focus cycle (hand edit) lands while the second write is
        // still queued; the reload it triggers may settle first,
        // but it cannot re-derive the queued value.
        await focusCycle();
        await flushLoad();

        await act(async () => {
            resolvePatch();
            await Promise.resolve();
            await Promise.resolve();
            await Promise.resolve();
        });

        // The queued write refused instead of landing.
        expect(patchCount).toBe(1);
        expect(toasts.length).toBeGreaterThan(0);
    });

    it("focus regain during the initial load supersedes the pre-edit read", async () => {
        const resolvers: Array<(cfg: unknown) => void> = [];
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") {
                return new Promise((resolve) => {
                    resolvers.push(resolve);
                });
            }
            if (cmd === "get_autostart") return Promise.resolve(false);
            return Promise.resolve(null);
        });

        await renderSection("player");
        await flushLoad();
        expect(resolvers).toHaveLength(1);

        // Hand edit + refocus before the first read lands: a
        // superseding load starts after the regain.
        await focusCycle();
        await flushLoad();
        expect(resolvers).toHaveLength(2);

        await act(async () => {
            resolvers[1](stubConfig(true));
            await Promise.resolve();
            await Promise.resolve();
        });
        expect(fullscreenToggle().checked).toBe(true);

        // The pre-edit read landing late must not resurrect the
        // old snapshot or re-stale the fresh one.
        await act(async () => {
            resolvers[0](stubConfig(false));
            await Promise.resolve();
            await Promise.resolve();
        });
        expect(fullscreenToggle().checked).toBe(true);
        await act(async () => {
            fullscreenToggle().click();
            await Promise.resolve();
            await Promise.resolve();
        });
        expect(calls("update_config_field")).toHaveLength(1);
    });

    it("config broken by a hand edit on Appearance errors on entry, retry recovers", async () => {
        let broken = false;
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") {
                return broken
                    ? Promise.reject("invalid config")
                    : Promise.resolve(stubConfig(true));
            }
            if (cmd === "get_autostart") return Promise.resolve(false);
            if (cmd === "list_system_fonts") return Promise.resolve([]);
            return Promise.resolve(null);
        });

        await renderSection("player");
        await flushLoad();
        expect(fullscreenToggle().checked).toBe(true);

        await renderSection("appearance");
        broken = true;
        await focusCycle();
        await flushLoad();
        // Appearance itself never loads or errors.
        expect(calls("get_config")).toHaveLength(1);

        await renderSection("player");
        await flushLoad();
        expect(calls("get_config")).toHaveLength(2);
        expect(container.textContent).toContain("invalid config");

        broken = false;
        const retry = Array.from(
            container.querySelectorAll<HTMLButtonElement>("button"),
        ).find((b) => b.textContent?.trim());
        await act(async () => {
            retry?.click();
            await Promise.resolve();
            await Promise.resolve();
        });
        expect(fullscreenToggle().checked).toBe(true);
    });

    // ── Gated async derivations vs hand edits ─────────────────────
    // A gated writer derives its whole-table value when it takes
    // its gate, before the async gap (import fetch, mapping
    // validation). A hand edit during that gap reloads and clears
    // staleness, but must still condemn the derived value:
    // capturing the generation at update() enqueue time (after
    // the reload) would land the pre-edit table over the edit.

    function stubBangumiConfig(subjectMap: string[]) {
        return {
            bangumi_enabled: true,
            bangumi_username: "user",
            bangumi_access_token: "token",
            bangumi_enable_host: ".",
            bangumi_private: false,
            bangumi_auto_mark_subject_watched: false,
            bangumi_mark_watching: false,
            bangumi_history_follow_media_server: false,
            bangumi_date_preference: "emby",
            bangumi_genres: "",
            bangumi_allow_duplicate: false,
            bangumi_duplicate_throttle_secs: 0,
            bangumi_subject_map: subjectMap,
            tmdb_api_key: "",
        };
    }

    function buttonByText(text: string): HTMLButtonElement {
        const button = Array.from(
            container.querySelectorAll<HTMLButtonElement>("button"),
        ).find((b) => b.textContent?.trim() === text);
        if (!button) throw new Error(`button ${text} not found`);
        return button;
    }

    async function setInputValue(input: HTMLInputElement, value: string) {
        const setter = Object.getOwnPropertyDescriptor(
            HTMLInputElement.prototype,
            "value",
        )?.set;
        await act(async () => {
            setter?.call(input, value);
            input.dispatchEvent(new Event("input", { bubbles: true }));
        });
    }

    async function flushPromises() {
        await act(async () => {
            for (let i = 0; i < 8; i += 1) await Promise.resolve();
        });
    }

    it("subject-map URL import derived before a hand edit refuses after its reload", async () => {
        let currentMap = ["old -> entry"];
        let resolveImport!: (result: unknown) => void;
        let importCount = 0;
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") {
                return Promise.resolve(stubBangumiConfig(currentMap));
            }
            if (cmd === "get_autostart") return Promise.resolve(false);
            if (cmd === "import_bangumi_map_url") {
                importCount += 1;
                if (importCount === 1) {
                    return new Promise((resolve) => {
                        resolveImport = resolve;
                    });
                }
                return Promise.resolve({
                    subject_map: ["hand -> edited", "imported -> entry"],
                    added: 1,
                    replaced: 0,
                });
            }
            return Promise.resolve(null);
        });

        await renderSection("bangumi");
        await flushLoad();

        // Start the import: gate taken, backend merging against
        // the pre-edit table, fetch still in flight.
        await act(async () => {
            buttonByText("从 URL 导入").click();
        });
        const urlInput = container.querySelector<HTMLInputElement>(".map-url-input");
        if (!urlInput) throw new Error("url input not found");
        await setInputValue(urlInput, "https://example.com/map.json");
        await act(async () => {
            buttonByText("导入").click();
        });
        expect(importCount).toBe(1);

        // Hand edit + refocus: the reload lands the edited table
        // and clears staleness while the import is still fetching.
        currentMap = ["hand -> edited"];
        await focusCycle();
        await flushLoad();
        await flushPromises();

        // The import lands with its pre-edit merged table: it must
        // refuse instead of overwriting the hand edit.
        await act(async () => {
            resolveImport({
                subject_map: ["old -> entry", "imported -> entry"],
                added: 1,
                replaced: 0,
            });
        });
        await flushPromises();
        expect(calls("update_config_field")).toHaveLength(0);
        expect(toasts.length).toBeGreaterThan(0);

        // Retry against the fresh snapshot writes normally (gate
        // not wedged, URL input retained).
        await act(async () => {
            buttonByText("导入").click();
        });
        await flushPromises();
        expect(calls("update_config_field")).toHaveLength(1);
        expect(calls("update_config_field")[0][1]).toMatchObject({
            section: "bangumi",
            key: "subject_map",
            value: ["hand -> edited", "imported -> entry"],
        });
    });

    it("subject-map add validating across a hand edit refuses, retry re-derives", async () => {
        let currentMap = ["old -> entry"];
        let resolveValidate!: (canonical: string) => void;
        let validateCount = 0;
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") {
                return Promise.resolve(stubBangumiConfig(currentMap));
            }
            if (cmd === "get_autostart") return Promise.resolve(false);
            if (cmd === "validate_bangumi_mapping") {
                validateCount += 1;
                if (validateCount === 1) {
                    return new Promise((resolve) => {
                        resolveValidate = resolve;
                    });
                }
                return Promise.resolve("new -> entry");
            }
            return Promise.resolve(null);
        });

        await renderSection("bangumi");
        await flushLoad();
        const header = container.querySelector<HTMLElement>(".map-group-header");
        if (!header) throw new Error("map group header not found");
        await act(async () => {
            header.click();
        });
        const addInput = container.querySelector<HTMLInputElement>(".map-add input");
        if (!addInput) throw new Error("map add input not found");
        await setInputValue(addInput, "new -> entry");
        await act(async () => {
            buttonByText("检查并添加").click();
        });
        expect(validateCount).toBe(1);

        // Hand edit + reload while validation is in flight.
        currentMap = ["hand -> edited"];
        await focusCycle();
        await flushLoad();
        await flushPromises();

        await act(async () => {
            resolveValidate("new -> entry");
        });
        await flushPromises();
        // The whole table built from the pre-edit snapshot must
        // not land; the typed input is retained for a retry.
        expect(calls("update_config_field")).toHaveLength(0);
        expect(addInput.value).toBe("new -> entry");

        await act(async () => {
            buttonByText("检查并添加").click();
        });
        await flushPromises();
        expect(calls("update_config_field")).toHaveLength(1);
        expect(calls("update_config_field")[0][1]).toMatchObject({
            section: "bangumi",
            key: "subject_map",
            value: ["hand -> edited", "new -> entry"],
        });
    });

    it("subject-map import started while already stale refuses after the reload", async () => {
        let currentMap = ["old -> entry"];
        let resolveImport!: (result: unknown) => void;
        let resolveReload!: (cfg: unknown) => void;
        let getConfigCount = 0;
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") {
                getConfigCount += 1;
                if (getConfigCount === 1) {
                    return Promise.resolve(stubBangumiConfig(currentMap));
                }
                return new Promise((resolve) => {
                    resolveReload = resolve;
                });
            }
            if (cmd === "get_autostart") return Promise.resolve(false);
            if (cmd === "import_bangumi_map_url") {
                return new Promise((resolve) => {
                    resolveImport = resolve;
                });
            }
            return Promise.resolve(null);
        });

        await renderSection("bangumi");
        await flushLoad();
        await act(async () => {
            buttonByText("从 URL 导入").click();
        });
        const urlInput = container.querySelector<HTMLInputElement>(".map-url-input");
        if (!urlInput) throw new Error("url input not found");
        await setInputValue(urlInput, "https://example.com/map.json");

        // Hand edit + refocus, reload still in flight (snapshot
        // known-stale): starting the import now derives from the
        // pre-edit snapshot, so its write must refuse even though
        // the generation already moved before it started.
        currentMap = ["hand -> edited"];
        await focusCycle();
        await flushLoad();
        await act(async () => {
            buttonByText("导入").click();
        });
        await act(async () => {
            resolveReload(stubBangumiConfig(currentMap));
        });
        await flushPromises();
        await act(async () => {
            resolveImport({
                subject_map: ["old -> entry", "imported -> entry"],
                added: 1,
                replaced: 0,
            });
        });
        await flushPromises();
        expect(calls("update_config_field")).toHaveLength(0);
        expect(toasts.length).toBeGreaterThan(0);
    });
    // ── Resident recording: regain while Settings is unmounted ──
    // Settings unmounts on Overview; a derivation it started
    // keeps running. The regain that condemns it is recorded by
    // the resident shell (AppInner in production), so returning
    // to Settings and reloading does not resurrect the pre-edit
    // value when the derivation finally settles.

    async function startSubjectMapImport() {
        await act(async () => {
            buttonByText("从 URL 导入").click();
        });
        const urlInput = container.querySelector<HTMLInputElement>(".map-url-input");
        if (!urlInput) throw new Error("url input not found");
        await setInputValue(urlInput, "https://example.com/map.json");
        await act(async () => {
            buttonByText("导入").click();
        });
    }

    it("import derived before unmount refuses after a regain on Overview and remount reload", async () => {
        let currentMap = ["old -> entry"];
        let resolveImport!: (result: unknown) => void;
        let importCount = 0;
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") {
                return Promise.resolve(stubBangumiConfig(currentMap));
            }
            if (cmd === "get_autostart") return Promise.resolve(false);
            if (cmd === "import_bangumi_map_url") {
                importCount += 1;
                if (importCount === 1) {
                    return new Promise((resolve) => {
                        resolveImport = resolve;
                    });
                }
                return Promise.resolve({
                    subject_map: ["hand -> edited", "imported -> entry"],
                    added: 1,
                    replaced: 0,
                });
            }
            return Promise.resolve(null);
        });

        await renderSection("bangumi");
        await flushLoad();
        await startSubjectMapImport();
        expect(importCount).toBe(1);

        // Navigate to Overview (Settings unmounts, import still
        // fetching), hand-edit config.toml in an external editor,
        // and Alt-Tab back: the regain is recorded by the
        // resident shell even though no Settings mount observes it.
        await renderOverview();
        currentMap = ["hand -> edited"];
        await focusCycle();
        await flushLoad();

        // Returning to Settings reloads the edited table and
        // clears staleness — but cannot re-derive the import.
        await renderSection("bangumi");
        await flushLoad();
        await flushPromises();

        await act(async () => {
            resolveImport({
                subject_map: ["old -> entry", "imported -> entry"],
                added: 1,
                replaced: 0,
            });
        });
        await flushPromises();
        expect(calls("update_config_field")).toHaveLength(0);
        expect(toasts.length).toBeGreaterThan(0);

        // The settle reload after the refused write does not
        // wedge the gate: a fresh import against the edited
        // snapshot writes normally.
        await startSubjectMapImport();
        await flushPromises();
        expect(calls("update_config_field")).toHaveLength(1);
        expect(calls("update_config_field")[0][1]).toMatchObject({
            section: "bangumi",
            key: "subject_map",
            value: ["hand -> edited", "imported -> entry"],
        });
    });

    it("import derived before a remount refuses after a regain on the remounted section", async () => {
        let currentMap = ["old -> entry"];
        let resolveImport!: (result: unknown) => void;
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") {
                return Promise.resolve(stubBangumiConfig(currentMap));
            }
            if (cmd === "get_autostart") return Promise.resolve(false);
            if (cmd === "import_bangumi_map_url") {
                return new Promise((resolve) => {
                    resolveImport = resolve;
                });
            }
            return Promise.resolve(null);
        });

        await renderSection("bangumi");
        await flushLoad();
        await startSubjectMapImport();

        // Navigation roundtrip mid-import: the remounted section
        // observes the previous mount's gate and reloads on entry.
        await renderOverview();
        await renderSection("bangumi");
        await flushLoad();
        await flushPromises();

        // Hand edit + regain on the remounted section; its reload
        // lands the edited table while the old import still flies.
        currentMap = ["hand -> edited"];
        await focusCycle();
        await flushLoad();
        await flushPromises();

        await act(async () => {
            resolveImport({
                subject_map: ["old -> entry", "imported -> entry"],
                added: 1,
                replaced: 0,
            });
        });
        await flushPromises();
        expect(calls("update_config_field")).toHaveLength(0);
        expect(toasts.length).toBeGreaterThan(0);
    });
    function stubVersionPreferConfig(tags: string[]) {
        return {
            version_prefer: tags,
            version_prefer_for_playlist: false,
            version_filter: "",
            subtitle_priority: [],
            sub_extract_priority: [],
        };
    }

    async function addVersionPreferTag(tag: string) {
        const addBtn = container.querySelector<HTMLButtonElement>(".tag-add-btn");
        if (!addBtn) throw new Error("tag add button not found");
        await act(async () => {
            addBtn.click();
        });
        const input = container.querySelector<HTMLInputElement>(".tag-inline-input");
        if (!input) throw new Error("tag inline input not found");
        await setInputValue(input, tag);
        await act(async () => {
            input.dispatchEvent(
                new KeyboardEvent("keydown", { key: "Enter", bubbles: true }),
            );
        });
        await flushPromises();
        return input;
    }

    it("tag add against a stale snapshot refuses and retains input, retry appends to the hand-edited list", async () => {
        let resolveReload!: (cfg: unknown) => void;
        let getConfigCount = 0;
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") {
                getConfigCount += 1;
                if (getConfigCount === 1) {
                    return Promise.resolve(stubVersionPreferConfig(["old"]));
                }
                if (getConfigCount === 2) {
                    return new Promise((resolve) => {
                        resolveReload = resolve;
                    });
                }
                // The refused add's gate release settles during
                // the reload, so the load re-reads past it; that
                // re-read sees the hand-edited list.
                return Promise.resolve(stubVersionPreferConfig(["hand"]));
            }
            if (cmd === "get_autostart") return Promise.resolve(false);
            return Promise.resolve(null);
        });

        await renderSection("version-prefer");
        await flushLoad();

        // Hand edit + regain, reload still in flight: the whole
        // next list would be built from the pre-edit snapshot.
        await focusCycle();
        await flushLoad();
        const input = await addVersionPreferTag("new");
        expect(calls("update_config_field")).toHaveLength(0);
        expect(input.value).toBe("new");
        expect(container.textContent).toContain("保存失败");

        // Reload lands the hand-edited list; the retained input
        // retries against it instead of resurrecting ["old"].
        await act(async () => {
            resolveReload(stubVersionPreferConfig(["hand"]));
        });
        await flushPromises();
        await act(async () => {
            input.dispatchEvent(
                new KeyboardEvent("keydown", { key: "Enter", bubbles: true }),
            );
        });
        await flushPromises();
        expect(calls("update_config_field")).toHaveLength(1);
        expect(calls("update_config_field")[0][1]).toMatchObject({
            section: "dev",
            key: "version_prefer",
            value: ["hand", "new"],
        });
    });

    it("hand edit while on Overview reloads on remount and tag add appends to the edited list", async () => {
        let currentTags = ["old"];
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") {
                return Promise.resolve(stubVersionPreferConfig(currentTags));
            }
            if (cmd === "get_autostart") return Promise.resolve(false);
            return Promise.resolve(null);
        });

        await renderSection("version-prefer");
        await flushLoad();
        expect(container.textContent).toContain("old");

        await renderOverview();
        currentTags = ["hand"];
        await focusCycle();
        await flushLoad();

        await renderSection("version-prefer");
        await flushLoad();
        await flushPromises();
        expect(container.textContent).toContain("hand");
        expect(container.textContent).not.toContain("old");

        await addVersionPreferTag("new");
        expect(calls("update_config_field")).toHaveLength(1);
        expect(calls("update_config_field")[0][1]).toMatchObject({
            section: "dev",
            key: "version_prefer",
            value: ["hand", "new"],
        });
    });
    function stubTraktConfig(clientId: string) {
        return {
            trakt_enabled: true,
            trakt_client_id: clientId,
            trakt_client_secret: "old-secret",
            trakt_enable_host: ".",
            trakt_allow_duplicate: false,
            trakt_duplicate_throttle_secs: 0,
            trakt_token_present: false,
        };
    }

    function stubTraktAccountStatus() {
        return {
            has_builtin_client_id: true,
            using_custom_client_id: true,
            has_effective_client_id: true,
            authorized: false,
            username: null,
            pending_auth: null,
        };
    }

    async function openTraktAdvanced() {
        const header = Array.from(
            container.querySelectorAll<HTMLElement>("[role='button']"),
        ).find((el) => el.textContent?.includes("高级：使用自定义"));
        if (!header) throw new Error("trakt advanced header not found");
        await act(async () => {
            header.click();
        });
    }

    function traktCredentialInput(label: string): HTMLInputElement {
        const rows = Array.from(container.querySelectorAll<HTMLElement>(".row"));
        const row = rows.find((r) => r.textContent?.includes(label));
        const input = row?.querySelector<HTMLInputElement>("input");
        if (!input) throw new Error(`trakt input ${label} not found`);
        return input;
    }

    async function commitTraktCredential(label: string, value: string) {
        const input = traktCredentialInput(label);
        await setInputValue(input, value);
        await act(async () => {
            input.dispatchEvent(new FocusEvent("focusout", { bubbles: true }));
        });
        await flushPromises();
        return input;
    }

    it("queued Trakt switch clicked before a hand edit drops at drain instead of clearing the edited credentials", async () => {
        let currentClientId = "custom-id";
        let resolveSecretPatch!: () => void;
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") {
                return Promise.resolve(stubTraktConfig(currentClientId));
            }
            if (cmd === "get_autostart") return Promise.resolve(false);
            if (cmd === "get_trakt_account_status") {
                return Promise.resolve(stubTraktAccountStatus());
            }
            if (cmd === "update_config_field") {
                return new Promise<void>((resolve) => {
                    resolveSecretPatch = resolve;
                });
            }
            return Promise.resolve(null);
        });

        await renderSection("trakt");
        await flushLoad();
        await flushLoad();
        await flushPromises();
        await openTraktAdvanced();

        // Client-secret save in flight holds the credential gate;
        // the switch click queues behind it, stamped with the
        // pre-edit generation.
        await commitTraktCredential("应用密钥", "new-secret");
        expect(calls("update_config_field")).toHaveLength(1);
        await act(async () => {
            buttonByText("改用 Kiseki 内置登录").click();
        });
        await flushPromises();
        expect(container.textContent).toContain("已排队");

        // Hand edit + regain; the reload lands and clears
        // staleness while the secret save still flies.
        currentClientId = "hand-id";
        await focusCycle();
        await flushLoad();
        await flushPromises();

        // Secret save settles and the queue drains: the queued
        // switch intent predates the edit, so it drops with a
        // notice instead of clearing the hand-edited credentials.
        await act(async () => {
            resolveSecretPatch();
        });
        await flushPromises();
        await act(async () => {
            vi.advanceTimersByTime(10);
        });
        await flushPromises();
        expect(calls("switch_trakt_to_builtin")).toHaveLength(0);
        expect(toasts.some((msg) => msg.includes("已取消排队"))).toBe(true);

        // A fresh switch click against the edited snapshot runs.
        await act(async () => {
            buttonByText("改用 Kiseki 内置登录").click();
        });
        await flushPromises();
        expect(calls("switch_trakt_to_builtin")).toHaveLength(1);
    });
    it("Trakt client-id save waiting out a device flow refuses after a hand edit during the settle", async () => {
        let currentClientId = "custom-id";
        let resolveCancel!: () => void;
        // The backend reports the live flow as pending_auth; a
        // status read without it would (correctly) recover the
        // awaiting flow as lost and release its gate.
        let pendingAuth: unknown = null;
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") {
                return Promise.resolve(stubTraktConfig(currentClientId));
            }
            if (cmd === "get_autostart") return Promise.resolve(false);
            if (cmd === "get_trakt_account_status") {
                return Promise.resolve({
                    ...stubTraktAccountStatus(),
                    pending_auth: pendingAuth,
                });
            }
            if (cmd === "start_trakt_device_auth") {
                pendingAuth = {
                    epoch: 1,
                    user_code: "ABCD",
                    verification_url: "https://trakt.tv/activate",
                    activation_url: "https://trakt.tv/activate",
                    expires_at_ms: Date.now() + 600_000,
                };
                return Promise.resolve({
                    epoch: 1,
                    user_code: "ABCD",
                    verification_url: "https://trakt.tv/activate",
                    activation_url: "https://trakt.tv/activate",
                    expires_in: 600,
                    interval: 5,
                });
            }
            if (cmd === "cancel_trakt_device_auth") {
                return new Promise<void>((resolve) => {
                    resolveCancel = () => {
                        pendingAuth = null;
                        resolve();
                    };
                });
            }
            return Promise.resolve(null);
        });

        await renderSection("trakt");
        await flushLoad();
        await flushLoad();
        await flushPromises();

        // Device flow awaiting browser confirmation.
        await act(async () => {
            buttonByText("登录 Trakt").click();
        });
        await flushPromises();
        expect(container.textContent).toContain("等待浏览器确认");

        // Committing a new Client ID takes the credential gate
        // (derivation stamped) and waits out the flow's cancel.
        await openTraktAdvanced();
        await commitTraktCredential("应用 ID", "typed-id");
        expect(calls("cancel_trakt_device_auth")).toHaveLength(1);
        expect(calls("update_config_field")).toHaveLength(0);

        // Hand edit + regain during the settle wait; the reload
        // lands the edited ID and clears staleness.
        currentClientId = "hand-id";
        await focusCycle();
        await flushLoad();
        await flushPromises();
        expect(traktCredentialInput("应用 ID").value).toBe("hand-id");

        // The cancel settles: the save derived before the edit
        // must refuse instead of overwriting the hand-edited ID,
        // and the credential gate must not wedge.
        await act(async () => {
            resolveCancel();
        });
        await flushPromises();
        expect(calls("update_config_field")).toHaveLength(0);
        expect(toasts.length).toBeGreaterThan(0);
        expect(traktCredentialInput("应用 ID").value).toBe("hand-id");
        expect(traktCredentialInput("应用 ID").disabled).toBe(false);
    });
    it("write queued before unmount refuses when it executes after a regain on Overview", async () => {
        let resolvePatch!: () => void;
        let patchCount = 0;
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") {
                return Promise.resolve(stubConfig(false));
            }
            if (cmd === "get_autostart") return Promise.resolve(false);
            if (cmd === "update_config_field") {
                patchCount += 1;
                if (patchCount === 1) {
                    return new Promise<void>((resolve) => {
                        resolvePatch = resolve;
                    });
                }
                return Promise.resolve(null);
            }
            return Promise.resolve(null);
        });

        await renderSection("player");
        await flushLoad();

        // First toggle patches (in flight); second queues behind
        // it with a pre-edit value.
        await act(async () => {
            fullscreenToggle().click();
        });
        await act(async () => {
            fullscreenToggle().click();
        });
        expect(patchCount).toBe(1);

        // Unmount to Overview, hand-edit, Alt-Tab back, and only
        // then let the first patch settle: the queued write
        // executes while Settings is still unmounted and must
        // refuse against the regain the resident shell recorded.
        await renderOverview();
        await focusCycle();
        await flushLoad();
        await act(async () => {
            resolvePatch();
        });
        await flushPromises();
        expect(patchCount).toBe(1);
        expect(toasts.length).toBeGreaterThan(0);

        // Returning reloads and clears staleness; writes work.
        await renderSection("player");
        await flushLoad();
        await flushPromises();
        await act(async () => {
            fullscreenToggle().click();
        });
        await flushPromises();
        expect(patchCount).toBe(2);
    });
    it("cancelled dialog grace timer cannot steal a retry's suppression", async () => {
        await renderOverview();
        clearConfigSnapshotStale(configSnapshotGeneration());
        expect(isConfigSnapshotStale()).toBe(false);
        // First dialog closes: its regain consumes the
        // suppression, then disarm starts the grace timer. A
        // retry arms a fresh suppression inside that window;
        // the first attempt's grace timer firing must expire
        // only its own (already-consumed) token, not the
        // retry's — with a counter it decremented the retry's
        // suppression and the retry dialog's close regain
        // condemned the retry.
        const disarmCancelled = suppressNextFocusRegainStale();
        await focusCycle();
        expect(isConfigSnapshotStale()).toBe(false);
        disarmCancelled();
        await act(async () => {
            vi.advanceTimersByTime(1000);
        });
        const disarmRetry = suppressNextFocusRegainStale();
        await act(async () => {
            vi.advanceTimersByTime(600);
        });
        await focusCycle();
        expect(isConfigSnapshotStale()).toBe(false);
        disarmRetry();
        // Suppression was one-shot: the next regain marks stale.
        await focusCycle();
        expect(isConfigSnapshotStale()).toBe(true);
        clearConfigSnapshotStale(configSnapshotGeneration());
    });
    it("unconsumed suppression expires after the grace window", async () => {
        await renderOverview();
        clearConfigSnapshotStale(configSnapshotGeneration());
        const disarm = suppressNextFocusRegainStale();
        disarm();
        await act(async () => {
            vi.advanceTimersByTime(1600);
        });
        await focusCycle();
        expect(isConfigSnapshotStale()).toBe(true);
        clearConfigSnapshotStale(configSnapshotGeneration());
    });
    it("native-dialog focus regain does not mark stale, the next regain does", async () => {
        await renderOverview();
        clearConfigSnapshotStale(configSnapshotGeneration());
        expect(isConfigSnapshotStale()).toBe(false);
        const disarm = suppressNextFocusRegainStale();
        await focusCycle();
        disarm();
        expect(isConfigSnapshotStale()).toBe(false);
        await focusCycle();
        expect(isConfigSnapshotStale()).toBe(true);
        clearConfigSnapshotStale(configSnapshotGeneration());
    });

    it("clearing a path writes once: the null patch snapshots as empty string", async () => {
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_config") return Promise.resolve(stubConfig(false));
            if (cmd === "get_autostart") return Promise.resolve(false);
            if (cmd === "list_system_fonts") return Promise.resolve([]);
            if (cmd === "default_download_dir") return Promise.resolve("/default");
            if (cmd === "path_exists") return Promise.resolve(true);
            return Promise.resolve(null);
        });
        const inputWithValue = (value: string) => {
            const el = [...container.querySelectorAll("input")].find(
                (i) => i.value === value,
            );
            if (!el) throw new Error(`input with value ${value} not found`);
            return el;
        };
        const clearAndBlurTwice = async (el: HTMLInputElement) => {
            const setter = Object.getOwnPropertyDescriptor(
                HTMLInputElement.prototype,
                "value",
            )?.set;
            await act(async () => {
                setter?.call(el, "");
                el.dispatchEvent(new Event("input", { bubbles: true }));
            });
            await act(async () => {
                el.focus();
                el.blur();
            });
            await flushLoad();
            // Second blur with no edit: local "" must equal the
            // snapshot, or the clear re-commits on every blur.
            await act(async () => {
                el.focus();
                el.blur();
            });
            await flushLoad();
        };
        const patchesFor = (key: string) =>
            calls("update_config_field").filter(
                (c) => (c[1] as { key?: string })?.key === key,
            );

        await renderSection("player");
        await flushLoad();
        await clearAndBlurTwice(inputWithValue("/old/mpv"));
        expect(patchesFor("player_path")).toHaveLength(1);
        expect((patchesFor("player_path")[0][1] as { value?: unknown }).value).toBeNull();

        await renderSection("network");
        await flushLoad();
        await clearAndBlurTwice(inputWithValue("/old/downloads"));
        expect(patchesFor("download_dir")).toHaveLength(1);
        expect(
            (patchesFor("download_dir")[0][1] as { value?: unknown }).value,
        ).toBeNull();
    });
});
