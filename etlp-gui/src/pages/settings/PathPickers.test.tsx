// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { I18nProvider } from "../../i18n/provider";
import NetworkSection from "./NetworkSection";
import { PlayerPathRow } from "./rows";
import type { ConfigDto } from "./types";

const { invokeMock, disarmSuppressionMock } = vi.hoisted(() => ({
    invokeMock: vi.fn(),
    disarmSuppressionMock: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("./gatePlumbing", async (importOriginal) => {
    const orig = await importOriginal<typeof import("./gatePlumbing")>();
    return {
        ...orig,
        suppressNextFocusRegainStale: () => {
            const disarm = orig.suppressNextFocusRegainStale();
            return () => {
                disarmSuppressionMock();
                disarm();
            };
        },
    };
});
vi.mock("@tauri-apps/api/event", () => ({
    listen: vi.fn().mockResolvedValue(() => {}),
}));
vi.mock("@tauri-apps/api/window", () => ({
    getCurrentWindow: () => ({
        isFocused: () => Promise.resolve(true),
        isMinimized: () => Promise.resolve(false),
        isVisible: () => Promise.resolve(true),
        onFocusChanged: () => Promise.resolve(() => {}),
        onResized: () => Promise.resolve(() => {}),
        onMoved: () => Promise.resolve(() => {}),
    }),
}));

describe("path picker commit rejection", () => {
    let container: HTMLDivElement;
    let root: Root;

    beforeEach(() => {
        Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
        invokeMock.mockReset();
        disarmSuppressionMock.mockClear();
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "pick_player_path") return Promise.resolve("/picked/mpv");
            if (cmd === "pick_folder") return Promise.resolve("/picked/downloads");
            if (cmd === "default_download_dir") return Promise.resolve("/default");
            if (cmd === "path_exists") return Promise.resolve(true);
            return Promise.resolve(null);
        });
        container = document.createElement("div");
        document.body.appendChild(container);
        root = createRoot(container);
    });

    afterEach(async () => {
        await act(async () => root.unmount());
        container.remove();
    });

    function inputWithValue(value: string): HTMLInputElement {
        const el = [...container.querySelectorAll("input")].find(
            (i) => i.value === value,
        );
        if (!el) throw new Error(`input with value ${value} not found`);
        return el;
    }

    async function clickBrowse() {
        const btn = [...container.querySelectorAll("button")].find(
            (b) => b.textContent === "浏览…",
        );
        if (!btn) throw new Error("browse button not found");
        await act(async () => {
            btn.click();
        });
    }

    async function type(el: HTMLInputElement, value: string) {
        const setter = Object.getOwnPropertyDescriptor(
            HTMLInputElement.prototype,
            "value",
        )?.set;
        await act(async () => {
            setter?.call(el, value);
            el.dispatchEvent(new Event("input", { bubbles: true }));
        });
    }

    async function renderPlayer(
        onCommit: (v: string) => Promise<boolean>,
        addToast: (msg: string, err?: boolean) => void = () => {},
    ) {
        await act(async () => {
            root.render(
                <I18nProvider lang="zh-CN">
                    <PlayerPathRow
                        value="/old/mpv"
                        onCommit={onCommit}
                        addToast={addToast}
                    />
                </I18nProvider>,
            );
        });
    }

    it("player path: refused pick reverts to the config value", async () => {
        const onCommit = vi.fn(async () => false);
        await renderPlayer(onCommit);
        await clickBrowse();
        expect(onCommit).toHaveBeenCalledWith("/picked/mpv");
        expect(inputWithValue("/old/mpv")).toBeDefined();
    });

    it("player path: accepted pick stays", async () => {
        const onCommit = vi.fn(async () => true);
        await renderPlayer(onCommit);
        await clickBrowse();
        expect(inputWithValue("/picked/mpv")).toBeDefined();
    });

    it("player path: refused typed commit reverts on blur", async () => {
        const onCommit = vi.fn(async () => false);
        await renderPlayer(onCommit);
        const el = inputWithValue("/old/mpv");
        await type(el, "/typed/mpv");
        await act(async () => {
            el.focus();
            el.blur();
        });
        expect(onCommit).toHaveBeenCalledWith("/typed/mpv");
        expect(inputWithValue("/old/mpv")).toBeDefined();
    });

    it("player path: late refusal does not clobber newer typing", async () => {
        let resolveCommit: (ok: boolean) => void = () => {};
        const onCommit = vi.fn(
            () =>
                new Promise<boolean>((resolve) => {
                    resolveCommit = resolve;
                }),
        );
        await renderPlayer(onCommit);
        await clickBrowse();
        const el = inputWithValue("/picked/mpv");
        await type(el, "/typed/newer");
        await act(async () => {
            resolveCommit(false);
        });
        expect(inputWithValue("/typed/newer")).toBeDefined();
    });

    async function renderNetwork(
        update: ConfigDtoUpdate,
        addToast: (msg: string, err?: boolean) => void = () => {},
    ) {
        const cfg = {
            proxy_http: "",
            proxy_https: "",
            proxy_enabled: false,
            skip_certificate_verify: false,
            redirect_check_host: [],
            download_dir: "/old/downloads",
            speed_limit_mb: 0,
        } as unknown as ConfigDto;
        await act(async () => {
            root.render(
                <I18nProvider lang="zh-CN">
                    <NetworkSection
                        cfg={cfg}
                        update={update}
                        onCommitUnifiedProxy={async () => true}
                        addToast={addToast}
                    />
                </I18nProvider>,
            );
        });
    }

    type ConfigDtoUpdate = (
        section: string,
        key: string,
        value: unknown,
    ) => Promise<boolean>;

    it("download dir: refused pick reverts to the config value", async () => {
        const update = vi.fn(async () => false);
        await renderNetwork(update);
        await clickBrowse();
        expect(update).toHaveBeenCalledWith("gui", "download_dir", "/picked/downloads");
        expect(inputWithValue("/old/downloads")).toBeDefined();
    });

    it("download dir: accepted pick stays", async () => {
        const update = vi.fn(async () => true);
        await renderNetwork(update);
        await clickBrowse();
        expect(inputWithValue("/picked/downloads")).toBeDefined();
    });

    it("download dir: late refusal of a same-text re-pick does not revert the accepted pick (ABA)", async () => {
        // Pick X (commit refusal still in flight), pick the
        // same X again and have it accepted, then let the first
        // refusal land: text equality alone would revert the
        // accepted pick to the old config value.
        let resolveFirst: (ok: boolean) => void = () => {};
        const update = vi
            .fn()
            .mockImplementationOnce(
                () =>
                    new Promise<boolean>((resolve) => {
                        resolveFirst = resolve;
                    }),
            )
            .mockImplementation(async () => true);
        await renderNetwork(update);
        await clickBrowse();
        expect(inputWithValue("/picked/downloads")).toBeDefined();
        await clickBrowse();
        expect(update).toHaveBeenCalledTimes(2);
        await act(async () => {
            resolveFirst(false);
        });
        expect(inputWithValue("/picked/downloads")).toBeDefined();
    });

    it("player path: dialog rejection toasts, keeps value, disarms suppression", async () => {
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "pick_player_path") return Promise.reject("dialog exploded");
            return Promise.resolve(null);
        });
        const onCommit = vi.fn(async () => true);
        const addToast = vi.fn();
        await renderPlayer(onCommit, addToast);
        await clickBrowse();
        expect(addToast).toHaveBeenCalledWith("dialog exploded", true);
        expect(onCommit).not.toHaveBeenCalled();
        expect(inputWithValue("/old/mpv")).toBeDefined();
        expect(disarmSuppressionMock).toHaveBeenCalledTimes(1);
    });

    it("download dir: dialog rejection toasts, keeps value, disarms suppression", async () => {
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "pick_folder") return Promise.reject("dialog exploded");
            if (cmd === "default_download_dir") return Promise.resolve("/default");
            return Promise.resolve(null);
        });
        const update = vi.fn(async () => true);
        const addToast = vi.fn();
        await renderNetwork(update, addToast);
        await clickBrowse();
        expect(addToast).toHaveBeenCalledWith("dialog exploded", true);
        expect(update).not.toHaveBeenCalled();
        expect(inputWithValue("/old/downloads")).toBeDefined();
        expect(disarmSuppressionMock).toHaveBeenCalledTimes(1);
    });

    it("download dir: default dir failure toasts instead of rejecting silently", async () => {
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "default_download_dir") return Promise.reject("no home dir");
            return Promise.resolve(null);
        });
        const update = vi.fn(async () => true);
        const addToast = vi.fn();
        await renderNetwork(update, addToast);
        expect(addToast).toHaveBeenCalledWith("no home dir", true);
        expect(inputWithValue("/old/downloads")).toBeDefined();
    });
});
