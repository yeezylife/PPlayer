/**
 * Pure gates for Bangumi subject-map editing, kept JSX-free so they
 * can be unit-tested with `node --test`.
 *
 * Every mutation here persists a whole list built from the rendered
 * snapshot (or, for imports, a whole list the backend merged from
 * the table as it stood when the import started), so any two in
 * flight at once race last-writer-wins: the later write swallows
 * the earlier edit, or resurrects a just-deleted entry. That is
 * not only add-vs-add — a delete confirmed while an add validates,
 * an add submitted while a delete writes, and any edit made during
 * a seconds-long URL import all lose one side silently. All
 * whole-table writers (add, drag commit, delete, file/URL import)
 * therefore share one mutation gate, acquired synchronously —
 * before any `await`, so a same-tick second attempt cannot slip
 * past a not-yet-rendered disabled state — and held until the
 * write settles, not just until validation/the import returns.
 * The gate itself is a module-level `SharedGate`
 * (`sharedGateLogic.ts`) so it also survives navigating away and
 * back mid-write.
 *
 * A mutation also may not start mid-drag (its write would be built
 * from the pre-drag snapshot and race the drop's commit), except
 * the drag's own commit. Drag pointer ownership follows the
 * curtain/tag drag norms (`curtainLogic.ts`), with one difference
 * — a fresh primary pointerdown reusing the active drag's
 * pointerId proves that drag's pointerup was missed (a pointer
 * cannot go down twice), and because this drag has no settle
 * animation to protect, that press may cancel the zombie and start
 * the new drag at once instead of being consumed by the
 * cancellation.
 */

import {
    releaseSharedGate,
    tryAcquireSharedGate,
    type SharedGate,
    type SharedGateAcquireOptions,
} from "./sharedGateLogic.ts";

/**
 * The whole-table writers serialized by the mutation gate, plus
 * export: it writes nothing, but starting it mid-mutation would
 * silently export the pre-write table, and a mutation starting
 * mid-export (from a remount that never saw the export begin)
 * would make the exported file a mix of two table states.
 */
export type MappingMutationKind = "add" | "drag-commit" | "delete" | "import" | "export";

/**
 * Try to start a subject-map mutation. On success the gate is held
 * (the caller must call `finishMappingMutation` when validation /
 * the import *and* the write have settled); on failure nothing is
 * acquired and the caller retains its input/confirmation untouched
 * for a later retry against the fresh snapshot.
 */
export function tryStartMappingMutation(
    gate: SharedGate,
    kind: MappingMutationKind,
    dragging: boolean,
    options: SharedGateAcquireOptions = {},
): boolean {
    if (dragging && kind !== "drag-commit") return false;
    // Export is read-only: its settlement must not trigger the
    // cross-mount config reload a landed write requires.
    return tryAcquireSharedGate(gate, {
        ...options,
        reloadOnSettle: kind !== "export",
    });
}

/** Release the mutation gate. Idempotent, so a stray finish is harmless. */
export function finishMappingMutation(gate: SharedGate): void {
    releaseSharedGate(gate);
}

// ── Mapping drag pointer ownership ──────────────────────────────────────────

/**
 * Whether a pointerdown may start a mapping drag: primary button of
 * a primary pointer, no mutation write in flight, and no drag already
 * owned by a *different* pointer (a second touch, or a pen/mouse
 * pair — `isPrimary` is per pointer type, so it alone cannot
 * exclude those). Reusing the active drag's own pointerId is the
 * zombie case described above and may replace it.
 */
export function canStartMappingDrag(args: {
    activePointerId: number | null;
    pointerId: number;
    isPrimary: boolean;
    button: number;
    /** A mutation validation/write is in flight; its snapshot is stale. */
    mutationBusy: boolean;
}): boolean {
    if (args.mutationBusy || !args.isPrimary || args.button !== 0) {
        return false;
    }
    return args.activePointerId === null || args.activePointerId === args.pointerId;
}

/**
 * Whether a move/up/cancel belongs to the drag that owns the
 * mapping list. Events from any other pointer must neither steer
 * nor end the drag.
 */
export function isMappingDragPointer(
    activePointerId: number | null | undefined,
    pointerId: number,
): boolean {
    return (
        activePointerId !== null &&
        activePointerId !== undefined &&
        activePointerId === pointerId
    );
}

/**
 * Whether a pointerup drops the dragged mapping: the owning
 * pointer's primary-button release only. A mouse shares one
 * pointerId across buttons, so releasing a secondary button
 * mid-drag must not commit the hovered order.
 */
export function isMappingDragRelease(args: {
    activePointerId: number | null | undefined;
    pointerId: number;
    button: number;
}): boolean {
    return (
        isMappingDragPointer(args.activePointerId, args.pointerId) && args.button === 0
    );
}

export type MappingDragMoveAction = "track" | "cancel" | "ignore";

/**
 * What a pointermove means for the drag that owns the mapping list.
 *
 * This drag takes no pointer capture, so releasing the button
 * outside the window (or during an Alt-Tab) can deliver no
 * pointerup and leave a zombie drag behind: hovering would steer
 * it with no button held, and it would block adds. A move from the
 * owning pointer with the primary button no longer pressed proves
 * that release was missed, so the drag is cancelled — abandoned
 * without committing — instead of tracked. Moves from any other
 * pointer are ignored: they must neither steer nor cancel someone
 * else's drag.
 */
export function mappingDragMoveAction(args: {
    activePointerId: number | null | undefined;
    pointerId: number;
    /** `PointerEvent.buttons` bitmask; bit 0 is the primary button. */
    buttons: number;
}): MappingDragMoveAction {
    if (!isMappingDragPointer(args.activePointerId, args.pointerId)) {
        return "ignore";
    }
    return (args.buttons & 1) !== 0 ? "track" : "cancel";
}

// ── Stored entry group prefix ───────────────────────────────────────────────

/**
 * Parse a stored `@GroupName@<dsl>` entry; default group is `#`.
 *
 * The group name is percent-escaped on write (`%` → `%25`,
 * `@` → `%40`): a raw `@` inside the name would end the prefix
 * early — here and in the backend's `strip_group_prefix` — and
 * corrupt the mapping into an unparseable line. Decoding is a
 * single pass so an encoded literal `%40` (stored `%2540`) does
 * not collapse into `@`. Names stored before escaping existed
 * decode unchanged unless they literally contain `%40`/`%25`.
 */
export function parseMappingEntry(raw: string): { group: string; mapping: string } {
    const m = /^@([^@]*)@(.+)$/.exec(raw);
    if (!m) return { group: "#", mapping: raw };
    const group = m[1].replace(/%(40|25)/g, (_, code: string) =>
        code === "40" ? "@" : "%",
    );
    return { group: group || "#", mapping: m[2] };
}

/** Encode to storage format. Group `#` → bare mapping. */
export function fmtMappingEntry(group: string, mapping: string): string {
    if (!group || group === "#") return mapping;
    const escaped = group.replace(/%/g, "%25").replace(/@/g, "%40");
    return `@${escaped}@${mapping}`;
}

/**
 * Index of `entry` in the current list, or -1. Delete/drag
 * targets are identified by their entry text, not the index
 * they rendered at: the list can change under an open confirm
 * modal or a live drag (external reload, restore), and acting
 * on the stale index would delete/move whatever now sits
 * there. A missing entry means the target is already gone —
 * the caller abandons instead of acting on a neighbour.
 */
export function mappingEntryIndex(list: readonly string[], entry: string): number {
    return list.indexOf(entry);
}
