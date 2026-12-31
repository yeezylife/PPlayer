import { useLayoutEffect, useRef } from "react";
import { isImeComposing } from "../keyboardLogic";
import {
    isTopModalTrap,
    modalTrapPopFocus,
    modalTrapZIndex,
    pushModalTrap,
    removeModalTrap,
    trapTabTargetIndex,
} from "../components/modalFocusTrapLogic";

const FOCUSABLE_SELECTOR = [
    "a[href]",
    "button:not([disabled])",
    "input:not([disabled])",
    "select:not([disabled])",
    "textarea:not([disabled])",
    '[tabindex]:not([tabindex="-1"])',
].join(",");

function focusableElements(container: HTMLElement): HTMLElement[] {
    return Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)).filter(
        (el) =>
            el.getAttribute("aria-hidden") !== "true" && el.getClientRects().length > 0,
    );
}

function focusFirstFocusable(container: HTMLElement): void {
    const [first] = focusableElements(container);
    (first ?? container).focus({ preventScroll: true });
}

/**
 * Inert everything outside the modal: every sibling subtree on the
 * path from the modal up to `<body>`. The overlay already blocks the
 * mouse, but without this, keyboard focus (and assistive tech) can
 * still reach — and activate — controls behind it. Elements already
 * inert belong to someone else (e.g. a closed drawer) and are left
 * exactly as found; the returned cleanup restores only what this
 * call changed.
 */
function inertBackground(container: HTMLElement): () => void {
    const restore: Array<() => void> = [];
    let node: HTMLElement | null = container;
    while (node && node !== document.body) {
        const parent: HTMLElement | null = node.parentElement;
        if (!parent) break;
        for (const sibling of Array.from(parent.children)) {
            if (sibling === node || !(sibling instanceof HTMLElement)) {
                continue;
            }
            if (sibling.inert) continue;
            sibling.inert = true;
            restore.push(() => {
                sibling.inert = false;
            });
        }
        node = parent;
    }
    return () => {
        for (const undo of restore) undo();
    };
}

/** Whether `el` or any ancestor is inert (by anyone, trap or not). */
function isInert(el: HTMLElement): boolean {
    let node: HTMLElement | null = el;
    while (node) {
        if (node.inert) return true;
        node = node.parentElement;
    }
    return false;
}

// ── Trap stack ───────────────────────────────────────────────────────────────
//
// Modals can stack (tray show-about over a Confirm/Restore card; a
// Bangumi refresh Confirm raised over the About card after its
// status await). A single pair of document listeners dispatches to
// the top entry only: with per-instance listeners, both layers
// handled Tab/Escape in capture — the lower layer preventDefaulted
// Tab onto its own inert controls, making the upper card's
// mid-list controls unreachable, and one Escape closed both.
//
// Inert is owned by the stack, not by each entry independently:
// only the top modal's background is inerted, recomputed on every
// push/pop. Per-entry inert does not compose when a lower modal
// unmounts under an upper one — it would lift the page inert the
// upper modal still needs (the upper modal skipped those siblings
// as already inert when it opened).
//
// The visual layer is stack-owned the same way: every overlay
// shares the stylesheet's z-index, so without this the DOM order
// decides which card paints on top, and a Confirm raised inside
// Settings <main> over the About overlay at the App root was the
// trap top yet painted *under* About — whose inert backdrop then
// passed clicks through to the Confirm's buttons. Each entry's
// overlay gets an inline z-index by stack depth (see
// modalTrapZIndex), recomputed on every push/pop, so the visual
// top is always the trap top; the popped entry's inline style is
// restored to whatever it was before the trap touched it.

interface TrapEntry {
    container: HTMLElement;
    /**
     * The element that carries the modal's visual layer: the
     * overlay wrapping the card, or the container itself when the
     * container is the overlay (About).
     */
    overlay: HTMLElement;
    /** The overlay's inline z-index before the trap assigned one. */
    previousZIndex: string;
    previouslyFocused: HTMLElement | null;
    onEscape: () => void;
    /** Undoes this entry's inert application, while it is the top. */
    restoreBackground: (() => void) | null;
}

const trapStack: TrapEntry[] = [];

/** Assign every stacked overlay its depth layer, bottom first. */
function applyTrapZIndexes(): void {
    trapStack.forEach((entry, depth) => {
        entry.overlay.style.zIndex = String(modalTrapZIndex(depth));
    });
}

/** Lift every trap-applied inert; callers re-apply for the new top. */
function clearTrapInert(): void {
    for (const entry of trapStack) {
        entry.restoreBackground?.();
        entry.restoreBackground = null;
    }
}

function applyTopInert(): void {
    const top = trapStack[trapStack.length - 1];
    if (top && !top.restoreBackground) {
        top.restoreBackground = inertBackground(top.container);
    }
}

function onTrapKeyDown(e: KeyboardEvent): void {
    const top = trapStack[trapStack.length - 1];
    if (!top) return;
    // IME composition inside the modal: Escape cancels the
    // composition, not the modal, and Tab/Enter belong to the
    // candidate window — let every composing key through
    // untouched (no preventDefault/stopPropagation).
    if (isImeComposing(e)) return;
    if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        top.onEscape();
        return;
    }
    if (e.key !== "Tab") return;
    const items = focusableElements(top.container);
    const target = trapTabTargetIndex({
        count: items.length,
        currentIndex: items.indexOf(document.activeElement as HTMLElement),
        shiftKey: e.shiftKey,
    });
    if (target === null) return;
    e.preventDefault();
    (target === -1 ? top.container : items[target]).focus({
        preventScroll: true,
    });
}

