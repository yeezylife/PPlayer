import { act, useEffect, useRef, useState, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock, openUrlMock } = vi.hoisted(() => ({
    invokeMock: vi.fn(),
    openUrlMock: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: openUrlMock }));
// useDocumentVisible seeds from the native window and follows the
// backend visibility event; both need a Tauri runtime, so stub them
// as a permanently visible window with no events.
vi.mock("@tauri-apps/api/window", () => ({
    getCurrentWindow: () => ({ isVisible: () => Promise.resolve(true) }),
}));
vi.mock("@tauri-apps/api/event", () => ({
    listen: () => Promise.resolve(() => {}),
}));

import Overview from "./Overview";

const HOME_CURTAIN_KEY = "kiseki-home-curtain";

class ResizeObserverStub {
    observe() {}
    unobserve() {}
    disconnect() {}
}

const noop = () => {};

interface JumpApi {
    jump: () => void;
}

let consumedSeqs: number[] = [];

type SyncRecordFixture = Record<string, unknown>;

function makeLocalOnlyRecord(id = 202): SyncRecordFixture {
    return {
        id,
        timestamp_ms: Date.now(),
        title: "本地-only 影片",
        series_title: "本地-only 影片",
        season_label: null,
        watched_summary: "",
        backfill_count: 0,
        is_movie: true,
        results: [],
        playback: { server: "jellyfin", web_url: null },
    };
}

function makeFailedRecord(id: number): SyncRecordFixture {
    return {
        id,
        timestamp_ms: Date.now(),
        title: `失败番剧 ${id}`,
        series_title: `失败番剧 ${id}`,
        season_label: "S1",
        watched_summary: "E1",
        backfill_count: 0,
        is_movie: false,
        results: [
            {
                platform: "trakt",
                outcome: {
                    kind: "failed",
                    target_title: `失败番剧 ${id}`,
                    reason: "unmatched",
                    url: null,
                },
            },
        ],
        playback: null,
    };
}

function makeRecord(id = 101): SyncRecordFixture {
    return {
        id,
        timestamp_ms: Date.now(),
        title: "测试番剧",
        series_title: "测试番剧",
        season_label: "S1",
        watched_summary: "E1",
        backfill_count: 0,
        is_movie: false,
        results: [
            {
                platform: "bangumi",
                outcome: {
                    kind: "succeeded",
                    target_title: "测试番剧",
                    current_summary: "E1",
                    backfill_summary: "",
                    backfill_count: 0,
                    backfill_single_segment: true,
                    episodes_summary: "E1",
                    url: null,
                },
            },
        ],
        playback: null,
    };
}

let syncHoldNext = false;
let syncGates: (() => void)[] = [];
let clearSyncsFails = false;

function setupInvoke(records: SyncRecordFixture[]) {
    syncHoldNext = false;
    syncGates = [];
    clearSyncsFails = false;
    // Local semantics: `get_recent_syncs` returns the record list
    // directly (no page/total/today_total aggregate), capped by the
    // backend at the 20 most recent records (SYNC_HISTORY_MAX).
    const recentSyncs = () => records.slice(0, 20);
    invokeMock.mockImplementation((command: string) => {
        if (command === "get_config") {
            return Promise.resolve({
                bangumi_enabled: true,
                bangumi_enable_host: ".",
                bangumi_access_token: "t",
            });
        }
        if (command === "get_recent_syncs") {
            if (syncHoldNext) {
                syncHoldNext = false;
                return new Promise((resolve) => {
                    syncGates.push(() => resolve(recentSyncs()));
                });
            }
            return Promise.resolve(recentSyncs());
        }
        if (command === "clear_recent_syncs") {
            return clearSyncsFails
                ? Promise.reject(new Error("clear failed"))
                : Promise.resolve(null);
        }
        return Promise.resolve(null);
    });
    // Releases the oldest held get_recent_syncs, so overlapping
    // refreshes can be completed out of order.
    return () => {
        syncGates.shift()?.();
    };
}

