/**
 * Epoch + in-flight guard for the Logs page's overlapping reads,
 * kept JSX-free so it can be unit-tested with `node --test`.
 *
 * Three reads race the buffer: the initial tail page, the 800ms
 * live-tail poll, and scroll-up older pages. Two events replace
 * what the buffer means while those reads are in flight: switching
 * the log source (app ↔ mpv, or a different mpv file) and clearing
 * the file on disk. A read that started before either event holds
 * rows — and a byte cursor — from the old buffer: appending them
 * mixes the old source's rows into the new one, resurrects cleared
 * rows, and overwrites the reset cursor with a pre-clear offset,
 * after which every row written below that offset is skipped
 * forever. So every read captures the epoch it started in and
 * applies its result only while that epoch is still current;
 * source switches and clears `invalidate()` to move the epoch.
 * All three reads share the one epoch, so a clear also discards an
 * in-flight older page, not just tail rows.
 *
 * A clear's own completion needs the opposite discrimination.
 * It resolves after an IPC round-trip the user can switch source
 * during: resetting then would wipe the new source's buffer and
 * zero its cursors while it stays initialized, so the poll would
 * re-pull the whole file and scroll-up paging would never page
 * again. But comparing the epoch captured at clear start would
 * also skip the reset after an ABA switch back to the cleared
 * file, whose reload may hold the pre-clear page and cursor.
 * So the clear compares buffer identity — source, plus the mpv
 * path while mpv is the source — and resets only while the
 * buffer on screen is still (or again) the file it cleared.
 *
 * The poll additionally needs an in-flight guard: an IPC round-trip
 * slower than the 800ms interval would otherwise let the next tick
 * re-read from the same cursor and append the same rows twice.
 * `tryBeginTail` admits one tail read per epoch. It is keyed by
 * epoch, not a plain boolean, so the first poll after a source
 * switch or clear is not blocked behind the previous epoch's
 * still-running read (whose result will be discarded anyway), and
 * that stale read's `endTail` cannot clear the new read's hold.
 */
export interface LogLoadGuard {
    /** Epoch a read starting now belongs to. */
    currentEpoch: () => number;
    /** Whether `epoch` is still the live buffer's epoch. */
    isCurrent: (epoch: number) => boolean;
    /**
     * Move to a new epoch: every read still in flight becomes
     * stale and must discard its rows and cursor on resolution.
     */
    invalidate: () => void;
    /**
     * Admit a live-tail read for `epoch`, synchronously, before
     * any `await`. False when a tail read for the same epoch is
     * already in flight (the poll tick is skipped; the running
     * read advances the cursor, and the next tick catches up) or
     * when `epoch` is already stale.
     */
    tryBeginTail: (epoch: number) => boolean;
    /**
     * Release the tail hold taken for `epoch`. A stale epoch's
     * release is a no-op when a newer epoch's read has since
     * taken the hold.
     */
    endTail: (epoch: number) => void;
}

/** Which log file the buffer on screen belongs to. */
export interface LogBufferIdentity {
    source: "app" | "mpv";
    /** The mpv file while mpv is the source; null for the app log. */
    mpvPath: string | null;
}

/**
 * Identity of the buffer for `source`. The mpv path is normalized
 * away for the app source: it can still move underneath (the
 * default path resolving, a remembered pick being dropped) while
 * the app buffer is untouched, and that must not read as a source
 * switch. App and mpv-with-no-file stay distinct even though
 * both carry a null path.
 */
export function logBufferIdentity(
    source: "app" | "mpv",
    mpvPath: string | null,
): LogBufferIdentity {
    return { source, mpvPath: source === "mpv" ? mpvPath : null };
}

/**
 * Whether a finished clear may reset the buffer: only while the
 * buffer on screen is the file the clear emptied. Identity, not
 * epoch — switching away and back to the same file (ABA) moves
 * the epoch twice, yet that buffer may have reloaded the
 * pre-clear page, so it still needs the reset.
 */
export function isSameLogBufferIdentity(
    target: LogBufferIdentity,
    current: LogBufferIdentity,
): boolean {
    return target.source === current.source && target.mpvPath === current.mpvPath;
}

