import { describe, expect, it } from "vitest";
import { deriveSidebarFootDisplay } from "./sidebarStatus";

describe("deriveSidebarFootDisplay", () => {
    it("renders live listen port and formatted uptime while running", () => {
        const state = deriveSidebarFootDisplay(true, 58000, 3661);
        expect(state).toEqual({
            listenLabel: "LISTEN",
            portText: ":58000",
            showUptime: true,
            uptimeText: "1h 01m 01s",
            offline: false,
        });
    });

    it("reflects dynamic listen port updates and long multi-day uptimes", () => {
        const state = deriveSidebarFootDisplay(
            true,
            61234,
            12 * 86400 + 23 * 3600 + 59 * 60 + 59,
        );
        expect(state.listenLabel).toBe("LISTEN");
        expect(state.portText).toBe(":61234");
        expect(state.showUptime).toBe(true);
        expect(state.uptimeText).toBe("311h 59m 59s");
    });

    it("shows a single OFFLINE state and hides uptime while preserving placeholder text", () => {
        const state = deriveSidebarFootDisplay(false, 58000, 120);
        expect(state.listenLabel).toBe("OFFLINE");
        expect(state.portText).toBe("");
        expect(state.showUptime).toBe(false);
        expect(state.offline).toBe(true);
        expect(state.uptimeText.length).toBeGreaterThan(0);
    });
});
