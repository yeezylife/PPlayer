import { useEffect, useRef } from "react";
import { createPortal } from "react-dom";

const VIEWPORT_MARGIN = 8;
const TRIGGER_GAP = 8;
const TIP_ID = "kiseki-tooltip";

type TipSource = "hover" | "focus";

/**
 * Single shared Kiseki tooltip layer.
 *
 * Any element carrying `data-tip="…"` (read by a document-level event
 * delegation) shows the unified tooltip instead of the OS native `title`
 * box. `data-tip-placement="right"` anchors the tooltip beside the trigger
 * (used by the collapsed icon rail). Content is rendered with `pre-line`, so
 * newline-separated rich lines are preserved. Pointer events never reach the
 * layer, and scroll / resize / click / Escape hide it immediately.
 *
 * Hover and keyboard focus are tracked as separate sources: the most
 * recent source wins the visible tooltip, and when it ends the other
 * still-active source takes over again instead of the tooltip
 * vanishing (moving the mouse off a focused trigger, or tabbing away
 * from a hovered one, must not kill the other source's tooltip).
 *
 * A trigger covered by a modal (inside an inert subtree, or outside
 * every open `.modal-overlay`) never shows: a programmatic modal
 * opening over a hovered/focused background trigger hides the tip
 * instead of leaving it floating over the backdrop. A trigger inside
 * the top modal layers just above that overlay (below the toast
 * layer at 90); otherwise the stylesheet layer applies.
 */
