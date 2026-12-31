/**
 * Buffer for Trakt device-auth terminal events that arrive while
 * the start invoke is still in flight. Kept JSX-free so it can be
 * unit-tested with `node --test`.
 *
 * The backend spawns the device-code poll *before* returning from
 * `start_trakt_device_auth`, and the poll's first token request
 * fires immediately — a terminal verdict (`invalid_client`,
 * denied, expired, even authorized) can therefore be emitted
 * before the start response reaches the frontend. At that moment
 * the tracked flow is still in its `starting` phase and its
 * backend epoch is not yet known, so neither event listener can
 * apply the event: dropping it wedges the flow in `awaiting`
 * (gate held, waiting UI up) until the code-expiry recovery
 * window passes, minutes later. Buffering it here lets the start
 * settlement — the first moment the epoch is known — replay
 * exactly its own flow's terminal event instead.
 *
 * Events are keyed by epoch, not kept as a single slot: a
 * superseded flow's late terminal event can land in the same
 * starting window, before or after the live flow's, and must
 * neither be replayed as the live flow's verdict nor overwrite
 * it. `take(epoch)` returns only that epoch's event (or an
 * epochless one, which the listeners have always treated as
 * matching the tracked flow) and clears the buffer either way:
 * backend epochs only move forward, so anything left behind
 * belongs to a dead flow and can never become the live verdict.
 * The module-level and section listeners both offer the same
 * event; offering one epoch twice is an idempotent overwrite.
 */

export interface TraktTerminalBuffer<T extends { epoch?: number }> {
    /** Record a terminal event seen during a flow's starting phase. */
    offer: (event: T) => void;
    /**
     * Take the buffered terminal event for `epoch` (the start
     * settlement), clearing every buffered event. Null when the
     * flow is still genuinely awaiting approval.
     */
    take: (epoch: number | null | undefined) => T | null;
    /** Drop every buffered event (new flow, superseded start). */
    clear: () => void;
}

export function createTraktTerminalBuffer<
    T extends { epoch?: number },
>(): TraktTerminalBuffer<T> {
    const byEpoch = new Map<number, T>();
    let epochless: T | null = null;
    const clear = () => {
        byEpoch.clear();
        epochless = null;
    };
    return {
        offer(event) {
            if (typeof event.epoch === "number") byEpoch.set(event.epoch, event);
            else epochless = event;
        },
        take(epoch) {
            const event =
                (typeof epoch === "number" ? byEpoch.get(epoch) : undefined) ?? epochless;
            clear();
            return event ?? null;
        },
        clear,
    };
}
