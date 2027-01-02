import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock, maskSensitiveMock, openMock, disarmSuppressionMock } = vi.hoisted(
    () => ({
        invokeMock: vi.fn(),
        maskSensitiveMock: vi.fn((line: string) => line.replace(/secret/g, "***")),
        openMock: vi.fn(),
        disarmSuppressionMock: vi.fn(),
    }),
);

vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: openMock }));
vi.mock("./settings/gatePlumbing", () => ({
    suppressNextFocusRegainStale: () => () => disarmSuppressionMock(),
}));
vi.mock("../logMask", () => ({ maskSensitive: maskSensitiveMock }));

import Logs from "./Logs";

let container: HTMLDivElement;
let root: Root;

async function flushMicrotasks() {
    await act(async () => {
        await Promise.resolve();
        await Promise.resolve();
    });
}

describe("Logs adaptive polling", () => {
    beforeEach(() => {
        vi.useFakeTimers();
        localStorage.clear();
        invokeMock.mockReset();
        openMock.mockReset();
        maskSensitiveMock.mockClear();
        Object.defineProperty(document, "hidden", {
            configurable: true,
            get: () => false,
        });
        Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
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

    it("backs off while idle, resets on new lines, wakes on clear, and pauses when hidden/inactive", async () => {
        let logCallCount = 0;
        let nextLines: string[] = [];
        let cursor = 10;

        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_log_paths") {
                return Promise.resolve({ app_log: "/tmp/app.log", mpv_log: null });
            }
            if (cmd === "tail_log") {
                return Promise.resolve({
                    lines: ["INFO start"],
                    offsets: [0],
                    start_bytes: 0,
                    next_bytes: cursor,
                });
            }
            if (cmd === "get_log_lines") {
                logCallCount += 1;
                const lines = nextLines;
                nextLines = [];
                if (lines.length > 0) cursor += 10;
                return Promise.resolve({
                    lines,
                    offsets: lines.map((_, i) => cursor - 10 + i * 5),
                    next_bytes: cursor,
                });
            }
            if (cmd === "clear_log_file") {
                cursor = 0;
                return Promise.resolve(null);
            }
            return Promise.resolve(null);
        });

        await act(async () => {
            root.render(<Logs active addToast={() => {}} />);
        });
        await act(async () => {
            await vi.advanceTimersByTimeAsync(0);
        });
        await flushMicrotasks();
        expect(logCallCount).toBe(1);

        // Idle streak 1 -> delay 1500ms
        await act(async () => {
            await vi.advanceTimersByTimeAsync(1000);
        });
        expect(logCallCount).toBe(1);
        await act(async () => {
            await vi.advanceTimersByTimeAsync(500);
        });
        await flushMicrotasks();
        expect(logCallCount).toBe(2);

        // Idle streak 2 -> delay 3000ms
        await act(async () => {
            await vi.advanceTimersByTimeAsync(2000);
        });
        expect(logCallCount).toBe(2);
        nextLines = ["INFO fresh"];
        await act(async () => {
            await vi.advanceTimersByTimeAsync(1000);
        });
        await flushMicrotasks();
        expect(logCallCount).toBe(3);

        // New lines reset backoff to 800ms.
        await act(async () => {
            await vi.advanceTimersByTimeAsync(800);
        });
        await flushMicrotasks();
        expect(logCallCount).toBe(4);

        // Advance deep into idle backoff (1500 + 3000 -> waiting on 5000ms step).
        await act(async () => {
            await vi.advanceTimersByTimeAsync(1500);
        });
        await flushMicrotasks();
        await act(async () => {
            await vi.advanceTimersByTimeAsync(3000);
        });
        await flushMicrotasks();
        const beforeClear = logCallCount;

        // Manual double-click clear must cancel the pending 5000ms timer and wake immediately.
        const clearBtn = container.querySelector<HTMLButtonElement>(".log-clear-btn");
        expect(clearBtn).not.toBeNull();
        await act(async () => {
            clearBtn?.click();
        });
        await act(async () => {
            clearBtn?.click();
        });
        await flushMicrotasks();
        await act(async () => {
            await vi.advanceTimersByTimeAsync(50);
        });
        await flushMicrotasks();
        expect(logCallCount).toBe(beforeClear + 1);

        // Hiding the document pauses polling completely; restoring visibility resumes immediately.
        const beforeHidden = logCallCount;
        await act(async () => {
            Object.defineProperty(document, "hidden", {
                configurable: true,
                get: () => true,
            });
            document.dispatchEvent(new Event("visibilitychange"));
        });
        await act(async () => {
            await vi.advanceTimersByTimeAsync(15000);
        });
        expect(logCallCount).toBe(beforeHidden);

        await act(async () => {
            Object.defineProperty(document, "hidden", {
                configurable: true,
                get: () => false,
            });
            document.dispatchEvent(new Event("visibilitychange"));
        });
        await act(async () => {
            await vi.advanceTimersByTimeAsync(0);
        });
        await flushMicrotasks();
        expect(logCallCount).toBe(beforeHidden + 1);

        // Switching away pauses polling completely.
        const beforeInactive = logCallCount;
        await act(async () => {
            root.render(<Logs active={false} addToast={() => {}} />);
        });
        await act(async () => {
            await vi.advanceTimersByTimeAsync(15000);
        });
        expect(logCallCount).toBe(beforeInactive);
    });

    it("does not write scrollTop while hidden, and re-pins to the bottom on return", async () => {
        let resolveTail: ((v: unknown) => void) | null = null;
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_log_paths") {
                return Promise.resolve({ app_log: "/tmp/app.log", mpv_log: null });
            }
            if (cmd === "tail_log") {
                return Promise.resolve({
                    lines: ["INFO start"],
                    offsets: [0],
                    start_bytes: 0,
                    next_bytes: 10,
                });
            }
            if (cmd === "get_log_lines") {
                return new Promise((resolve) => {
                    resolveTail = resolve;
                });
            }
            return Promise.resolve(null);
        });

        await act(async () => {
            root.render(<Logs active addToast={() => {}} />);
        });
        await act(async () => {
            await vi.advanceTimersByTimeAsync(0);
        });
        await flushMicrotasks();
        // The first poll's tail read is now in flight.
        expect(resolveTail).not.toBeNull();

        const body = container.querySelector<HTMLDivElement>(".log-body");
        expect(body).not.toBeNull();
        if (!body) return;
        let scrollHeight = 1000;
        let scrollTop = 123;
        Object.defineProperty(body, "scrollHeight", {
            configurable: true,
            get: () => scrollHeight,
        });
        Object.defineProperty(body, "clientHeight", {
            configurable: true,
            get: () => 100,
        });
        Object.defineProperty(body, "scrollTop", {
            configurable: true,
            get: () => scrollTop,
            set: (v: number) => {
                scrollTop = v;
            },
        });

        // Hide (keep-alive display:none zeroes layout metrics),
        // then let the in-flight poll land new lines: the
        // auto-scroll effect must not write the zeroed
        // scrollHeight over the preserved position.
        await act(async () => {
            root.render(<Logs active={false} addToast={() => {}} />);
        });
        scrollHeight = 0;
        await act(async () => {
            resolveTail?.({
                lines: ["INFO fresh"],
                offsets: [10],
                next_bytes: 20,
            });
        });
        await flushMicrotasks();
        expect(scrollTop).toBe(123);

        // Back on screen with auto-scroll on: re-pin to bottom.
        scrollHeight = 1000;
        await act(async () => {
            root.render(<Logs active addToast={() => {}} />);
        });
        await flushMicrotasks();
        expect(scrollTop).toBe(1000);
    });
});