function Harness({
    apiRef,
    staticMotion = false,
    dialPaused = false,
    running = true,
    initialJump = null,
    onOpenSyncNotify,
}: {
    apiRef: { current: JumpApi | null };
    staticMotion?: boolean;
    dialPaused?: boolean;
    running?: boolean;
    initialJump?: { seq: number } | null;
    onOpenSyncNotify?: () => void;
}) {
    const [jump, setJump] = useState<{ seq: number } | null>(initialJump ?? null);
    const seqRef = useRef(initialJump?.seq ?? 0);
    useEffect(() => {
        apiRef.current = {
            jump: () => setJump({ seq: ++seqRef.current }),
        };
    }, [apiRef]);
    return (
        <Overview
            addToast={noop}
            status={{ running, port: 58000, uptime_secs: running ? 12 : null }}
            staticMotion={staticMotion}
            dialPaused={dialPaused}
            onOpenBangumiMapping={noop}
            onOpenSync={noop}
            onOpenSyncNotify={onOpenSyncNotify}
            onToggleService={noop}
            pendingTimelineJump={jump}
            onConsumeTimelineJump={(seq) => {
                consumedSeqs.push(seq);
                setJump((prev) => (prev && prev.seq === seq ? null : prev));
            }}
        />
    );
}

let container: HTMLDivElement;
let root: Root;

async function mount(node: ReactNode) {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
        root.render(node);
    });
}

async function unmount() {
    await act(async () => {
        root.unmount();
    });
    container.remove();
}

async function waitFor(check: () => void, timeout = 2000) {
    const start = Date.now();
    let lastError: unknown;
    for (;;) {
        try {
            check();
            return;
        } catch (error) {
            lastError = error;
            if (Date.now() - start > timeout) throw lastError;
            await act(async () => {
                await new Promise((resolve) => setTimeout(resolve, 15));
            });
        }
    }
}

const stage = () => container.querySelector<HTMLElement>(".ov-stage");
const trail = () => container.querySelector<HTMLElement>(".ov-trail");
const curtain = () => container.querySelector<HTMLElement>(".ov-curtain");

