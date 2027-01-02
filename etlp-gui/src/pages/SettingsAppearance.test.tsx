// @vitest-environment jsdom
import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { defaultDisplay, type DisplaySettings } from "../display";
import { I18nProvider } from "../i18n/provider";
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

const noopUpdateInstall = {
    downloading: false,
    error: null,
    startInstall: vi.fn().mockResolvedValue(undefined),
};

function Harness() {
    const [display, setDisplay] = useState<DisplaySettings>(() => ({
        ...defaultDisplay(),
        lang: "zh-CN",
        pauseDialOnBlur: true,
    }));
    const onDisplayChange = (patch: Partial<DisplaySettings>) => {
        setDisplay((prev) => ({ ...prev, ...patch }));
    };
    return (
        <I18nProvider lang="zh-CN">
            <Settings
                section="appearance"
                addToast={() => {}}
                display={display}
                onDisplayChange={onDisplayChange}
                onAbout={() => {}}
                updateInstall={noopUpdateInstall}
                staticMotion={display.motionLevel === "static"}
            />
        </I18nProvider>
    );
}

describe("Settings appearance motion controls", () => {
    let container: HTMLDivElement;
    let root: Root;

    beforeEach(() => {
        Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
        invokeMock.mockReset();
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "list_system_fonts") return Promise.resolve([]);
            return Promise.resolve(null);
        });
        container = document.createElement("div");
        document.body.appendChild(container);
        root = createRoot(container);
    });

    afterEach(async () => {
        await act(async () => {
            root.unmount();
        });
        container.remove();
    });

    it("renders two motion options and disables pause-on-blur without clearing its value", async () => {
        await act(async () => {
            root.render(<Harness />);
        });

        const motionLabels = Array.from(
            container.querySelectorAll<HTMLButtonElement>("button"),
        )
            .map((b) => b.textContent?.trim())
            .filter(Boolean);
        expect(motionLabels).toContain("标准");
        expect(motionLabels).toContain("减弱动效（静态）");
        expect(motionLabels).not.toContain("仅启停瞬间");

        const findPauseToggle = () => {
            const rows = Array.from(container.querySelectorAll<HTMLElement>(".row"));
            const row = rows.find((r) => r.textContent?.includes("窗口失焦时暂停仪盘"));
            return row?.querySelector<HTMLInputElement>("input[type='checkbox']") ?? null;
        };

        const toggleBefore = findPauseToggle();
        expect(toggleBefore).not.toBeNull();
        expect(toggleBefore?.checked).toBe(true);
        expect(toggleBefore?.disabled).toBe(false);

        // Switch to static motion: toggle becomes disabled, checked value stays true.
        const staticBtn = Array.from(
            container.querySelectorAll<HTMLButtonElement>("button"),
        ).find((b) => b.textContent?.trim() === "减弱动效（静态）");
        await act(async () => {
            staticBtn?.click();
        });

        const toggleStatic = findPauseToggle();
        expect(toggleStatic?.disabled).toBe(true);
        expect(toggleStatic?.checked).toBe(true);

        // Switch back to standard motion: toggle re-enables with original value intact.
        const stdBtn = Array.from(
            container.querySelectorAll<HTMLButtonElement>("button"),
        ).find((b) => b.textContent?.trim() === "标准");
        await act(async () => {
            stdBtn?.click();
        });

        const toggleAfter = findPauseToggle();
        expect(toggleAfter?.disabled).toBe(false);
        expect(toggleAfter?.checked).toBe(true);
    });
});