/**
 * Whether the log view is pinned to (near) the bottom — the
 * same test that drives auto-scroll. Live-tail appends may
 * trim the oldest rows only in this state: trimming rows above
 * a reader who scrolled up shifts every surviving row up by
 * the trimmed height while `scrollTop` stays put, so the
 * viewport jumps to later lines (and the rows being read may
 * be the ones dropped). A view shorter than its viewport
 * (negative distance) is at the bottom by construction. A
 * hidden panel's zeroes also satisfy this test, so append
 * capping must not use it alone — see `logAppendCap`.
 */
export function isNearLogBottom(
    scrollHeight: number,
    scrollTop: number,
    clientHeight: number,
): boolean {
    return scrollHeight - scrollTop - clientHeight < 40;
}

/**
 * Cap for a live-tail append, from the view's scroll metrics.
 * The ordinary cap applies only while the reader is visibly
 * pinned to the bottom of the unfiltered buffer. Every other
 * state takes the hard cap, because its metrics cannot prove
 * the reader is at the buffer's bottom:
 * - scrolled up reading (trimming would jump the viewport);
 * - hidden (`display: none` zeroes every metric, so an
 *   in-flight poll resolving after a page switch would read
 *   as "at bottom" and trim the scrolled-up buffer — rows
 *   being read included — leaving a paging gap `oldestRef`
 *   never backfills);
 * - filter active (the DOM shows a subset, so near-bottom
 *   of the subset says nothing about the buffer);
 * - no element at all.
 * Returning to a visible, unfiltered bottom lets the next
 * append trim back to the ordinary cap.
 */
export function logAppendCap(
    view: {
        scrollHeight: number;
        scrollTop: number;
        clientHeight: number;
    } | null,
    filterActive: boolean,
    maxLines: number,
    hardMaxLines: number,
): number {
    if (!view || filterActive || view.clientHeight <= 0) {
        return hardMaxLines;
    }
    return isNearLogBottom(view.scrollHeight, view.scrollTop, view.clientHeight)
        ? maxLines
        : hardMaxLines;
}

/**
 * Append live-tail rows under the rendered-line cap, trimming
 * from the top (oldest) end. Generic over the row type so the
 * page's id-carrying entries keep their identity through the
 * trim — index keys would reassign every surviving row to a
 * different component and defeat the memoized line view. The
 * caller picks the cap: the ordinary cap while pinned to the
 * bottom, a separate hard cap while scrolled up reading (see
 * `isNearLogBottom`), so the buffer stays bounded without
 * trimming under the reader until the hard cap is reached.
 */
export function appendCappedLogLines<T>(
    prev: readonly T[],
    next: readonly T[],
    maxLines: number,
): T[] {
    const merged = [...prev, ...next];
    return merged.length > maxLines ? merged.slice(-maxLines) : merged;
}

/**
 * Prepend an older page under the same cap, trimming from the
 * bottom (newest) end: scroll-up paging must not grow the DOM
 * without bound. The live-tail cursor is unaffected — rows
 * trimmed here are not re-fetched, and the next tail append
 * lands after the retained window, exactly as a tail trim
 * drops the oldest retained rows.
 */
export function prependCappedLogLines<T>(
    older: readonly T[],
    prev: readonly T[],
    maxLines: number,
): T[] {
    const merged = [...older, ...prev];
    return merged.length > maxLines ? merged.slice(0, maxLines) : merged;
}

export function createLogLoadGuard(): LogLoadGuard {
    let epoch = 0;
    // Epoch of the tail read in flight, or null when idle. A stale
    // epoch here never blocks the current epoch's read.
    let tailEpoch: number | null = null;
    return {
        currentEpoch: () => epoch,
        isCurrent: (candidate) => candidate === epoch,
        invalidate: () => {
            epoch += 1;
        },
        tryBeginTail: (candidate) => {
            if (candidate !== epoch || tailEpoch === candidate) return false;
            tailEpoch = candidate;
            return true;
        },
        endTail: (candidate) => {
            if (tailEpoch === candidate) tailEpoch = null;
        },
    };
}
