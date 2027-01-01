/**
 * Pure home-curtain visibility decision, kept JSX-free so it can be
 * unit-tested with `node --test`.
 */

export type CurtainPref = "open" | "closed" | null;

/**
 * Whether the recent-sync timeline curtain is open.
 *
 * `transientOpen` is a one-visit override set by a notification click: it
 * reveals the timeline without overwriting the persisted preference, so
 * leaving and returning to Overview restores the user's own choice. Any
 * manual curtain toggle clears the override and persists as usual.
 *
 * The override is only ever set once records are known to exist. A
 * click that arrives before that registers a `PendingCurtainReveal`
 * instead, which the click's own refresh settles: records reveal,
 * empty/failure drops it. A pending reveal therefore can never linger
 * past its refresh and suddenly expand the curtain when a first record
 * arrives much later.
 */
export function isCurtainOpen(args: {
    initialLoaded: boolean;
    recordsExist: boolean;
    pref: CurtainPref;
    transientOpen: boolean;
}): boolean {
    return (
        args.initialLoaded &&
        args.recordsExist &&
        (args.transientOpen || args.pref !== "closed")
    );
}

/** A notification reveal waiting for its refresh to confirm records. */
export interface PendingCurtainReveal {
    /** Latest-click generation; settlements for older clicks are stale. */
    generation: number;
    /** Monotonic timestamp (`performance.now()`) of the click. */
    issuedAt: number;
}

/**
 * How long a pending reveal stays valid. The refresh is a local IPC
 * read, so anything older than this is a hung/stale settlement that
 * must expire instead of firing on a later first record.
 */
export const CURTAIN_REVEAL_TTL_MS = 10_000;

export type CurtainRefreshOutcome = "records" | "empty" | "failed";

export interface CurtainRevealSettlement {
    /** Pending reveal to keep (`null` once settled or expired). */
    pending: PendingCurtainReveal | null;
    /**
     * Transient override to apply, or `null` to leave it untouched
     * (stale generation, or a non-authoritative empty/failed refresh
     * that must not cancel a reveal whose own refresh is in flight).
     */
    transientOpen: boolean | null;
    /**
     * True when the reveal expired past its TTL. The caller must
     * invalidate the reveal generation: pending becoming null is
     * otherwise indistinguishable from a poll having consumed the
     * reveal, and the jump's own late refresh would revive it.
     */
    expired: boolean;
}

/**
 * Settle a pending reveal against a refresh outcome.
 *
 * `authoritative` marks the refresh the notification click itself
 * started: only it may drop the reveal on empty/failure. Any refresh
 * (initial load, poll) that finds records may consume the reveal and
 * open promptly, but an unrelated empty/failed poll must not cancel a
 * reveal whose own refresh may still find the just-synced record.
 * Settlements past the TTL expire the reveal without opening.
 */
export function settlePendingCurtainReveal(args: {
    pending: PendingCurtainReveal | null;
    generation: number;
    outcome: CurtainRefreshOutcome;
    authoritative: boolean;
    now: number;
}): CurtainRevealSettlement {
    const { pending, generation, outcome, authoritative, now } = args;
    if (!pending || pending.generation !== generation) {
        return { pending, transientOpen: null, expired: false };
    }
    if (now - pending.issuedAt > CURTAIN_REVEAL_TTL_MS) {
        return { pending: null, transientOpen: false, expired: true };
    }
    if (outcome === "records") {
        return { pending: null, transientOpen: true, expired: false };
    }
    if (!authoritative) {
        return { pending, transientOpen: null, expired: false };
    }
    return { pending: null, transientOpen: false, expired: false };
}

/**
 * Transient override after a failed refresh. With records on screen the
 * curtain is already revealed for this visit and a failed background
 * refresh must not snap it shut; with no records an override is by
 * definition stale (it could only fire on a later first record), so
 * it is cleared.
 */
export function transientOpenAfterRefreshFailure(
    current: boolean,
    recordsExist: boolean,
): boolean {
    return recordsExist ? current : false;
}

// ── Curtain drag pointer ownership ──────────────────────────────────────────

/**
 * Whether a pointerdown may start a curtain drag: primary button of a
 * primary pointer, and no drag already owned by another pointer (a
 * second touch, or a pen/mouse pair — `isPrimary` is per pointer type,
 * so it alone cannot exclude those).
 */
export function canStartCurtainDrag(args: {
    activePointerId: number | null;
    isPrimary: boolean;
    button: number;
}): boolean {
    return args.activePointerId === null && args.isPrimary && args.button === 0;
}

