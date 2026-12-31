/**
 * Pure decisions for the modal focus trap — Tab cycling and modal
 * stacking order — kept JSX-free so they can be unit-tested with
 * `node --test`. The DOM half (collecting focusable elements,
 * inerting the background, restoring focus) lives in
 * `hooks/useModalFocusTrap.ts`.
 */

/**
 * Where a Tab keypress inside a modal must move focus.
 *
 * Returns the index into the modal's focusable elements to focus,
 * `-1` for the modal container itself (no focusable elements — e.g.
 * the restore-progress card while it is running), or `null` to let
 * the browser move focus naturally (mid-list, not at either edge).
 *
 * Focus outside the list (`currentIndex < 0`: the container, or
 * focus that somehow escaped behind the overlay) is pulled back to
 * the first element, or the last with Shift+Tab, instead of walking
 * the page behind the modal.
 */
export function trapTabTargetIndex(args: {
    /** Number of focusable elements inside the modal. */
    count: number;
    /** Index of the currently focused element, or -1 if none of them. */
    currentIndex: number;
    shiftKey: boolean;
}): number | null {
    const { count, currentIndex, shiftKey } = args;
    if (count <= 0) return -1;
    if (currentIndex < 0 || currentIndex >= count) {
        return shiftKey ? count - 1 : 0;
    }
    if (shiftKey && currentIndex === 0) return count - 1;
    if (!shiftKey && currentIndex === count - 1) return 0;
    return null;
}

// ── Modal stacking ───────────────────────────────────────────────────────────

/**
 * Modals can stack: the tray's show-about can land over a Confirm /
 * Restore card, and a Bangumi refresh that was awaiting the server
 * status can raise its Confirm over the About card. Only the top
 * of the stack may handle keyboard/focus — if every layer handled
 * Tab/Escape in document capture, the lower layer would
 * `preventDefault` Tab onto its own inert controls (a no-op that
 * leaves the upper card's mid-list controls unreachable) and one
 * Escape would close both cards. The DOM half
 * (`hooks/useModalFocusTrap.ts`) owns the entry objects; these
 * helpers own the ordering decisions so they can be unit-tested.
 */

/** Push a newly opened modal; it becomes the top of the stack. */
export function pushModalTrap<T>(stack: T[], entry: T): void {
    stack.push(entry);
}

/**
 * Visual layer for the modal at `depth` (0 = bottom of the stack).
 *
 * Every overlay shares the stylesheet's base z-index (60), so DOM
 * order alone decided which card painted on top — and DOM order
 * disagrees with trap order when a Confirm inside Settings
 * `<main>` is raised over the About overlay at the App root: the
 * trap top was the Confirm, but About painted over it and its
 * inert backdrop passed clicks through to the Confirm's buttons
 * (a blind confirm). The hook therefore assigns each entry's
 * overlay an inline z-index by stack depth, recomputed on every
 * push/pop, so the visual top is always the trap top. Steps of 2
 * keep the restore card's old 62 as the first stacked layer, and
 * the cap keeps even an absurdly deep stack below the toast
 * layer (90) — toasts must stay readable over any modal.
 */
export function modalTrapZIndex(depth: number): number {
    return Math.min(88, 60 + Math.max(0, depth) * 2);
}

/** Whether `entry` is the topmost modal — the only keyboard handler. */
export function isTopModalTrap<T>(stack: readonly T[], entry: T): boolean {
    return stack.length > 0 && stack[stack.length - 1] === entry;
}

export interface ModalTrapRemoval<T> {
    /** The removed modal was the top (the usual close order). */
    wasTop: boolean;
    /** Modal revealed underneath, or the still-open top on out-of-order removal. */
    newTop: T | null;
}

/**
 * Remove a closing modal wherever it sits. Removal is not always
 * top-first: a lower modal can unmount while an upper one is open
 * (its section navigated away under the About card), and the
 * remaining top must keep trapping — and keep the background
 * inert — afterwards. Removing an absent entry is a no-op.
 */
export function removeModalTrap<T>(stack: T[], entry: T): ModalTrapRemoval<T> {
    const idx = stack.indexOf(entry);
    if (idx === -1) {
        return { wasTop: false, newTop: stack[stack.length - 1] ?? null };
    }
    const wasTop = idx === stack.length - 1;
    stack.splice(idx, 1);
    return { wasTop, newTop: stack[stack.length - 1] ?? null };
}

export type ModalTrapPopFocus = "restore-previous" | "focus-new-top" | "none";

/**
 * Where focus goes when a modal closes.
 *
 * Only a top modal closing moves focus; an out-of-order lower
 * removal must not steal focus from the modal still open above
 * it. When a modal underneath is revealed, focus returns to what
 * held it before the closing modal opened only if that element
 * is still usable *and* inside the revealed modal — otherwise it
 * lands on the revealed modal's first control, never on an inert
 * or unmounted element behind it. With nothing underneath, a
 * usable previous element is restored and anything else is left
 * alone (focus falls back to `<body>`).
 */
export function modalTrapPopFocus(args: {
    wasTop: boolean;
    hasNewTop: boolean;
    /** Previous element is connected, enabled and not inert. */
    previousUsable: boolean;
    previousInsideNewTop: boolean;
}): ModalTrapPopFocus {
    if (!args.wasTop) return "none";
    if (args.hasNewTop) {
        return args.previousUsable && args.previousInsideNewTop
            ? "restore-previous"
            : "focus-new-top";
    }
    return args.previousUsable ? "restore-previous" : "none";
}
