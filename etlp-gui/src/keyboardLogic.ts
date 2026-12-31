/**
 * Pure IME-composition guard for Enter/Escape handlers, kept
 * JSX-free so it can be unit-tested with `node --test`.
 *
 * While an IME composition is in progress, Enter confirms the
 * candidate and Escape cancels the composition — neither is a
 * submit or a cancel for the field underneath. Handling them
 * anyway submits half-composed text (a tag, a group name, a
 * mapping line) or discards the input the user was still
 * composing. Every Enter/Escape handler must therefore ignore
 * composing keydowns entirely: no submit, no cancel, no
 * preventDefault — the key belongs to the IME.
 *
 * Accepts both native `KeyboardEvent`s (`isComposing`) and
 * React synthetic events (`nativeEvent.isComposing`, which the
 * synthetic type does not surface directly). `keyCode === 229`
 * is the legacy "IME is processing this key" signal some
 * engines report instead of (or before) setting `isComposing`.
 */
export function isImeComposing(event: {
    isComposing?: boolean;
    keyCode?: number;
    nativeEvent?: { isComposing?: boolean; keyCode?: number };
}): boolean {
    return (
        event.isComposing === true ||
        event.nativeEvent?.isComposing === true ||
        event.keyCode === 229 ||
        event.nativeEvent?.keyCode === 229
    );
}