/**
 * Whether a move/up/cancel belongs to the drag that owns the curtain.
 * Events from any other pointer must neither steer nor end the drag.
 */
export function isCurtainDragPointer(
    activePointerId: number | null | undefined,
    pointerId: number,
): boolean {
    return (
        activePointerId !== null &&
        activePointerId !== undefined &&
        activePointerId === pointerId
    );
}

export type CurtainDragMoveAction = "track" | "cancel" | "ignore";

/**
 * What a pointermove means for the drag that owns the curtain.
 *
 * Pointer capture is only taken once the drag passes its movement
 * threshold, so releasing the button outside the window (or during an
 * Alt-Tab) before the threshold delivers no pointerup and leaves a
 * zombie drag behind: hovering back over the threshold would drag
 * with no button held, and the active-drag gate would block the next
 * real drag. A move from the owning pointer with the primary button
 * no longer pressed proves that release was missed, so the drag is
 * cancelled instead of tracked. Moves from any other pointer are
 * ignored — they must neither steer nor cancel someone else's drag.
 */
export function curtainDragMoveAction(args: {
    activePointerId: number | null | undefined;
    pointerId: number;
    /** `PointerEvent.buttons` bitmask; bit 0 is the primary button. */
    buttons: number;
}): CurtainDragMoveAction {
    if (!isCurtainDragPointer(args.activePointerId, args.pointerId)) {
        return "ignore";
    }
    return (args.buttons & 1) !== 0 ? "track" : "cancel";
}

export type CurtainDragUpAction =
    /** Not the owning pointer, or a non-primary button release: the
     *  drag (if any) continues untouched. */
    | "ignore"
    /** Undragged primary release on the toggle button: toggle, and
     *  suppress the click that follows so it cannot toggle back. */
    | "toggle"
    /** Undragged primary release that started on the toggle button
     *  but landed outside it: end the drag without toggling, and
     *  suppress the following click so it cannot toggle either. */
    | "discard-suppress-click"
    /** Undragged primary release that never started on the toggle
     *  button (curtain body, dial core, …): end the drag and let
     *  the following click reach whatever was actually clicked. */
    | "discard"
    /** Primary release after a real drag: settle by drag progress,
     *  wherever the pointer was released, and suppress the click. */
    | "drag-finish";

/**
 * What a pointerup means for the drag that owns the curtain.
 *
 * A mouse reports every button on the same pointerId, so releasing
 * the right button mid-drag (left still held) arrives here as an
 * owning-pointer pointerup with `button === 2`: finishing on it
 * would end the drag early, and the real primary release afterwards
 * would fire a click that toggles a second time. Only the primary
 * button's release may finish a drag; any other button is ignored
 * and the drag continues.
 *
 * An undragged press is a click, and a click only counts when it is
 * released on the button it started on: pressing the lift/pull
 * button, sliding off it, and releasing elsewhere must not toggle
 * (the window-level pointerup would otherwise see it anyway, unlike
 * the button's own click event). A dragged release settles by
 * progress regardless of position — pointer capture owns it.
 */
export function curtainDragUpAction(args: {
    activePointerId: number | null | undefined;
    pointerId: number;
    /** `PointerEvent.button`: the button whose release this is. */
    button: number;
    /** Whether the drag passed its movement threshold. */
    moved: boolean;
    /** Whether the press started on the toggle (lift/pull) button. */
    startedOnToggle: boolean;
    /** Whether the release point is inside that button's bounds. */
    releasedOnToggle: boolean;
}): CurtainDragUpAction {
    if (!isCurtainDragPointer(args.activePointerId, args.pointerId)) {
        return "ignore";
    }
    if (args.button !== 0) return "ignore";
    if (args.moved) return "drag-finish";
    if (!args.startedOnToggle) return "discard";
    return args.releasedOnToggle ? "toggle" : "discard-suppress-click";
}

/**
 * Where a torn-down drag must settle the curtain, or `null` when
 * it never moved and there is nothing to settle.
 *
 * `latestOpen` is the open state at teardown time, never the
 * state the drag started in: a dependency change mid-drag (the
 * open state flipping under the pointer — records clearing, a
 * notification reveal) runs the layout settle for the new state
 * first and the passive drag cleanup after it, so a cleanup
 * settling to the drag-start state would overwrite that settle
 * and stick the curtain raised over a closed, inert timeline
 * (or dropped over an open one).
 */
export function curtainDragTeardownTarget(args: {
    moved: boolean;
    latestOpen: boolean;
}): number | null {
    if (!args.moved) return null;
    return args.latestOpen ? 1 : 0;
}
