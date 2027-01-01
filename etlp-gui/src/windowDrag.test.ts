import { beforeEach, describe, expect, it, vi } from "vitest";

const { startDraggingMock } = vi.hoisted(() => ({
    startDraggingMock: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
    invoke: startDraggingMock,
}));

import { armWindowDrag } from "./windowDrag";

describe("armWindowDrag", () => {
    beforeEach(() => {
        startDraggingMock.mockClear();
    });

    it("does not start dragging on a click without movement", () => {
        armWindowDrag(100, 100);
        window.dispatchEvent(new MouseEvent("mouseup", { button: 0 }));
        expect(startDraggingMock).not.toHaveBeenCalled();
    });

    it("ignores movement below the 4px threshold", () => {
        armWindowDrag(100, 100);
        window.dispatchEvent(
            new MouseEvent("mousemove", { buttons: 1, clientX: 102, clientY: 102 }),
        );
        window.dispatchEvent(new MouseEvent("mouseup", { button: 0 }));
        expect(startDraggingMock).not.toHaveBeenCalled();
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
