import { beforeEach, describe, expect, it, vi } from "vitest";

const { startDraggingMock } = vi.hoisted(() => ({
    startDraggingMock: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
    invoke: startDraggingMock,
}));

import {
    armWindowDrag,
    createDragClickSuppressor,
    DRAG_START_DISTANCE_PX,
    NAV_DRAG_CLICK_SUPPRESS_MS,
    NAV_DRAG_START_DISTANCE_PX,
} from "./windowDrag";

describe("armWindowDrag", () => {
    beforeEach(() => {
        startDraggingMock.mockClear();
    });

    it("does not start dragging on a click without movement", () => {
        armWindowDrag(100, 100);
        window.dispatchEvent(new MouseEvent("mouseup", { button: 0 }));
        expect(startDraggingMock).not.toHaveBeenCalled();
    });

    it("ignores movement below the default 4px threshold", () => {
        armWindowDrag(100, 100);
        window.dispatchEvent(
            new MouseEvent("mousemove", { buttons: 1, clientX: 102, clientY: 102 }),
        );
        window.dispatchEvent(new MouseEvent("mouseup", { button: 0 }));
        expect(startDraggingMock).not.toHaveBeenCalled();
    });

    it("uses a higher threshold for nav buttons so jittery clicks do not drag", () => {
        expect(NAV_DRAG_START_DISTANCE_PX).toBeGreaterThan(DRAG_START_DISTANCE_PX);
        const onStart = vi.fn();
        armWindowDrag(100, 100, onStart, NAV_DRAG_START_DISTANCE_PX);
        // 6px would drag blank chrome, but must not drag a nav button.
        window.dispatchEvent(
            new MouseEvent("mousemove", { buttons: 1, clientX: 106, clientY: 100 }),
        );
        expect(startDraggingMock).not.toHaveBeenCalled();
        expect(onStart).not.toHaveBeenCalled();
        // Crossing the nav threshold starts the drag and fires onStart once.
        window.dispatchEvent(
            new MouseEvent("mousemove", {
                buttons: 1,
                clientX: 100 + NAV_DRAG_START_DISTANCE_PX,
                clientY: 100,
            }),
        );
        expect(onStart).toHaveBeenCalledTimes(1);
        expect(startDraggingMock).toHaveBeenCalledWith("start_window_drag");
    });

    it("never starts dragging after the button was released", () => {
        armWindowDrag(100, 100);
        window.dispatchEvent(
            new MouseEvent("mousemove", { buttons: 0, clientX: 200, clientY: 200 }),
        );
        window.dispatchEvent(
            new MouseEvent("mousemove", { buttons: 1, clientX: 200, clientY: 200 }),
        );
        expect(startDraggingMock).not.toHaveBeenCalled();
    });

    it("starts once when moved past the threshold while held", () => {
        const onStart = vi.fn();
        armWindowDrag(100, 100, onStart);
        window.dispatchEvent(
            new MouseEvent("mousemove", { buttons: 1, clientX: 105, clientY: 100 }),
        );
        window.dispatchEvent(
            new MouseEvent("mousemove", { buttons: 1, clientX: 120, clientY: 100 }),
        );
        expect(onStart).toHaveBeenCalledTimes(1);
        expect(startDraggingMock).toHaveBeenCalledWith("start_window_drag");
    });
});

describe("createDragClickSuppressor", () => {
    it("suppresses the trailing click of a drag held past the window", () => {
        // The regression: suppression timed from drag start
        // expired during a >300ms drag, so releasing back on
        // the same tab switched section.
        let now = 1_000;
        const suppressor = createDragClickSuppressor(() => now);
        suppressor.dragStarted();
        now += NAV_DRAG_CLICK_SUPPRESS_MS + 5_000;
        window.dispatchEvent(new MouseEvent("mouseup", { button: 0 }));
        expect(suppressor.shouldSuppressClick()).toBe(true);
        // Consumed: the next genuine click is not suppressed.
        expect(suppressor.shouldSuppressClick()).toBe(false);
    });

    it("suppresses a trailing click whose mouseup the OS loop swallowed", () => {
        let now = 1_000;
        const suppressor = createDragClickSuppressor(() => now);
        suppressor.dragStarted();
        now += 60_000;
        expect(suppressor.shouldSuppressClick()).toBe(true);
        expect(suppressor.shouldSuppressClick()).toBe(false);
    });

    it("does not suppress a genuine click after a missed release", () => {
        // Released outside the window: no mouseup, no trailing
        // click. The next press is a genuine click and must go
        // through, however soon after the drag it lands.
        let now = 1_000;
        const suppressor = createDragClickSuppressor(() => now);
        suppressor.dragStarted();
        now += 100;
        window.dispatchEvent(new MouseEvent("mousedown", { button: 0 }));
        window.dispatchEvent(new MouseEvent("mouseup", { button: 0 }));
        expect(suppressor.shouldSuppressClick()).toBe(false);
    });

    it("does not suppress a fresh press inside the post-release window", () => {
        // Released off-tab (no trailing click), then quickly
        // pressing another tab inside the 300ms window: the
        // intervening mousedown proves this click is genuine,
        // not the drag's trailing click.
        let now = 1_000;
        const suppressor = createDragClickSuppressor(() => now);
        suppressor.dragStarted();
        window.dispatchEvent(new MouseEvent("mouseup", { button: 0 }));
        now += 100;
        window.dispatchEvent(new MouseEvent("mousedown", { button: 0 }));
        window.dispatchEvent(new MouseEvent("mouseup", { button: 0 }));
        expect(suppressor.shouldSuppressClick()).toBe(false);
    });

    it("does not suppress a fresh press after a buttonless-move release", () => {
        let now = 1_000;
        const suppressor = createDragClickSuppressor(() => now);
        suppressor.dragStarted();
        window.dispatchEvent(
            new MouseEvent("mousemove", { buttons: 0, clientX: 10, clientY: 10 }),
        );
        now += 100;
        window.dispatchEvent(new MouseEvent("mousedown", { button: 0 }));
        window.dispatchEvent(new MouseEvent("mouseup", { button: 0 }));
        expect(suppressor.shouldSuppressClick()).toBe(false);
    });

    it("expires the post-release window", () => {
        let now = 1_000;
        const suppressor = createDragClickSuppressor(() => now);
        suppressor.dragStarted();
        window.dispatchEvent(new MouseEvent("mouseup", { button: 0 }));
        // Released off-tab, so no trailing click consumed the
        // suppression; a click after the window is genuine.
        now += NAV_DRAG_CLICK_SUPPRESS_MS;
        expect(suppressor.shouldSuppressClick()).toBe(false);
    });

    it("starts the window when a buttonless move proves a missed release", () => {
        let now = 1_000;
        const suppressor = createDragClickSuppressor(() => now);
        suppressor.dragStarted();
        now += 10_000;
        window.dispatchEvent(
            new MouseEvent("mousemove", { buttons: 0, clientX: 10, clientY: 10 }),
        );
        now += NAV_DRAG_CLICK_SUPPRESS_MS;
        expect(suppressor.shouldSuppressClick()).toBe(false);
    });

    it("never suppresses without a drag", () => {
        const suppressor = createDragClickSuppressor(() => 1_000);
        expect(suppressor.shouldSuppressClick()).toBe(false);
    });
});