export function TooltipLayer() {
    const tipRef = useRef<HTMLDivElement>(null);

    useEffect(() => {
        const tip = tipRef.current;
        if (!tip) return;

        const sources: Record<TipSource, HTMLElement | null> = {
            hover: null,
            focus: null,
        };
        // Which source currently owns the visible tooltip.
        let shown: TipSource | null = null;
        let active: HTMLElement | null = null;

        const clearDescribedBy = (target: HTMLElement | null) => {
            if (target?.getAttribute("aria-describedby") === TIP_ID) {
                target.removeAttribute("aria-describedby");
            }
        };

        const modalOverlayOf = (trigger: HTMLElement): HTMLElement | null =>
            trigger.closest<HTMLElement>(".modal-overlay");

        // Covered = inert subtree, or a modal is open and the trigger
        // is not inside the topmost overlay (lower stacked modals are
        // inerted by the trap, so the inert check covers them; the
        // overlay check covers a modal that has not inerted yet).
        const isCovered = (trigger: HTMLElement): boolean => {
            if (trigger.closest("[inert]")) return true;
            const overlays = document.querySelectorAll(".modal-overlay");
            if (overlays.length === 0) return false;
            const own = modalOverlayOf(trigger);
            if (!own) return true;
            // Topmost overlay = highest inline z-index (trap-assigned),
            // ties broken by DOM order (later paints on top).
            let top: Element | null = null;
            let topZ = -Infinity;
            overlays.forEach((overlay) => {
                const z = Number.parseInt(
                    (overlay as HTMLElement).style.zIndex || "60",
                    10,
                );
                if (z >= topZ) {
                    topZ = z;
                    top = overlay;
                }
            });
            return own !== top;
        };

        const hideTip = () => {
            attrObserver.disconnect();
            clearDescribedBy(active);
            active = null;
            shown = null;
            if (tip.style.display !== "none") {
                tip.style.display = "none";
                tip.textContent = "";
            }
        };

        // Drop every source and hide (Escape / click / scroll / blur…).
        const hideAll = () => {
            sources.hover = null;
            sources.focus = null;
            removalObserver.disconnect();
            hideTip();
        };

        // Keep the visible tooltip in sync when a trigger's dynamic `data-tip`
        // changes while it is hovered/focused (e.g. status or progress copy),
        // and hide it if a modal covers the trigger meanwhile.
        const attrObserver = new MutationObserver(() => {
            if (!active) return;
            if (!active.isConnected || isCovered(active)) {
                endSource(shown);
                return;
            }
            const next = active.getAttribute("data-tip");
            if (!next) {
                endSource(shown);
                return;
            }
            if (next !== tip.textContent) place(active);
        });

        // Hide if polling/list updates remove a source trigger from the
        // DOM, or a modal opens over it (overlay insertion / inert
        // application both surface as body mutations).
        const removalObserver = new MutationObserver(() => {
            for (const source of ["hover", "focus"] as const) {
                const trigger = sources[source];
                if (trigger && (!trigger.isConnected || isCovered(trigger))) {
                    endSource(source);
                }
            }
        });

        const observeRemoval = () => {
            removalObserver.disconnect();
            if (sources.hover || sources.focus) {
                removalObserver.observe(document.body, {
                    childList: true,
                    subtree: true,
                    attributes: true,
                    attributeFilter: ["inert"],
                });
            }
        };

        const place = (trigger: HTMLElement) => {
            const text = trigger.getAttribute("data-tip");
            if (!text || isCovered(trigger)) {
                hideTip();
                return;
            }
            if (active && active !== trigger) clearDescribedBy(active);
            active = trigger;
            trigger.setAttribute("aria-describedby", TIP_ID);
            attrObserver.disconnect();
            attrObserver.observe(trigger, {
                attributes: true,
                attributeFilter: ["data-tip"],
            });
            tip.textContent = text;
            tip.style.display = "block";
            // Inside a modal: just above its overlay, below toasts.
            // Outside: stylesheet layer (120).
            const overlay = modalOverlayOf(trigger);
            if (overlay) {
                const overlayZ = Number.parseInt(overlay.style.zIndex || "60", 10);
                tip.style.zIndex = String(Math.min(89, overlayZ + 1));
            } else {
                tip.style.zIndex = "";
            }

            const rect = trigger.getBoundingClientRect();
            const tipRect = tip.getBoundingClientRect();
            const vw = window.innerWidth || document.documentElement.clientWidth || 0;
            const vh = window.innerHeight || document.documentElement.clientHeight || 0;
            const placement = trigger.getAttribute("data-tip-placement");

            let left: number;
            let top: number;

            if (placement === "right") {
                left = rect.right + TRIGGER_GAP;
                if (left + tipRect.width > vw - VIEWPORT_MARGIN) {
                    left = rect.left - TRIGGER_GAP - tipRect.width;
                }
                top = rect.top + rect.height / 2 - tipRect.height / 2;
            } else {
                left = rect.left + rect.width / 2 - tipRect.width / 2;
                const above = rect.top - TRIGGER_GAP - tipRect.height;
                const below = rect.bottom + TRIGGER_GAP;
                if (above >= VIEWPORT_MARGIN) {
                    top = above;
                } else if (below + tipRect.height <= vh - VIEWPORT_MARGIN) {
                    top = below;
                } else {
                    top =
                        rect.top >= vh - rect.bottom
                            ? Math.max(VIEWPORT_MARGIN, above)
                            : Math.min(vh - tipRect.height - VIEWPORT_MARGIN, below);
                }
            }

            left = Math.min(
                Math.max(VIEWPORT_MARGIN, left),
                Math.max(VIEWPORT_MARGIN, vw - tipRect.width - VIEWPORT_MARGIN),
            );
            top = Math.min(
                Math.max(VIEWPORT_MARGIN, top),
                Math.max(VIEWPORT_MARGIN, vh - tipRect.height - VIEWPORT_MARGIN),
            );

            tip.style.left = `${Math.round(left)}px`;
            tip.style.top = `${Math.round(top)}px`;
        };

        // Show `source`'s trigger, or fall back to the other source.
        const showSource = (source: TipSource) => {
            const trigger = sources[source];
            if (trigger && trigger.isConnected && !isCovered(trigger)) {
                shown = source;
                place(trigger);
                if (active === trigger) return;
            }
            const other: TipSource = source === "hover" ? "focus" : "hover";
            const fallback = sources[other];
            if (fallback && fallback.isConnected && !isCovered(fallback)) {
                shown = other;
                place(fallback);
                return;
            }
            hideTip();
        };

        const startSource = (source: TipSource, trigger: HTMLElement) => {
            if (isCovered(trigger)) return;
            sources[source] = trigger;
            observeRemoval();
            showSource(source);
        };

        // End one source; if it owned the visible tip, the other
        // still-active source takes over instead of hiding.
        const endSource = (source: TipSource | null) => {
            if (!source) return;
            const wasShown = shown === source;
            sources[source] = null;
            observeRemoval();
            if (wasShown) {
                const other: TipSource = source === "hover" ? "focus" : "hover";
                showSource(other);
            }
        };

        const triggerOf = (target: EventTarget | null): HTMLElement | null => {
            if (!(target instanceof Element)) return null;
            return target.closest<HTMLElement>("[data-tip]");
        };

        const onMouseOver = (event: MouseEvent) => {
            const trigger = triggerOf(event.target);
            if (!trigger) return;
            startSource("hover", trigger);
        };

        const onMouseOut = (event: MouseEvent) => {
            const hover = sources.hover;
            if (!hover) return;
            if (!(event.target instanceof Node) || !hover.contains(event.target)) return;
            const related = event.relatedTarget;
            if (related instanceof Node && hover.contains(related)) return;
            // Moving onto another tooltip trigger hands off on the next
            // mouseover without a hide/show flash; the hover source
            // stays until that mouseover replaces it.
            if (related instanceof Element && related.closest("[data-tip]")) {
                return;
            }
            endSource("hover");
        };

        const onFocusIn = (event: FocusEvent) => {
            const trigger = triggerOf(event.target);
            if (!trigger) return;
            // Keyboard-only: pointer clicks should not pin a tooltip.
            let focusVisible = true;
            const target = event.target;
            if (target instanceof HTMLElement) {
                try {
                    focusVisible = target.matches(":focus-visible");
                } catch {
                    focusVisible = true;
                }
            }
            if (focusVisible) startSource("focus", trigger);
        };

        const onFocusOut = (event: FocusEvent) => {
            const focus = sources.focus;
            if (!focus) return;
            if (!(event.target instanceof Node) || !focus.contains(event.target)) return;
            const related = event.relatedTarget;
            if (related instanceof Node && focus.contains(related)) return;
            endSource("focus");
        };

        const onKeyDown = (event: KeyboardEvent) => {
            if (event.key === "Escape") hideAll();
        };

        const onScrollOrResize = () => hideAll();
        const onClickOrDown = () => hideAll();
        const onVisibilityChange = () => {
            if (document.visibilityState === "hidden") hideAll();
        };

        document.addEventListener("mouseover", onMouseOver);
        document.addEventListener("mouseout", onMouseOut);
        document.addEventListener("focusin", onFocusIn);
        document.addEventListener("focusout", onFocusOut);
        document.addEventListener("keydown", onKeyDown);
        document.addEventListener("mousedown", onClickOrDown, true);
        document.addEventListener("click", onClickOrDown, true);
        document.addEventListener("visibilitychange", onVisibilityChange);
        window.addEventListener("blur", hideAll);
        window.addEventListener("scroll", onScrollOrResize, true);
        window.addEventListener("resize", onScrollOrResize);

        return () => {
            attrObserver.disconnect();
            removalObserver.disconnect();
            clearDescribedBy(active);
            document.removeEventListener("mouseover", onMouseOver);
            document.removeEventListener("mouseout", onMouseOut);
            document.removeEventListener("focusin", onFocusIn);
            document.removeEventListener("focusout", onFocusOut);
            document.removeEventListener("keydown", onKeyDown);
            document.removeEventListener("mousedown", onClickOrDown, true);
            document.removeEventListener("click", onClickOrDown, true);
            document.removeEventListener("visibilitychange", onVisibilityChange);
            window.removeEventListener("blur", hideAll);
            window.removeEventListener("scroll", onScrollOrResize, true);
            window.removeEventListener("resize", onScrollOrResize);
        };
    }, []);

    return createPortal(
        <div
            ref={tipRef}
            id={TIP_ID}
            className="k-tip"
            role="tooltip"
            style={{ display: "none" }}
        />,
        document.body,
    );
}
