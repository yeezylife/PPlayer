/**
 * Sequence guard for the persisted Trakt username cache, kept
 * JSX-free so it can be unit-tested with `node --test`.
 *
 * The cache is written from async completions that outlive the
 * Settings mount that started them: an account-status refresh
 * (explicit connection test) can still be in flight when the
 * user navigates away and back, logs in as a different account,
 * or switches credentials. Per-mount request counters cannot
 * order those completions against the new mount's writes, so a
 * stale refresh landing last would resurrect the previous
 * account's name in localStorage — and the remounted tab would
 * display it as the connected user.
 *
 * One module-level sequence orders every writer: a refresh
 * captures the sequence when it starts and may write only while
 * no write or invalidation has moved it since. Authoritative
 * events (a device-auth terminal verdict, a credential switch /
 * Client ID change settling) write or invalidate unconditionally,
 * which rejects every refresh that started before them. A
 * refresh that lands first bumps the sequence, so an older
 * refresh still in flight cannot overwrite it afterwards. A
 * local-only refresh (authorized, no username fetched) writes
 * nothing and moves nothing, so it never blocks an explicit
 * refresh's username from landing.
 */
export interface TraktUsernameCacheGuard {
    /** Sequence a refresh starting now must still hold to write. */
    capture: () => number;
    /**
     * Reject every refresh captured so far without writing:
     * the account identity changed under them (credential
     * switch / Client ID change), and the refresh that follows
     * the change re-reads the truth.
     */
    invalidate: () => void;
    /**
     * Run `write` and advance the sequence, unless `captured`
     * names a refresh that started before the last write or
     * invalidation. Omitting `captured` writes unconditionally
     * (an authoritative event). Returns whether the write ran,
     * so callers update their rendered twin only on success.
     */
    tryWrite: (captured: number | undefined, write: () => void) => boolean;
}

export function createTraktUsernameCacheGuard(): TraktUsernameCacheGuard {
    let seq = 0;
    return {
        capture: () => seq,
        invalidate: () => {
            seq += 1;
        },
        tryWrite: (captured, write) => {
            if (captured !== undefined && captured !== seq) return false;
            seq += 1;
            write();
            return true;
        },
    };
}
