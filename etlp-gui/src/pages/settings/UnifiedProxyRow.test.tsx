// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { I18nProvider } from "../../i18n/provider";
import { UnifiedProxyRow } from "./rows";

vi.mock("@tauri-apps/api/core", () => ({
    invoke: vi.fn().mockResolvedValue(null),
}));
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

describe("UnifiedProxyRow draft", () => {
    let container: HTMLDivElement;
    let root: Root;

    beforeEach(() => {
        Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
        container = document.createElement("div");
        document.body.appendChild(container);
        root = createRoot(container);
    });

    afterEach(async () => {
        await act(async () => root.unmount());
        container.remove();
    });

    async function render(
        http: string,
        https: string,
        onCommit = vi.fn(async () => true),
    ) {
        await act(async () => {
            root.render(
                <I18nProvider lang="zh-CN">
                    <UnifiedProxyRow
                        proxyHttp={http}
                        proxyHttps={https}
                        onCommitUnified={onCommit}
                    />
                </I18nProvider>,
            );
        });
        return onCommit;
    }

    function input(): HTMLInputElement {
        const el = container.querySelector<HTMLInputElement>(".proxy-address-input");
        if (!el) throw new Error("proxy input not found");
        return el;
    }

    async function type(value: string) {
        const el = input();
        const setter = Object.getOwnPropertyDescriptor(
            HTMLInputElement.prototype,
            "value",
        )?.set;
        await act(async () => {
            setter?.call(el, value);
            el.dispatchEvent(new Event("input", { bubbles: true }));
        });
    }

    it("external change does not swallow a dirty draft", async () => {
        await render("http://127.0.0.1:7890", "http://127.0.0.1:7890");
        await type("http://127.0.0.1:9999");
        await render("http://127.0.0.1:1111", "http://127.0.0.1:1111");
        expect(input().value).toBe("http://127.0.0.1:9999");
    });

    it("failed save keeps the typed draft for retry", async () => {
        const onCommit = vi.fn(async () => false);
        await render("http://127.0.0.1:7890", "http://127.0.0.1:7890", onCommit);
        await type("http://127.0.0.1:9999");
        await act(async () => {
            input().dispatchEvent(
                new KeyboardEvent("keydown", { key: "Enter", bubbles: true }),
            );
        });
        expect(onCommit).toHaveBeenCalled();
        expect(input().value).toBe("http://127.0.0.1:9999");
    });

    it("single-sided legacy config shows the single-side notice", async () => {
        await render("", "https://proxy.example.com:8443");
        expect(container.textContent).toContain("仅设置了旧版单侧代理");
    });
});
