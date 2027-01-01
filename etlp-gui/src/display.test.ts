import { beforeEach, describe, expect, it } from "vitest";
import { applyDisplay, defaultDisplay, loadDisplay } from "./display";

const FORCED_RESET_KEY = "kiseki-ui-style-forced-reset-v7";

describe("display preferences", () => {
    beforeEach(() => {
        localStorage.clear();
        const root = document.documentElement;
        root.removeAttribute("style");
        for (const attr of Array.from(root.attributes)) {
            if (attr.name.startsWith("data-")) root.removeAttribute(attr.name);
        }
    });

    it("defaults new shell and timeline preferences", () => {
        const d = defaultDisplay();
        expect(d.navLayout).toBe("topbar");
        expect(d.sidebarCollapsed).toBe(false);
        expect(d.airDepth).toBe(true);
        expect(d.platformColumns).toBe("compact");
        expect(d.navStyle).toBe("boxed");
        expect(d.bgAtmos).toBe("none");
    });

    it("loads legacy saved display without resetting existing fields", () => {
        localStorage.setItem(FORCED_RESET_KEY, "1");
        localStorage.setItem(
            "etlp-display",
            JSON.stringify({
                theme: "dark",
                uiStyle: "kiseki",
                navStyle: "flat",
                bgAtmos: "mist",
                motionLevel: "instant",
                showTopbarStatus: true,
                fontSize: 14,
            }),
        );
        const d = loadDisplay();
        expect(d.theme).toBe("dark");
        expect(d.navStyle).toBe("flat");
        expect(d.bgAtmos).toBe("mist");
        expect(d.motionLevel).toBe("instant");
        expect(d.showTopbarStatus).toBe(true);
        expect(d.fontSize).toBe(14);
        // New fields fall back to their backward-compatible defaults.
        expect(d.navLayout).toBe("topbar");
        expect(d.sidebarCollapsed).toBe(false);
        expect(d.airDepth).toBe(true);
        expect(d.platformColumns).toBe("compact");
    });

    it("keeps explicit new values and normalizes invalid ones", () => {
        localStorage.setItem(FORCED_RESET_KEY, "1");
        localStorage.setItem(
            "etlp-display",
            JSON.stringify({
                navLayout: "console",
                sidebarCollapsed: true,
                airDepth: false,
                platformColumns: "equal",
            }),
        );
        let d = loadDisplay();
        expect(d.navLayout).toBe("console");
        expect(d.sidebarCollapsed).toBe(true);
        expect(d.airDepth).toBe(false);
        expect(d.platformColumns).toBe("equal");

        localStorage.setItem(
            "etlp-display",
            JSON.stringify({
                navLayout: "bogus",
                sidebarCollapsed: "yes",
                airDepth: "nope",
                platformColumns: "wide",
            }),
        );
        d = loadDisplay();
        expect(d.navLayout).toBe("topbar");
        expect(d.sidebarCollapsed).toBe(false);
        expect(d.airDepth).toBe(true);
        expect(d.platformColumns).toBe("compact");
    });

    it("exposes root data attributes for shell and appearance options", () => {
        applyDisplay({
            ...defaultDisplay(),
            navLayout: "console",
            airDepth: false,
            platformColumns: "equal",
        });
        const root = document.documentElement;
        expect(root.getAttribute("data-nav-layout")).toBe("console");
        expect(root.getAttribute("data-readability")).toBeNull();
        expect(root.getAttribute("data-air-depth")).toBe("off");
        expect(root.getAttribute("data-platform-columns")).toBe("equal");
    });
});
