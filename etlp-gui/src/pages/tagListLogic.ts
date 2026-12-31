/**
 * Pure gate for tag-list mutations, kept JSX-free so it can be
 * unit-tested with `node --test`.
 *
 * Tag callers build the whole next list from the config snapshot they
 * were rendered with (`[...cfg.version_prefer, tag]`, a filter, a
 * reorder) and persist it wholesale. Two mutations in flight at once
 * therefore race last-writer-wins: an add landing after a remove is
 * swallowed by the remove's older snapshot (yet its input was cleared
 * as accepted), and a remove landing after an add resurrects the
 * deleted chip. Serializing every mutation kind behind one busy gate
 * makes each mutation start from the snapshot that already includes
 * the previous one's persisted result.
 */

export type TagMutationKind =
    | "add"
    | "remove"
    /** Pointer-down that begins a drag-to-reorder. */
    | "reorder-start"
    /** Pointer-up that commits the drag's new order. */
    | "reorder-commit"
    /** Expand/collapse of the long-list drawer (collapse clears input). */
    | "toggle-drawer";

/**
 * Whether a tag mutation may start now. While a mutation is in flight
 * nothing else may start — including collapsing the drawer, which
 * would clear an add's retained input. While a reorder drag is live,
 * only its own commit may proceed: an add/remove/toggle issued
 * mid-drag (keyboard Enter in the input, a second pointer, keyboard
 * activation of the toggle) would either race the commit's snapshot
 * or unmount the dragged chip.
 */
export function canStartTagMutation(
    kind: TagMutationKind,
    state: { mutationBusy: boolean; dragging: boolean },
): boolean {
    if (state.mutationBusy) return false;
    return kind === "reorder-commit" || !state.dragging;
}

/**
 * Index of a drag hit-test result, scoped to the dragged list.
 *
 * Every reorderable tag list stamps `data-tag-index` on its
 * chips, so a bare `elementFromPoint` hit-test dragging over an
 * adjacent row (the next priority list, a host-scope list)
 * returns that row's index and the drop reorders by a foreign
 * position. Only a hit inside the owning list counts; anything
 * else is no target and the drop snaps back.
 */
export function scopedTagIndex(
    hit: { index: string | undefined; owned: boolean } | null,
): number | null {
    if (!hit || !hit.owned) return null;
    const idx = Number(hit.index);
    return Number.isInteger(idx) && idx >= 0 ? idx : null;
}
