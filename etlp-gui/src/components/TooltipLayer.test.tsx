import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { beforeEach, describe, expect, it } from "vitest";
import { TooltipLayer } from "./TooltipLayer";

let container: HTMLDivElement;
let root: Root;

async function mountLayer() {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
        root.render(
            <div>
                <button id="tip-a" type="button" data-tip="Alpha">
                    A
                </button>
                <button id="tip-b" type="button" data-tip="Beta">
                    B
                </button>
                <TooltipLayer />
            </div>,
        );
    });
}

async function unmountLayer() {
    await act(async () => {
        root.unmount();
    });
    container.remove();
}

const tipEl = () => document.body.querySelector<HTMLElement>(".k-tip");

/** jsdom does not implement `:focus-visible`; emulate keyboard focus for the trigger. */
function forceFocusVisible(el: HTMLElement) {
    const original = el.matches.bind(el);
    Object.defineProperty(el, "matches", {
        configurable: true,
        value: (selector: string) =>
            selector === ":focus-visible" ? true : original(selector),
    });
}

describe("TooltipLayer", () => {
    beforeEach(() => {
        Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
    });

    it("keeps a keyboard-focused tooltip while the mouse moves over unrelated elements", async () => {
        await mountLayer();
        const a = document.getElementById("tip-a") as HTMLButtonElement;
        const b = document.getElementById("tip-b") as HTMLButtonElement;
        forceFocusVisible(a);
        await act(async () => {
            a.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
        });
        expect(tipEl()?.textContent).toBe("Alpha");
        expect(tipEl()?.style.display).toBe("block");

        // Unrelated element cursor move must not dismiss the focused tooltip.
        await act(async () => {
            b.dispatchEvent(
                new MouseEvent("mouseout", {
                    bubbles: true,
                    relatedTarget: document.body,
                }),
            );
        });
        expect(tipEl()?.style.display).toBe("block");

        // The mouse was never the source: leaving with it must not
        // kill the keyboard-focused tooltip.
        await act(async () => {
            a.dispatchEvent(
                new MouseEvent("mouseout", {
                    bubbles: true,
                    relatedTarget: document.body,
                }),
            );
        });
        expect(tipEl()?.style.display).toBe("block");

        // Losing focus ends the focus source and hides it.
        await act(async () => {
            a.dispatchEvent(
                new FocusEvent("focusout", {
                    bubbles: true,
                    relatedTarget: document.body,
                }),
            );
        });
        expect(tipEl()?.style.display).toBe("none");
        await unmountLayer();
    });

    it("keeps a hovered tooltip while unrelated elements lose focus", async () => {
        await mountLayer();
        const a = document.getElementById("tip-a") as HTMLButtonElement;
        const b = document.getElementById("tip-b") as HTMLButtonElement;
        await act(async () => {
            a.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
        });
        expect(tipEl()?.style.display).toBe("block");

        await act(async () => {
            b.dispatchEvent(
                new FocusEvent("focusout", {
                    bubbles: true,
                    relatedTarget: document.body,
                }),
            );
        });
        expect(tipEl()?.style.display).toBe("block");
        await unmountLayer();
    });

    it("updates the visible tooltip when data-tip changes dynamically", async () => {
        await mountLayer();
        const a = document.getElementById("tip-a") as HTMLButtonElement;
        await act(async () => {
            a.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
        });
        expect(tipEl()?.textContent).toBe("Alpha");
        await act(async () => {
            a.setAttribute("data-tip", "Updated");
            await Promise.resolve();
        });
        expect(tipEl()?.textContent).toBe("Updated");
        await unmountLayer();
    });

    it("hands off between nested/adjacent triggers without hiding mid-move", async () => {
        await mountLayer();
        const a = document.getElementById("tip-a") as HTMLButtonElement;
        const b = document.getElementById("tip-b") as HTMLButtonElement;
        await act(async () => {
            a.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
        });
        expect(tipEl()?.style.display).toBe("block");
        expect(a.getAttribute("aria-describedby")).toBe("kiseki-tooltip");

        // Pointer moves straight from trigger A to trigger B: the tooltip must
        // not hide for an intermediate frame.
        await act(async () => {
            a.dispatchEvent(
                new MouseEvent("mouseout", { bubbles: true, relatedTarget: b }),
            );
        });
        expect(tipEl()?.style.display).toBe("block");

        await act(async () => {
            b.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
        });
        expect(tipEl()?.textContent).toBe("Beta");
        expect(a.hasAttribute("aria-describedby")).toBe(false);
        expect(b.getAttribute("aria-describedby")).toBe("kiseki-tooltip");
        await unmountLayer();
    });

    it("hides and clears aria-describedby when the window loses focus", async () => {
        await mountLayer();
        const a = document.getElementById("tip-a") as HTMLButtonElement;
        await act(async () => {
            a.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
        });
        expect(tipEl()?.style.display).toBe("block");
        await act(async () => {
            window.dispatchEvent(new Event("blur"));
        });
        expect(tipEl()?.style.display).toBe("none");
        expect(a.hasAttribute("aria-describedby")).toBe(false);
        await unmountLayer();
    });

    it("falls back to the other source when the shown source ends", async () => {
        await mountLayer();
        const a = document.getElementById("tip-a") as HTMLButtonElement;
        const b = document.getElementById("tip-b") as HTMLButtonElement;
        forceFocusVisible(b);
        // Hover A, then keyboard-focus B: latest source (focus) wins.
        await act(async () => {
            a.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
        });
        expect(tipEl()?.textContent).toBe("Alpha");
        await act(async () => {
            b.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
        });
        expect(tipEl()?.textContent).toBe("Beta");
        // Tabbing away from B falls back to the still-hovered A.
        await act(async () => {
            b.dispatchEvent(
                new FocusEvent("focusout", {
                    bubbles: true,
                    relatedTarget: document.body,
                }),
            );
        });
        expect(tipEl()?.textContent).toBe("Alpha");
        expect(tipEl()?.style.display).toBe("block");
        // Mouse leaving A now hides (no source left).
        await act(async () => {
            a.dispatchEvent(
                new MouseEvent("mouseout", {
                    bubbles: true,
                    relatedTarget: document.body,
                }),
            );
        });
        expect(tipEl()?.style.display).toBe("none");
        await unmountLayer();
    });

    it("keeps a same-trigger tooltip when only one of hover/focus ends", async () => {
        await mountLayer();
        const a = document.getElementById("tip-a") as HTMLButtonElement;
        forceFocusVisible(a);
        await act(async () => {
            a.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
            a.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
        });
        expect(tipEl()?.style.display).toBe("block");
        await act(async () => {
            a.dispatchEvent(
                new MouseEvent("mouseout", {
                    bubbles: true,
                    relatedTarget: document.body,
                }),
            );
        });
        expect(tipEl()?.style.display).toBe("block");
        await act(async () => {
            a.dispatchEvent(
                new FocusEvent("focusout", {
                    bubbles: true,
                    relatedTarget: document.body,
                }),
            );
        });
        expect(tipEl()?.style.display).toBe("none");
        await unmountLayer();
    });

    it("hides a background tooltip when a modal opens over it, layers modal tips above the overlay", async () => {
        await mountLayer();
        const a = document.getElementById("tip-a") as HTMLButtonElement;
        await act(async () => {
            a.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
        });
        expect(tipEl()?.style.display).toBe("block");

        // Programmatic modal opening over the hovered trigger.
        const overlay = document.createElement("div");
        overlay.className = "modal-overlay";
        overlay.style.zIndex = "62";
        overlay.innerHTML =
            '<button id="tip-m" type="button" data-tip="Modal">M</button>';
        await act(async () => {
            document.body.appendChild(overlay);
            await Promise.resolve();
        });
        expect(tipEl()?.style.display).toBe("none");

        // A trigger inside the modal still shows, just above it.
        const m = document.getElementById("tip-m") as HTMLButtonElement;
        await act(async () => {
            m.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
        });
        expect(tipEl()?.textContent).toBe("Modal");
        expect(tipEl()?.style.display).toBe("block");
        expect(tipEl()?.style.zIndex).toBe("63");

        // Background trigger stays suppressed while the modal is open.
        await act(async () => {
            a.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
        });
        expect(tipEl()?.textContent).toBe("Modal");
        overlay.remove();
        await unmountLayer();
    });
});