describe("Overview notification timeline jump", () => {
    beforeEach(() => {
        localStorage.clear();
        consumedSeqs = [];
        invokeMock.mockReset();
        openUrlMock.mockReset();
        Object.assign(globalThis, {
            IS_REACT_ACT_ENVIRONMENT: true,
            ResizeObserver: ResizeObserverStub,
        });
    });

    it("animates the curtain open when a notification jump arrives on a mounted dial with a saved closed pref", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "closed");
        const release = setupInvoke([makeRecord()]);
        const apiRef: { current: JumpApi | null } = { current: null };

        await mount(<Harness apiRef={apiRef} />);
        await waitFor(() => {
            expect(stage()?.classList.contains("is-closed")).toBe(true);
            expect(trail()?.hasAttribute("inert")).toBe(true);
            expect(trail()?.getAttribute("aria-hidden")).toBe("true");
        });

        // Hold the jump's refresh so we can prove the layout effect neither
        // settles nor drags the curtain back while the jump is pending.
        syncHoldNext = true;
        await act(async () => {
            apiRef.current?.jump();
        });
        await act(async () => {
            await new Promise((resolve) => setTimeout(resolve, 25));
        });
        expect(stage()?.classList.contains("is-closed")).toBe(true);
        expect(curtain()?.style.transition ?? "").not.toContain("420ms");
        expect(curtain()?.style.transform ?? "").toMatch(/translate3d\([^,]+,\s*0%/);

        await act(async () => {
            release();
            await Promise.resolve();
        });
        await waitFor(() => {
            expect(stage()?.classList.contains("is-open")).toBe(true);
            expect(trail()?.hasAttribute("inert")).toBe(false);
            expect(trail()?.getAttribute("aria-hidden")).toBe("false");
        });
        expect(curtain()?.style.transition ?? "").toContain("420ms");
        expect(curtain()?.style.transform ?? "").toContain("-100%");

        // Consumed only after the 460ms transition window, then stays open.
        expect(consumedSeqs).toEqual([]);
        await waitFor(() => expect(consumedSeqs).toEqual([1]), 1500);
        await act(async () => {
            await new Promise((resolve) => setTimeout(resolve, 30));
        });
        expect(stage()?.classList.contains("is-open")).toBe(true);
        expect(curtain()?.style.transform ?? "").toContain("-100%");
        // Transient reveal: the saved preference is not rewritten.
        expect(localStorage.getItem(HOME_CURTAIN_KEY)).toBe("closed");
        await unmount();
    });

    it("manual open while a jump refresh is in flight wins over the jump", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "closed");
        const release = setupInvoke([makeRecord()]);
        const apiRef: { current: JumpApi | null } = { current: null };

        await mount(<Harness apiRef={apiRef} />);
        await waitFor(() => expect(stage()?.classList.contains("is-closed")).toBe(true));

        syncHoldNext = true;
        await act(async () => {
            apiRef.current?.jump();
        });
        // User opens by hand before the jump refresh lands.
        await act(async () => {
            container.querySelector<HTMLButtonElement>(".curtain-lift")?.click();
        });
        await waitFor(() => expect(stage()?.classList.contains("is-open")).toBe(true));
        expect(localStorage.getItem(HOME_CURTAIN_KEY)).toBe("open");

        await act(async () => {
            release();
            await Promise.resolve();
        });
        await waitFor(() => expect(consumedSeqs).toEqual([1]), 1500);
        // Still open by the user's own persisted choice.
        expect(stage()?.classList.contains("is-open")).toBe(true);
        expect(localStorage.getItem(HOME_CURTAIN_KEY)).toBe("open");
        await unmount();
    });

    it("manual close while a jump refresh is in flight wins visually and logically", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "open");
        const release = setupInvoke([makeRecord()]);
        const apiRef: { current: JumpApi | null } = { current: null };

        await mount(<Harness apiRef={apiRef} />);
        await waitFor(() => expect(stage()?.classList.contains("is-open")).toBe(true));

        syncHoldNext = true;
        await act(async () => {
            apiRef.current?.jump();
        });
        // User closes by hand before the jump refresh lands: the
        // transform must settle closed at once, not wait for the
        // jump's refresh while class/inert already flipped.
        await act(async () => {
            container.querySelector<HTMLButtonElement>(".curtain-pull")?.click();
        });
        await waitFor(() => expect(stage()?.classList.contains("is-closed")).toBe(true));
        expect(curtain()?.style.transform ?? "").toMatch(/translate3d\([^,]+,\s*0%/);
        expect(localStorage.getItem(HOME_CURTAIN_KEY)).toBe("closed");

        await act(async () => {
            release();
            await Promise.resolve();
        });
        await waitFor(() => expect(consumedSeqs).toEqual([1]), 1500);
        // The late jump refresh must not reopen over the manual close.
        expect(stage()?.classList.contains("is-closed")).toBe(true);
        expect(curtain()?.style.transform ?? "").toMatch(/translate3d\([^,]+,\s*0%/);
        expect(localStorage.getItem(HOME_CURTAIN_KEY)).toBe("closed");
        await unmount();
    });

    it("a jump refresh superseded by the poll waits for the poll instead of swallowing the jump", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "closed");
        const records: SyncRecordFixture[] = [];
        const release = setupInvoke(records);
        const apiRef: { current: JumpApi | null } = { current: null };

        vi.useFakeTimers();
        try {
            await mount(<Harness apiRef={apiRef} />);
            await act(async () => {
                await vi.advanceTimersByTimeAsync(0);
            });
            expect(stage()?.classList.contains("is-closed")).toBe(true);

            // Hold the jump's refresh, then let the 5s poll start a
            // newer refresh that supersedes it, also held.
            syncHoldNext = true;
            await act(async () => {
                apiRef.current?.jump();
            });
            syncHoldNext = true;
            await act(async () => {
                await vi.advanceTimersByTimeAsync(5_000);
            });

            // The older jump refresh returns first, still seeing an
            // empty history: stale must not settle as an
            // authoritative failure and consume the jump.
            await act(async () => {
                release();
                await Promise.resolve();
            });
            expect(consumedSeqs).toEqual([]);
            expect(stage()?.classList.contains("is-closed")).toBe(true);

            // The poll then reads the just-written record; the jump
            // settles on that outcome and reveals the timeline.
            records.push(makeRecord());
            await act(async () => {
                release();
                await Promise.resolve();
            });
            await act(async () => {
                await vi.advanceTimersByTimeAsync(600);
            });
            expect(stage()?.classList.contains("is-open")).toBe(true);
            expect(consumedSeqs).toEqual([1]);
            expect(localStorage.getItem(HOME_CURTAIN_KEY)).toBe("closed");
            await unmount();
        } finally {
            vi.useRealTimers();
        }
    });

    it("initiating a history clear cancels a pending reveal even when the clear fails", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "closed");
        const release = setupInvoke([makeRecord()]);
        const apiRef: { current: JumpApi | null } = { current: null };

        vi.useFakeTimers();
        try {
            await mount(<Harness apiRef={apiRef} />);
            await act(async () => {
                await vi.advanceTimersByTimeAsync(0);
            });
            expect(stage()?.classList.contains("is-closed")).toBe(true);

            // Notification jump with its refresh held: the pending
            // reveal is registered but not yet settled.
            syncHoldNext = true;
            await act(async () => {
                apiRef.current?.jump();
            });

            // The user initiates clearing history (two-click
            // confirm) and the clear fails. Initiating the clear
            // must cancel the pending reveal deterministically —
            // the jump intent is about to be consumed as
            // epoch-stale, and a reveal left behind would be
            // consumed by the next poll finding records, opening
            // the curtain late over the user's clear.
            clearSyncsFails = true;
            await act(async () => {
                // The clear button sits in the inert trail while the
                // curtain is closed, so a real pointer cannot reach
                // it in this state; dispatch synthetically to
                // exercise the handler state machine (the residual
                // shape is exactly a synthetic/racing click).
                const clearBtn =
                    container.querySelector<HTMLButtonElement>(".tl-clear-btn");
                clearBtn?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
            });
            await act(async () => {
                container
                    .querySelector<HTMLButtonElement>(".tl-clear-btn")
                    ?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
                await vi.advanceTimersByTimeAsync(0);
            });

            // The held jump refresh lands epoch-stale and consumes
            // the intent without opening.
            await act(async () => {
                release();
                await vi.advanceTimersByTimeAsync(0);
            });
            expect(consumedSeqs).toEqual([1]);
            expect(stage()?.classList.contains("is-closed")).toBe(true);

            // The next poll still finds the records (the clear
            // failed); it must not revive the cancelled reveal.
            await act(async () => {
                await vi.advanceTimersByTimeAsync(5_600);
            });
            expect(stage()?.classList.contains("is-closed")).toBe(true);
            expect(stage()?.classList.contains("is-open")).toBe(false);
            expect(localStorage.getItem(HOME_CURTAIN_KEY)).toBe("closed");
            await unmount();
        } finally {
            vi.useRealTimers();
        }
    });

    it("a reveal expired by a poll past its TTL is not revived by the jump refresh", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "closed");
        const release = setupInvoke([makeRecord()]);
        const apiRef: { current: JumpApi | null } = { current: null };

        await mount(<Harness apiRef={apiRef} />);
        await waitFor(() => expect(stage()?.classList.contains("is-closed")).toBe(true));

        syncHoldNext = true;
        await act(async () => {
            apiRef.current?.jump();
        });
        // The jump refresh hangs past the reveal TTL; the 5s poll
        // settles the pending reveal as expired. Its pending=null
        // must not read as poll-consumed when the jump refresh
        // finally lands.
        const nowSpy = vi
            .spyOn(performance, "now")
            .mockImplementation(() => Date.now() + 60_000);
        try {
            // Real 5s poll (the interval predates any fake clock).
            // Recorded 2027-01-01: this real wait stays — fake
            // timers here risk new flakiness for a 5s CI saving.
            await act(async () => {
                await new Promise((resolve) => setTimeout(resolve, 5_300));
            });
            await act(async () => {
                release();
                await Promise.resolve();
            });
        } finally {
            nowSpy.mockRestore();
        }
        await waitFor(() => expect(consumedSeqs).toEqual([1]), 1500);
        expect(stage()?.classList.contains("is-closed")).toBe(true);
        expect(curtain()?.style.transform ?? "").toMatch(/translate3d\([^,]+,\s*0%/);
        expect(localStorage.getItem(HOME_CURTAIN_KEY)).toBe("closed");
        await unmount();
    }, 15_000);

    it("plays the curtain animation when Overview mounts fresh with a pending jump", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "closed");
        setupInvoke([makeRecord()]);
        const apiRef: { current: JumpApi | null } = { current: null };

        await mount(<Harness apiRef={apiRef} initialJump={{ seq: 1 }} />);
        await waitFor(() => {
            expect(stage()?.classList.contains("is-open")).toBe(true);
            expect(trail()?.hasAttribute("inert")).toBe(false);
            expect(trail()?.getAttribute("aria-hidden")).toBe("false");
        });
        expect(curtain()?.style.transition ?? "").toContain("420ms");
        expect(curtain()?.style.transform ?? "").toContain("-100%");
        await waitFor(() => expect(consumedSeqs).toEqual([1]), 1500);
        await unmount();
    });

    it("reveals immediately without a transition under static motion", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "closed");
        setupInvoke([makeRecord()]);
        const apiRef: { current: JumpApi | null } = { current: null };

        await mount(<Harness apiRef={apiRef} staticMotion initialJump={{ seq: 1 }} />);
        await waitFor(() => {
            expect(stage()?.classList.contains("is-open")).toBe(true);
            expect(curtain()?.style.transition).toBe("none");
            expect(curtain()?.style.transform ?? "").toContain("-100%");
        });
        await waitFor(() => expect(consumedSeqs).toEqual([1]), 600);
        await unmount();
    });

    it("scrolls to top and consumes immediately when the timeline is already open", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "open");
        setupInvoke([makeRecord()]);
        const apiRef: { current: JumpApi | null } = { current: null };

        await mount(<Harness apiRef={apiRef} />);
        await waitFor(() => expect(stage()?.classList.contains("is-open")).toBe(true));
        await act(async () => {
            apiRef.current?.jump();
        });
        await waitFor(() => expect(consumedSeqs).toEqual([1]), 600);
        expect(curtain()?.style.transition).toBe("none");
        expect(stage()?.classList.contains("is-open")).toBe(true);
        await unmount();
    });

    it("renders the digest failure entry and cycles today's failed rows", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "closed");
        setupInvoke([makeFailedRecord(1), makeRecord(2), makeFailedRecord(3)]);
        const apiRef: { current: JumpApi | null } = { current: null };

        await mount(<Harness apiRef={apiRef} />);
        await waitFor(() => expect(stage()?.classList.contains("is-closed")).toBe(true));
        await waitFor(() => {
            const failBtn = container.querySelector<HTMLElement>(".digest-fail-btn");
            expect(failBtn?.textContent).toContain("2 条失败");
        });

        // First failure entry click opens the curtain and flashes row 1.
        await act(async () => {
            container.querySelector<HTMLButtonElement>(".digest-fail-btn")?.click();
        });
        await waitFor(() => {
            expect(stage()?.classList.contains("is-open")).toBe(true);
            expect(
                container
                    .querySelector(".tl-row.is-flash")
                    ?.getAttribute("data-record-id"),
            ).toBe("1");
        });

        // Next failure click cycles to the second failed row.
        await act(async () => {
            container.querySelector<HTMLButtonElement>(".day-fail-btn")?.click();
        });
        await waitFor(() =>
            expect(
                container
                    .querySelector(".tl-row.is-flash")
                    ?.getAttribute("data-record-id"),
            ).toBe("3"),
        );
        await unmount();
    });

    it("shows at most the 20 records get_recent_syncs returns in today's digest", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "closed");
        // 35 records exist, but the backend list is capped at the 20
        // most recent and there is no today_total aggregate, so the
        // digest can only ever report those 20 — no "+N" overflow.
        setupInvoke(Array.from({ length: 35 }, (_, i) => makeRecord(i + 1)));
        const apiRef: { current: JumpApi | null } = { current: null };

        await mount(<Harness apiRef={apiRef} />);
        await waitFor(() => expect(stage()?.classList.contains("is-closed")).toBe(true));
        await waitFor(() => {
            expect(container.querySelectorAll(".dtick").length).toBe(20);
            expect(container.querySelector(".tick-more")).toBeNull();
            expect(container.querySelector(".digest-count")?.textContent).toContain("20");
            expect(container.querySelectorAll(".tl-row").length).toBe(20);
        });
        await unmount();
    });

    it("counts only today's visible records in the digest total", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "closed");
        const yesterday = Date.now() - 24 * 60 * 60 * 1000;
        setupInvoke([
            makeRecord(1),
            makeRecord(2),
            makeRecord(3),
            { ...makeRecord(4), timestamp_ms: yesterday },
            { ...makeRecord(5), timestamp_ms: yesterday },
        ]);
        const apiRef: { current: JumpApi | null } = { current: null };

        await mount(<Harness apiRef={apiRef} />);
        await waitFor(() => expect(stage()?.classList.contains("is-closed")).toBe(true));
        await waitFor(() => {
            expect(container.querySelectorAll(".dtick").length).toBe(3);
            expect(container.querySelector(".tick-more")).toBeNull();
            expect(container.querySelector(".digest-count")?.textContent).toContain("3");
            expect(container.querySelectorAll(".tl-row").length).toBe(5);
        });
        await unmount();
    });

    it("keeps non-link nodes keyboard focusable with the node tooltip trigger", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "open");
        setupInvoke([makeLocalOnlyRecord()]);
        const apiRef: { current: JumpApi | null } = { current: null };

        await mount(<Harness apiRef={apiRef} />);
        await waitFor(() => expect(stage()?.classList.contains("is-open")).toBe(true));
        const node = container.querySelector<HTMLElement>(".tl-node-wrap");
        expect(node).not.toBeNull();
        expect(node?.getAttribute("tabindex")).toBe("0");
        expect(node?.getAttribute("role")).toBe("img");
        expect(node?.getAttribute("aria-label")).toContain("本地-only 影片");
        expect(node?.getAttribute("data-tip")).toContain("本地-only 影片");
        const row = container.querySelector<HTMLElement>(".tl-row");
        expect(row?.hasAttribute("tabindex")).toBe(false);
        const title = container.querySelector<HTMLElement>(".tl-title");
        expect(title?.hasAttribute("data-tip")).toBe(false);
        expect(title?.hasAttribute("tabindex")).toBe(false);
        await unmount();
    });

    it("starts curtain drag only from the lift control, not from the dial", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "closed");
        setupInvoke([makeRecord()]);
        const apiRef: { current: JumpApi | null } = { current: null };

        await mount(<Harness apiRef={apiRef} />);
        await waitFor(() => expect(stage()?.classList.contains("is-closed")).toBe(true));

        const pointer = (target: EventTarget, type: string, clientY: number) => {
            const ev = new MouseEvent(type, {
                bubbles: true,
                clientX: 100,
                clientY,
                button: 0,
                // Primary button held: a move reporting no buttons is
                // treated as a missed pointerup (zombie drag) and
                // cancels instead of tracking.
                buttons: 1,
            });
            Object.defineProperty(ev, "isPrimary", { value: true });
            Object.defineProperty(ev, "pointerId", { value: 1 });
            target.dispatchEvent(ev);
        };

        // A drag that begins on the dial must not pull the curtain.
        await act(async () => {
            pointer(
                container.querySelector(".dial-core-content") as HTMLElement,
                "pointerdown",
                400,
            );
            pointer(window, "pointermove", 300);
        });
        expect(stage()?.classList.contains("is-dragging")).toBe(false);
        expect(curtain()?.style.transform ?? "").toMatch(/translate3d\([^,]+,\s*0%/);

        // The same gesture on the lift control does start the curtain pull.
        await act(async () => {
            pointer(
                container.querySelector(".curtain-lift") as HTMLElement,
                "pointerdown",
                400,
            );
            pointer(window, "pointermove", 300);
        });
        await waitFor(() =>
            expect(stage()?.classList.contains("is-dragging")).toBe(true),
        );
        await unmount();
    });

    it("uses loaded records when the notification refresh fails instead of closing", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "closed");
        setupInvoke([makeRecord()]);
        const apiRef: { current: JumpApi | null } = { current: null };

        await mount(<Harness apiRef={apiRef} />);
        await waitFor(() => expect(stage()?.classList.contains("is-closed")).toBe(true));

        // Make the post-click refresh fail while the already loaded record exists.
        invokeMock.mockImplementation((command: string) => {
            if (command === "get_recent_syncs") {
                return Promise.reject(new Error("ipc down"));
            }
            return Promise.resolve(null);
        });

        await act(async () => {
            apiRef.current?.jump();
        });
        await waitFor(() => expect(stage()?.classList.contains("is-open")).toBe(true));
        await waitFor(() => expect(consumedSeqs).toEqual([1]), 1500);
        expect(curtain()?.style.transform ?? "").toContain("-100%");
        await unmount();
    });

    it("keeps the dial and consumes the intent when a refresh returns no records", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "closed");
        setupInvoke([]);
        const apiRef: { current: JumpApi | null } = { current: null };

        await mount(<Harness apiRef={apiRef} initialJump={{ seq: 1 }} />);
        await waitFor(() => expect(consumedSeqs).toEqual([1]), 1000);
        expect(stage()?.classList.contains("is-closed")).toBe(true);
        expect(stage()?.classList.contains("is-open")).toBe(false);
        expect(curtain()?.style.transform ?? "").toMatch(/translate3d\([^,]+,\s*0%/);
        await unmount();
    });

    it("splits the dial into independent compositor layers and pauses on all states", async () => {
        localStorage.setItem(HOME_CURTAIN_KEY, "closed");
        setupInvoke([makeRecord()]);
        const apiRef: { current: JumpApi | null } = { current: null };

        // Running, closed, visible, active -> independent spinning layers.
        await mount(<Harness apiRef={apiRef} />);
        await waitFor(() => expect(stage()?.classList.contains("is-closed")).toBe(true));
        expect(
            container.querySelector("svg.dial-layer.dial-ring-outer.dial-spin-ccw"),
        ).not.toBeNull();
        expect(
            container.querySelector("svg.dial-layer.dial-ring-mid.dial-spin-cw"),
        ).not.toBeNull();
        expect(container.querySelector("svg.dial-layer.dial-core-bg")).not.toBeNull();
        expect(
            container.querySelector(".dial-hero")?.classList.contains("is-spinning"),
        ).toBe(true);

        // Blur / minimize pause keeps full opacity (is-paused, not is-stopped).
        await act(async () => {
            root.render(<Harness apiRef={apiRef} dialPaused />);
        });
        expect(
            container.querySelector(".dial-hero")?.classList.contains("is-paused"),
        ).toBe(true);
        expect(
            container.querySelector(".dial-hero")?.classList.contains("is-stopped"),
        ).toBe(false);
        expect(
            container.querySelector(".dial-hero")?.classList.contains("is-spinning"),
        ).toBe(false);

        // Static motion pauses rotation.
        await act(async () => {
            root.render(<Harness apiRef={apiRef} staticMotion />);
        });
        expect(
            container.querySelector(".dial-hero")?.classList.contains("is-paused"),
        ).toBe(true);

        // Offline stops rotation with is-stopped class.
        await act(async () => {
            root.render(<Harness apiRef={apiRef} running={false} />);
        });
        expect(
            container.querySelector(".dial-hero")?.classList.contains("is-stopped"),
        ).toBe(true);
        expect(
            container.querySelector(".dial-hero")?.classList.contains("is-spinning"),
        ).toBe(false);
        await unmount();
    });

    it("timeline notification entry jumps to sync-notify settings", async () => {
        setupInvoke([makeRecord()]);
        const apiRef: { current: JumpApi | null } = { current: null };
        const onOpenSyncNotify = vi.fn();
        await mount(<Harness apiRef={apiRef} onOpenSyncNotify={onOpenSyncNotify} />);
        let entry: HTMLButtonElement | undefined;
        await waitFor(() => {
            entry = [...container.querySelectorAll("button")].find(
                (b) => b.textContent === "同步结果通知",
            );
            expect(entry).toBeDefined();
        });
        await act(async () => {
            entry?.click();
        });
        expect(onOpenSyncNotify).toHaveBeenCalledTimes(1);
        await unmount();
    });
});
