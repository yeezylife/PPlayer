/**
 * Pure display resolution for SelectMenu, kept JSX-free so it can be
 * unit-tested with `node --test`.
 */

export interface SelectDisplay {
    /** Index of the matching option, or -1 when the value is unknown. */
    selectedIdx: number;
    /** Label shown on the trigger. */
    label: string;
    /** True when `value` matches no option (e.g. a hand-edited config). */
    unknown: boolean;
}

/**
 * Resolve what the trigger shows for `value`. An unknown value must never
 * masquerade as the first option: it is shown verbatim (or as an em dash
 * when empty) so the user sees the actual stored setting and can pick a
 * known option to replace it.
 */
/**
 * Whether `el` sits inside an inert subtree (a modal opened over
 * the page inerted the background, trigger included). The popover
 * itself portals to `document.body`, outside that subtree, so its
 * document-level keyboard handler keeps receiving keys the modal
 * was supposed to own: without this check, Enter/arrows typed
 * into the modal would pick an option behind it. Structural
 * `closest` keeps it testable without a DOM.
 */
export function hasInertAncestor(
    el: { closest: (selector: string) => unknown } | null | undefined,
): boolean {
    return el?.closest("[inert]") != null;
}

/**
 * Clamp a highlight index into the current option range. Options
 * can shrink while the menu is open (a filtered/async list
 * replacing a longer one); the stored highlight then points past
 * the end — no option renders active, `aria-activedescendant`
 * dangles, and Enter picks nothing. Deriving the clamped index
 * at render keeps every consumer (visual, ARIA, keyboard,
 * scroll-into-view) inside the list without a state-sync effect.
 */
export function clampSelectHighlight(highlight: number, optionCount: number): number {
    if (optionCount <= 0) return 0;
    return Math.min(Math.max(0, highlight), optionCount - 1);
}

export function resolveSelectDisplay(
    value: string,
    options: readonly { value: string; label: string }[],
): SelectDisplay {
    const selectedIdx = options.findIndex((o) => o.value === value);
    if (selectedIdx >= 0) {
        return { selectedIdx, label: options[selectedIdx].label, unknown: false };
    }
    return { selectedIdx: -1, label: value === "" ? "—" : value, unknown: true };
}
