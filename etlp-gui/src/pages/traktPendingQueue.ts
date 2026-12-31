/**
 * Pure queue for Trakt actions clicked while a credential write (Client
 * ID save / Client Secret save / switch to built-in) is still in
 * flight. Kept JSX-free so it can be unit-tested with `node --test`.
 *
 * Actions run in click order once the write settles; queueing the same
 * action twice is a no-op (it is already visibly queued). A second,
 * different action must never silently overwrite the first. The secret
 * save belongs behind the same gate as the ID save: left ungated, a
 * slow secret write could land after the switch (or an ID change)
 * cleared it and resurrect the custom secret under the built-in ID.
 *
 * Queued actions are conditional on the credential write they waited
 * behind: a login queued behind "switch to built-in" must not run under
 * the old custom Client ID when the switch fails, and actions queued
 * behind a Client ID/Secret save must not run against the stale
 * credentials when the save fails. Either failure therefore
 * invalidates the whole queue.
 */

export type TraktPendingAction = "login" | "switch";

export function enqueueTraktAction(
    queue: readonly TraktPendingAction[],
    action: TraktPendingAction,
): TraktPendingAction[] {
    return queue.includes(action) ? [...queue] : [...queue, action];
}

export interface TraktQueueSettlement {
    /** Queue to keep after the credential write settles. */
    queue: TraktPendingAction[];
    /** Actions invalidated by a failed write, for the dropped notice. */
    dropped: TraktPendingAction[];
}

/**
 * Settle the queue after the credential write it waited behind.
 * Success keeps every queued action in click order; failure drops them
 * all (they were clicked for the credential state the write was meant
 * to produce, not the one still on disk) and reports what was dropped
 * so the caller can surface it instead of dropping silently.
 */
export function settleTraktQueueAfterCredentialWrite(
    queue: readonly TraktPendingAction[],
    succeeded: boolean,
): TraktQueueSettlement {
    return succeeded
        ? { queue: [...queue], dropped: [] }
        : { queue: [], dropped: [...queue] };
}
