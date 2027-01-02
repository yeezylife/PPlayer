// @vitest-environment jsdom
import { act, useEffect } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { LangMode } from "../App";
import { useI18n, useLocale } from ".";
import { I18nProvider } from "./provider";

// Simulate locale chunk load failures for an RTL locale and for
// the plural-one locale; other locales load for real.
vi.mock("./ar", () => {
    throw new Error("chunk load failed");
});
vi.mock("./en", () => {
    throw new Error("chunk load failed");
});

// `dir` as observed from a child passive effect. Passive
// effects run child-first, so if the provider also set `dir`
// from a passive effect, the child would observe the previous
// locale's direction in the commit that switched the text
// (and the browser could paint that frame). A layout effect
// in the provider runs before any passive effect, so the
// observed `dir` must already match the new locale.
const dirAtPassiveEffect: Array<{ locale: string; dir: string | null }> = [];

function Probe() {
    const t = useI18n();
    const locale = useLocale();
    useEffect(() => {
        dirAtPassiveEffect.push({
            locale,
            dir: document.documentElement.getAttribute("dir"),
        });
    }, [locale]);
    return (
        <div>
            <span data-testid="locale">{locale}</span>
            <span data-testid="count">{t("ov_day_count", { count: 1 })}</span>
        </div>
    );
}

describe("I18nProvider locale chunk load failure", () => {
    let container: HTMLDivElement;
    let root: Root;
    let errorSpy: ReturnType<typeof vi.spyOn>;

    beforeEach(() => {
        dirAtPassiveEffect.length = 0;
        Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
        errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
        container = document.createElement("div");
        document.body.appendChild(container);
        root = createRoot(container);
    });

    afterEach(async () => {
        await act(async () => root.unmount());
        container.remove();
        document.documentElement.removeAttribute("dir");
        errorSpy.mockRestore();
    });

    const onLoadSuccess = vi.fn();
    const onLoadError = vi.fn();

    async function render(lang: LangMode) {
        const errorsBefore = errorSpy.mock.calls.length;
        await act(async () => {
            root.render(
                <I18nProvider
                    lang={lang}
                    onLoadSuccess={onLoadSuccess}
                    onLoadError={onLoadError}
                >
                    <Probe />
                </I18nProvider>,
            );
        });
        // Flush the dynamic-import load (success or failure):
        // settled once the locale switched or the failure logged.
        for (let i = 0; i < 100; i++) {
            if (locale() === lang || errorSpy.mock.calls.length > errorsBefore) {
                break;
            }
            await act(async () => {
                await new Promise((resolve) => setTimeout(resolve, 10));
            });
        }
    }

    const locale = () => container.querySelector('[data-testid="locale"]')?.textContent;
    const count = () => container.querySelector('[data-testid="count"]')?.textContent;
    const dir = () => document.documentElement.getAttribute("dir");

    it("keeps the previous locale fully on failure, switches atomically on success", async () => {
        await render("zh-CN");
        expect(locale()).toBe("zh-CN");
        expect(count()).toBe("1 条");
        expect(dir()).toBe("ltr");

        // RTL target fails to load: text, context, plural rules
        // and dir all stay on the previous locale.
        await render("ar");
        expect(locale()).toBe("zh-CN");
        expect(count()).toBe("1 条");
        expect(dir()).toBe("ltr");
        expect(errorSpy).toHaveBeenCalled();
        expect(onLoadError).toHaveBeenCalledWith("ar");

        // Success path unchanged: a loadable RTL locale switches
        // context and dir together.
        await render("he");
        expect(onLoadSuccess).toHaveBeenCalledWith("he");
        expect(locale()).toBe("he");
        expect(dir()).toBe("rtl");

        // Plural-one target fails after an RTL success: still
        // fully Hebrew/RTL, no English singular over it.
        await render("en");
        expect(locale()).toBe("he");
        expect(dir()).toBe("rtl");
        expect(count()).not.toBe("1 item");
        expect(onLoadError).toHaveBeenCalledWith("en");
    });

    it("sets dir before paint, in the same commit as the text switch", async () => {
        await render("zh-CN");
        await render("he");
        // Mount and the RTL switch: by the time passive effects
        // run (after paint would be possible), `dir` already
        // matches the locale whose text is on screen.
        expect(dirAtPassiveEffect).toEqual([
            { locale: "zh-CN", dir: "ltr" },
            { locale: "he", dir: "rtl" },
        ]);
    });
});