describe("Logs stable line identity, cap, and incremental display", () => {
    interface MockState {
        tailLines: string[];
        tailOffsets?: number[];
        tailStartBytes: number;
        tailNextBytes: number;
        pendingLines: string[];
        pendingOffsets?: number[];
        pendingNextBytes?: number;
        cursor: number;
        olderCalls: Array<{ beforeBytes: number; maxLines: number }>;
        olderLines: string[];
        olderOffsets?: number[];
        olderStartBytes: number;
        /** When set, read_log_before waits for this gate to open. */
        olderGate?: Promise<void>;
    }

    function installMock(state: MockState) {
        invokeMock.mockImplementation((cmd: string, args?: unknown) => {
            if (cmd === "get_log_paths") {
                return Promise.resolve({ app_log: "/tmp/app.log", mpv_log: null });
            }
            if (cmd === "tail_log") {
                return Promise.resolve({
                    lines: state.tailLines,
                    offsets: state.tailOffsets,
                    start_bytes: state.tailStartBytes,
                    next_bytes: state.tailNextBytes,
                });
            }
            if (cmd === "get_log_lines") {
                const lines = state.pendingLines;
                const offsets = state.pendingOffsets;
                state.pendingLines = [];
                state.pendingOffsets = undefined;
                if (lines.length > 0) {
                    state.cursor =
                        state.pendingNextBytes ?? state.cursor + 10 * lines.length;
                }
                state.pendingNextBytes = undefined;
                return Promise.resolve({
                    lines,
                    offsets,
                    next_bytes: state.cursor,
                });
            }
            if (cmd === "read_log_before") {
                const payload = (args ?? {}) as {
                    beforeBytes?: number;
                    maxLines?: number;
                };
                state.olderCalls.push({
                    beforeBytes: payload.beforeBytes ?? 0,
                    maxLines: payload.maxLines ?? 0,
                });
                const resp = {
                    lines: state.olderLines,
                    offsets: state.olderOffsets,
                    start_bytes: state.olderStartBytes,
                };
                return state.olderGate
                    ? state.olderGate.then(() => resp)
                    : Promise.resolve(resp);
            }
            return Promise.resolve(null);
        });
    }

    async function mountAndTick() {
        await act(async () => {
            root.render(<Logs active addToast={() => {}} />);
        });
        await act(async () => {
            await vi.advanceTimersByTimeAsync(0);
        });
        await flushMicrotasks();
    }

    async function advance(ms: number) {
        await act(async () => {
            await vi.advanceTimersByTimeAsync(ms);
        });
        await flushMicrotasks();
    }

    async function scrollToTop() {
        const body = container.querySelector<HTMLDivElement>(".log-body");
        expect(body).not.toBeNull();
        await act(async () => {
            if (body) body.scrollTop = 0;
            body?.dispatchEvent(new Event("scroll"));
        });
        await advance(20);
    }

    beforeEach(() => {
        vi.useFakeTimers();
        localStorage.clear();
        invokeMock.mockReset();
        maskSensitiveMock.mockClear();
        Object.defineProperty(document, "hidden", {
            configurable: true,
            get: () => false,
        });
        Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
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

    it("keeps existing row keys across tail append and older-page prepend", async () => {
        const state: MockState = {
            tailLines: ["INFO one", "INFO two"],
            tailOffsets: [20, 30],
            tailStartBytes: 20,
            tailNextBytes: 40,
            pendingLines: [],
            cursor: 40,
            olderCalls: [],
            olderLines: ["INFO zero"],
            olderOffsets: [10],
            olderStartBytes: 10,
        };
        installMock(state);
        await mountAndTick();

        const initialNodes = Array.from(container.querySelectorAll(".log-line"));
        expect(initialNodes).toHaveLength(2);

        // Live append: existing DOM rows are not remounted.
        state.pendingLines = ["INFO three"];
        state.pendingOffsets = [40];
        await advance(1500);
        let nodes = Array.from(container.querySelectorAll(".log-line"));
        expect(nodes).toHaveLength(3);
        expect(nodes[0]).toBe(initialNodes[0]);
        expect(nodes[1]).toBe(initialNodes[1]);

        // Prepending an older page keeps the current rows mounted and in place.
        await scrollToTop();
        expect(state.olderCalls).toEqual([{ beforeBytes: 20, maxLines: 200 }]);
        nodes = Array.from(container.querySelectorAll(".log-line"));
        expect(nodes).toHaveLength(4);
        expect(nodes[0].textContent).toContain("zero");
        expect(nodes[1]).toBe(initialNodes[0]);
        expect(nodes[2]).toBe(initialNodes[1]);
        expect(nodes[3].textContent).toContain("three");
    });

    it("falls back to index-based unique keys when offsets are absent", async () => {
        const state: MockState = {
            tailLines: ["INFO a"],
            tailOffsets: undefined,
            tailStartBytes: 0,
            tailNextBytes: 10,
            pendingLines: [],
            cursor: 10,
            olderCalls: [],
            olderLines: [],
            olderStartBytes: 0,
        };
        installMock(state);
        await mountAndTick();
        const first = container.querySelector(".log-line");

        state.pendingLines = ["INFO b"];
        state.pendingOffsets = undefined;
        await advance(1500);
        const nodes = Array.from(container.querySelectorAll(".log-line"));
        expect(nodes).toHaveLength(2);
        expect(nodes[0]).toBe(first);
    });

    it("starts a new key generation after file rotation or truncation", async () => {
        const state: MockState = {
            tailLines: ["INFO a"],
            tailOffsets: [0],
            tailStartBytes: 0,
            tailNextBytes: 10,
            pendingLines: [],
            cursor: 10,
            olderCalls: [],
            olderLines: [],
            olderStartBytes: 0,
        };
        installMock(state);
        await mountAndTick();
        const oldNode = container.querySelector(".log-line");

        // Cursor moves backwards (file truncated/rotated) and the new file's
        // first line reuses byte offset 0: keys must not collide.
        state.pendingLines = ["INFO rotated"];
        state.pendingOffsets = [0];
        state.pendingNextBytes = 5;
        await advance(1500);
        const nodes = Array.from(container.querySelectorAll(".log-line"));
        expect(nodes).toHaveLength(2);
        expect(nodes[0]).toBe(oldNode);
        expect(nodes[0].textContent).toContain("a");
        expect(nodes[1].textContent).toContain("rotated");
    });

    it("caps total resident lines when prepending older pages", async () => {
        const tailCount = 5990;
        const tailLines = Array.from({ length: tailCount }, (_, i) => `INFO t${i}`);
        const tailOffsets = Array.from({ length: tailCount }, (_, i) => 100000 + i * 10);
        const olderLines = Array.from({ length: 200 }, (_, i) => `INFO old${i}`);
        const olderOffsets = Array.from({ length: 200 }, (_, i) => i);
        const state: MockState = {
            tailLines,
            tailOffsets,
            tailStartBytes: 100000,
            tailNextBytes: 100000 + tailCount * 10,
            pendingLines: [],
            cursor: 100000 + tailCount * 10,
            olderCalls: [],
            olderLines,
            olderOffsets,
            olderStartBytes: 0,
        };
        installMock(state);
        await mountAndTick();
        expect(container.querySelectorAll(".log-line")).toHaveLength(tailCount);

        await scrollToTop();
        expect(state.olderCalls).toHaveLength(1);
        const nodes = Array.from(container.querySelectorAll(".log-line"));
        expect(nodes).toHaveLength(6000);
        // Only the newest 10 older lines fit under the hard cap, kept contiguous.
        expect(nodes[0].textContent).toContain("old190");
        expect(nodes[9].textContent).toContain("old199");
        expect(nodes[10].textContent).toContain("t0");

        // Further scroll-up attempts must not issue more read_log_before calls.
        await scrollToTop();
        expect(state.olderCalls).toHaveLength(1);
    });

    it("append landing during loadOlder shrinks the kept slice without a gap", async () => {
        const tailCount = 5800;
        const state: MockState = {
            tailLines: Array.from({ length: tailCount }, (_, i) => `INFO t${i}`),
            tailOffsets: Array.from({ length: tailCount }, (_, i) => 100000 + i * 10),
            tailStartBytes: 100000,
            tailNextBytes: 100000 + tailCount * 10,
            pendingLines: [],
            cursor: 100000 + tailCount * 10,
            olderCalls: [],
            olderLines: Array.from({ length: 200 }, (_, i) => `INFO old${i}`),
            olderOffsets: Array.from({ length: 200 }, (_, i) => 98000 + i * 10),
            olderStartBytes: 98000,
        };
        let openOlderGate!: () => void;
        state.olderGate = new Promise<void>((resolve) => {
            openOlderGate = resolve;
        });
        installMock(state);
        await mountAndTick();
        expect(container.querySelectorAll(".log-line")).toHaveLength(tailCount);

        // Scroll to top: the older page (room exactly 200) goes in
        // flight and stays there.
        await scrollToTop();
        expect(state.olderCalls).toEqual([{ beforeBytes: 100000, maxLines: 200 }]);

        // A live append of 150 lines lands mid-load, shrinking
        // the room to 50 before the page resolves.
        state.pendingLines = Array.from({ length: 150 }, (_, i) => `INFO n${i}`);
        await advance(1500);
        expect(container.querySelectorAll(".log-line")).toHaveLength(5950);

        await act(async () => {
            openOlderGate();
        });
        await flushMicrotasks();

        // Only the newest 50 older lines enter, contiguous with
        // the resident top; the buffer is exactly at the cap and
        // no older-page hint promises pages it cannot load.
        const nodes = Array.from(container.querySelectorAll(".log-line"));
        expect(nodes).toHaveLength(6000);
        expect(nodes[0].textContent).toContain("old150");
        expect(nodes[49].textContent).toContain("old199");
        expect(nodes[50].textContent).toContain("t0");
        expect(nodes[5999].textContent).toContain("n149");
        expect(container.querySelector(".log-older-hint")).toBeNull();

        // Further scroll-up attempts issue no more IPC.
        await scrollToTop();
        expect(state.olderCalls).toHaveLength(1);
    });

    it("rotation during loadOlder discards the pre-rotation older page", async () => {
        const state: MockState = {
            tailLines: ["INFO one", "INFO two"],
            tailOffsets: [20, 30],
            tailStartBytes: 20,
            tailNextBytes: 40,
            pendingLines: [],
            cursor: 40,
            olderCalls: [],
            olderLines: ["INFO zero"],
            olderOffsets: [10],
            olderStartBytes: 10,
        };
        let openOlderGate!: () => void;
        state.olderGate = new Promise<void>((resolve) => {
            openOlderGate = resolve;
        });
        installMock(state);
        await mountAndTick();

        await scrollToTop();
        expect(state.olderCalls).toHaveLength(1);

        // The file rotates while the older page is in flight: the
        // tail cursor moves backwards and a new-file line lands.
        state.pendingLines = ["INFO rotated"];
        state.pendingOffsets = [0];
        state.pendingNextBytes = 5;
        await advance(1500);
        expect(container.querySelectorAll(".log-line")).toHaveLength(3);

        await act(async () => {
            openOlderGate();
        });
        await flushMicrotasks();

        // The pre-rotation page neither prepends nor resurrects
        // its cursor: no zero line, no older hint, no more paging.
        const contents = Array.from(container.querySelectorAll(".log-line")).map(
            (n) => n.textContent ?? "",
        );
        expect(contents.some((c) => c.includes("zero"))).toBe(false);
        expect(contents[2]).toContain("rotated");
        expect(container.querySelector(".log-older-hint")).toBeNull();
        await scrollToTop();
        expect(state.olderCalls).toHaveLength(1);
    });

    it("caches masking and filter results across live appends", async () => {
        localStorage.setItem("logs_anon", "1");
        const state: MockState = {
            tailLines: ["INFO needle secretA", "INFO other secretB"],
            tailOffsets: [0, 20],
            tailStartBytes: 0,
            tailNextBytes: 40,
            pendingLines: [],
            cursor: 40,
            olderCalls: [],
            olderLines: [],
            olderStartBytes: 0,
        };
        installMock(state);
        await mountAndTick();
        expect(maskSensitiveMock).toHaveBeenCalledTimes(2);

        // Filter for "needle" through the real input handler.
        const input = container.querySelector<HTMLInputElement>(".log-filter-input");
        expect(input).not.toBeNull();
        const valueSetter = Object.getOwnPropertyDescriptor(
            HTMLInputElement.prototype,
            "value",
        )?.set;
        await act(async () => {
            if (input && valueSetter) {
                valueSetter.call(input, "needle");
                input.dispatchEvent(new Event("input", { bubbles: true }));
            }
        });
        await flushMicrotasks();
        let contents = Array.from(
            container.querySelectorAll(".log-line .log-content"),
        ).map((n) => n.textContent ?? "");
        expect(contents).toHaveLength(1);
        expect(contents[0]).toContain("***A");

        // Appending a non-matching line masks only the new line.
        state.pendingLines = ["INFO plain secretC"];
        state.pendingOffsets = [40];
        await advance(1500);
        expect(maskSensitiveMock).toHaveBeenCalledTimes(3);
        contents = Array.from(container.querySelectorAll(".log-line .log-content")).map(
            (n) => n.textContent ?? "",
        );
        expect(contents).toHaveLength(1);
        expect(contents[0]).toContain("***A");

        // Appending a matching line still masks only that new line.
        state.pendingLines = ["INFO needle secretD"];
        state.pendingOffsets = [60];
        await advance(800);
        expect(maskSensitiveMock).toHaveBeenCalledTimes(4);
        contents = Array.from(container.querySelectorAll(".log-line .log-content")).map(
            (n) => n.textContent ?? "",
        );
        expect(contents).toHaveLength(2);
        expect(contents[0]).toContain("***A");
        expect(contents[1]).toContain("***D");
    });

    it("stale remembered-pick check does not delete a newer pick", async () => {
        // Remembered pick /old/mpv.log is being existence-checked
        // when the user picks /new/mpv.log; the old check then
        // resolves "missing" late and must not delete the new
        // pick from storage or state.
        localStorage.setItem("logs_mpv_custom_path", "/old/mpv.log");
        let resolveExists: (exists: boolean) => void = () => {};
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_log_paths") {
                return Promise.resolve({
                    app_log: "/tmp/app.log",
                    mpv_log: "/tmp/mpv.log",
                });
            }
            if (cmd === "path_exists") {
                return new Promise<boolean>((resolve) => {
                    resolveExists = resolve;
                });
            }
            if (cmd === "tail_log") {
                return Promise.resolve({
                    lines: [],
                    offsets: [],
                    start_bytes: 0,
                    next_bytes: 0,
                });
            }
            return Promise.resolve(null);
        });
        openMock.mockResolvedValue("/new/mpv.log");

        await act(async () => {
            root.render(<Logs active source="mpv" addToast={() => {}} />);
        });
        await flushMicrotasks();

        // The pick button carries the effective path as its tip.
        const btn = [...container.querySelectorAll("button")].find(
            (b) => b.getAttribute("data-tip") === "/old/mpv.log",
        );
        if (!btn) throw new Error("pick mpv log button not found");
        await act(async () => {
            btn.click();
        });
        await flushMicrotasks();
        expect(localStorage.getItem("logs_mpv_custom_path")).toBe("/new/mpv.log");

        await act(async () => {
            resolveExists(false);
        });
        await flushMicrotasks();
        expect(localStorage.getItem("logs_mpv_custom_path")).toBe("/new/mpv.log");
    });

    it("late mpv path resolution does not reset the app buffer", async () => {
        // get_log_paths resolves after the app tail page is on
        // screen. The mpv path moving underneath the app source
        // is not a buffer-identity change: no reset, no tail
        // reload, same rows, poll cursor intact.
        let resolvePaths: (paths: {
            app_log: string;
            mpv_log: string;
        }) => void = () => {};
        const tailPaths: unknown[] = [];
        const pollCursors: unknown[] = [];
        invokeMock.mockImplementation((cmd: string, args?: unknown) => {
            if (cmd === "get_log_paths") {
                return new Promise((resolve) => {
                    resolvePaths = resolve;
                });
            }
            if (cmd === "tail_log") {
                tailPaths.push((args as { path?: unknown })?.path);
                return Promise.resolve({
                    lines: ["INFO one", "INFO two"],
                    offsets: [0, 20],
                    start_bytes: 0,
                    next_bytes: 40,
                });
            }
            if (cmd === "get_log_lines") {
                pollCursors.push((args as { sinceBytes?: unknown })?.sinceBytes);
                return Promise.resolve({ lines: [], offsets: [], next_bytes: 40 });
            }
            return Promise.resolve(null);
        });
        await mountAndTick();
        const nodesBefore = Array.from(container.querySelectorAll(".log-line"));
        expect(nodesBefore).toHaveLength(2);
        expect(tailPaths).toEqual([null]);

        await act(async () => {
            resolvePaths({ app_log: "/tmp/app.log", mpv_log: "/tmp/mpv.log" });
        });
        await flushMicrotasks();
        await advance(1500);

        expect(tailPaths).toEqual([null]);
        const nodesAfter = Array.from(container.querySelectorAll(".log-line"));
        expect(nodesAfter).toHaveLength(2);
        expect(nodesAfter[0]).toBe(nodesBefore[0]);
        expect(nodesAfter[1]).toBe(nodesBefore[1]);
        expect(pollCursors.length).toBeGreaterThan(0);
        expect(pollCursors.every((cursor) => cursor === 40)).toBe(true);
    });

    it("mpv source loads on late path resolution and resets on a different pick", async () => {
        let resolvePaths: (paths: {
            app_log: string;
            mpv_log: string;
        }) => void = () => {};
        const tailPaths: unknown[] = [];
        invokeMock.mockImplementation((cmd: string, args?: unknown) => {
            if (cmd === "get_log_paths") {
                return new Promise((resolve) => {
                    resolvePaths = resolve;
                });
            }
            if (cmd === "tail_log") {
                const path = (args as { path?: string })?.path;
                tailPaths.push(path);
                return Promise.resolve({
                    lines: [`INFO from ${path}`],
                    offsets: [0],
                    start_bytes: 0,
                    next_bytes: 10,
                });
            }
            if (cmd === "get_log_lines") {
                return Promise.resolve({ lines: [], offsets: [], next_bytes: 10 });
            }
            return Promise.resolve(null);
        });
        openMock.mockReset();
        openMock.mockResolvedValue("/picked/other.log");

        await act(async () => {
            root.render(<Logs active source="mpv" addToast={() => {}} />);
        });
        await advance(0);
        // No mpv file known yet: nothing to tail.
        expect(tailPaths).toEqual([]);

        await act(async () => {
            resolvePaths({ app_log: "/tmp/app.log", mpv_log: "/tmp/mpv.log" });
        });
        await flushMicrotasks();
        await advance(0);
        expect(tailPaths).toEqual(["/tmp/mpv.log"]);
        expect(container.querySelector(".log-line")?.textContent).toContain(
            "/tmp/mpv.log",
        );

        const btn = [...container.querySelectorAll("button")].find(
            (b) => b.getAttribute("data-tip") === "/tmp/mpv.log",
        );
        if (!btn) throw new Error("pick mpv log button not found");
        await act(async () => {
            btn.click();
        });
        await flushMicrotasks();
        await advance(0);
        expect(tailPaths).toEqual(["/tmp/mpv.log", "/picked/other.log"]);
        const nodes = Array.from(container.querySelectorAll(".log-line"));
        expect(nodes).toHaveLength(1);
        expect(nodes[0].textContent).toContain("/picked/other.log");
    });

    it("mpv log dialog rejection toasts and still disarms focus suppression", async () => {
        invokeMock.mockImplementation((cmd: string) => {
            if (cmd === "get_log_paths") {
                return Promise.resolve({
                    app_log: "/tmp/app.log",
                    mpv_log: "/tmp/mpv.log",
                });
            }
            if (cmd === "tail_log") {
                return Promise.resolve({
                    lines: [],
                    offsets: [],
                    start_bytes: 0,
                    next_bytes: 0,
                });
            }
            return Promise.resolve(null);
        });
        openMock.mockReset();
        openMock.mockRejectedValue("dialog exploded");
        disarmSuppressionMock.mockClear();
        const addToast = vi.fn();

        await act(async () => {
            root.render(<Logs active source="mpv" addToast={addToast} />);
        });
        await flushMicrotasks();
        const btn = [...container.querySelectorAll("button")].find(
            (b) => b.getAttribute("data-tip") === "/tmp/mpv.log",
        );
        if (!btn) throw new Error("pick mpv log button not found");
        await act(async () => {
            btn.click();
        });
        await flushMicrotasks();

        expect(addToast).toHaveBeenCalledWith("dialog exploded", true);
        expect(disarmSuppressionMock).toHaveBeenCalledTimes(1);
        expect(localStorage.getItem("logs_mpv_custom_path")).toBeNull();
    });
});
