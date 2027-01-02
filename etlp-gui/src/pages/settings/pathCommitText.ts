import { useCallback, useLayoutEffect, useRef, useState } from "react";

/**
 * Local text for a path row whose commit can be refused (stale
 * snapshot / busy gate): the picked or typed text shows
 * immediately, but a rejected commit reverts it to the config
 * value instead of leaving the row displaying a selection the
 * config never took (with no retry affordance — blur only
 * commits text that differs from the config). A rejection
 * landing after the user typed or picked something newer does
 * not clobber that newer text; its own commit decides. Text
 * equality alone cannot tell "newer" apart when the newer
 * attempt is the same text again (pick X, refusal in flight,
 * pick X again and succeed before the first refusal lands):
 * every local edit and every commit therefore bumps a commit
 * epoch, and only the latest epoch's refusal may revert.
 * `followExternalWhenDirty` picks the external-change policy:
 * player path always follows the config value, download dir
 * keeps uncommitted typed text (see DownloadSettings).
 */
export function usePathCommitText({
    value,
    followExternalWhenDirty,
    onCommit,
    onExternalSync,
    onRevert,
}: {
    value: string;
    followExternalWhenDirty: boolean;
    onCommit: (v: string) => Promise<boolean>;
    onExternalSync?: (v: string) => void;
    onRevert?: (v: string) => void;
}) {
    const [local, setLocalState] = useState(value);
    const localRef = useRef(value);
    const valueRef = useRef(value);
    // Layout effect, not passive: a commit refusal resolving in
    // the microtask right after an external value change must
    // already see the new local/value pair.
    useLayoutEffect(() => {
        localRef.current = local;
        valueRef.current = value;
    });
    const commitEpochRef = useRef(0);
    const setLocal = useCallback((v: string) => {
        commitEpochRef.current += 1;
        localRef.current = v;
        setLocalState(v);
    }, []);
    const [prevValue, setPrevValue] = useState(value);
    if (prevValue !== value) {
        const wasDirty = local !== prevValue;
        setPrevValue(value);
        if (followExternalWhenDirty || !wasDirty) {
            setLocalState(value);
            onExternalSync?.(value);
        }
    }
    const commit = useCallback(
        async (attempted: string): Promise<boolean> => {
            const epoch = ++commitEpochRef.current;
            const ok = await onCommit(attempted).catch(() => false);
            if (
                !ok &&
                epoch === commitEpochRef.current &&
                localRef.current === attempted
            ) {
                const reverted = valueRef.current;
                setLocal(reverted);
                onRevert?.(reverted);
            }
            return ok;
        },
        [onCommit, onRevert, setLocal],
    );
    return { local, setLocal, commit };
}