function onTrapFocusIn(e: FocusEvent): void {
    const top = trapStack[trapStack.length - 1];
    if (!top) return;
    if (e.target instanceof Node && !top.container.contains(e.target)) {
        focusFirstFocusable(top.container);
    }
}

function pushTrap(entry: TrapEntry): void {
    const wasEmpty = trapStack.length === 0;
    // Lift the previous top's inert before focusing the new top:
    // the new modal may sit inside a subtree the previous top
    // inerted (a Confirm inside <main> under the About card), and
    // focusing an inert element is a no-op.
    clearTrapInert();
    pushModalTrap(trapStack, entry);
    applyTrapZIndexes();
    focusFirstFocusable(entry.container);
    applyTopInert();
    if (wasEmpty) {
        document.addEventListener("keydown", onTrapKeyDown, true);
        document.addEventListener("focusin", onTrapFocusIn, true);
    }
}

function popTrap(entry: TrapEntry): void {
    // Lift inert first so the focus decision below sees only inert
    // that belongs to someone else (e.g. a closed drawer), and so
    // the revealed modal's controls are focusable again.
    clearTrapInert();
    const wasPresent = trapStack.includes(entry);
    const { wasTop, newTop } = removeModalTrap(trapStack, entry);
    // Restore the popped overlay's inline style, then re-layer
    // what remains: a revealed modal drops back to its new depth
    // instead of keeping the layer it had under the popped one.
    // Restore-then-recompute also covers two entries sharing one
    // overlay element — the survivor's depth layer is rewritten
    // after the popped entry's restore. An absent entry (double
    // cleanup) restores nothing: its overlay may already carry a
    // newer entry's layer.
    if (wasPresent) entry.overlay.style.zIndex = entry.previousZIndex;
    applyTrapZIndexes();
    const previous = entry.previouslyFocused;
    const action = modalTrapPopFocus({
        wasTop,
        hasNewTop: newTop !== null,
        previousUsable:
            previous !== null &&
            previous.isConnected &&
            !previous.hasAttribute("disabled") &&
            !isInert(previous),
        previousInsideNewTop:
            previous !== null && newTop !== null && newTop.container.contains(previous),
    });
    if (action === "restore-previous" && previous) {
        previous.focus({ preventScroll: true });
    } else if (action === "focus-new-top" && newTop) {
        focusFirstFocusable(newTop.container);
    }
    // Re-inert behind the revealed/still-open top (including the
    // out-of-order case, where the removed lower modal had been
    // the one keeping the page inert). Focus is already inside
    // the top, so this cannot blur it.
    applyTopInert();
    if (trapStack.length === 0) {
        document.removeEventListener("keydown", onTrapKeyDown, true);
        document.removeEventListener("focusin", onTrapFocusIn, true);
    }
}

/**
 * Shared modal focus trap. Attach the returned ref to the dialog
 * card (with `role="dialog"`, `aria-modal="true"` and `tabIndex={-1}`
 * so a card with no controls can hold focus itself).
 *
 * On open: focus moves to the first control (or the card), the page
 * behind is inerted, Tab/Shift+Tab cycle inside, stray focus behind
 * the overlay is pulled back in, and Escape invokes `onEscape` (or
 * is swallowed when the modal must not be dismissed, e.g. a running
 * restore). On close: inert is lifted and focus returns to whatever
 * held it before the modal opened.
 *
 * Stacked modals trap as a stack (see above): only the top card
 * handles Tab/Escape/focus, overlays are layered by stack depth
 * so the top card also paints on top, and closing it reveals the
 * card underneath with its background re-inerted and focus
 * restored into it.
 *
 * `refocusKey` re-runs the initial focus when it changes, for cards
 * whose first control appears later (restore progress → failure
 * acknowledgement) without disturbing the saved restore target.
 * A covered (non-top) card does not refocus: it would steal focus
 * from the card above it.
 */
export function useModalFocusTrap<T extends HTMLElement>(options?: {
    onEscape?: () => void;
    refocusKey?: unknown;
}) {
    const containerRef = useRef<T | null>(null);
    const onEscapeRef = useRef(options?.onEscape);
    useLayoutEffect(() => {
        onEscapeRef.current = options?.onEscape;
    });
    const refocusKey = options?.refocusKey;
    const entryRef = useRef<TrapEntry | null>(null);

    useLayoutEffect(() => {
        const container = containerRef.current;
        if (!container) return;
        // About's container is its overlay; Confirm/Restore cards
        // sit inside theirs. `closest` covers both (it matches
        // the container itself first).
        const overlay = container.closest<HTMLElement>(".modal-overlay") ?? container;
        const entry: TrapEntry = {
            container,
            overlay,
            previousZIndex: overlay.style.zIndex,
            previouslyFocused:
                document.activeElement instanceof HTMLElement &&
                document.activeElement !== document.body
                    ? document.activeElement
                    : null,
            onEscape: () => onEscapeRef.current?.(),
            restoreBackground: null,
        };
        entryRef.current = entry;
        pushTrap(entry);
        return () => {
            if (entryRef.current === entry) entryRef.current = null;
            popTrap(entry);
        };
    }, []);

    const firstRefocusRef = useRef(true);
    useLayoutEffect(() => {
        if (firstRefocusRef.current) {
            firstRefocusRef.current = false;
            return;
        }
        const container = containerRef.current;
        const entry = entryRef.current;
        if (!container || !entry || !isTopModalTrap(trapStack, entry)) return;
        const active = document.activeElement;
        if (
            active === document.body ||
            (active instanceof Node && container.contains(active))
        ) {
            focusFirstFocusable(container);
        }
    }, [refocusKey]);

    return containerRef;
}
