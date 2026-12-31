// Pure decision helpers for the Overview recent-sync list, split out of
// Overview.tsx so the subtitle / pill / URL-guard logic is unit-testable
// (overviewSync.test.ts, run via `npm test`).
//
// Inputs are structural subsets of the backend DTOs: only the fields each
// decision reads, all optional where a legacy persisted record may lack
// them (serde defaults fill absent fields with "" / 0 / false before the
// record reaches the frontend, so "absent" and "empty" are the same here).

export interface SyncOutcomeLike {
    kind: string;
    current_summary?: string;
    backfill_summary?: string;
    backfill_count?: number;
    episodes_summary?: string;
    url?: string | null;
    open_mapping?: boolean;
    mapping_hint?: string | null;
    search_url?: string | null;
}

export interface SyncRecordLike {
    backfill_count?: number;
    results: readonly { outcome: SyncOutcomeLike }[];
}

function nonEmpty(s: string | undefined): boolean {
    return Boolean(s?.trim());
}

/**
 * Whether a succeeded outcome marked only backfilled (earlier) episodes,
 * with nothing from the current play session.
 *
 * Legacy records persisted before the current/backfill split have empty
 * `current_summary` / `backfill_summary` and `backfill_count` 0; their
 * only surviving signal is `episodes_summary`, which the backend formats
 * as "+E1–E4" for backfill-only (vs "E5" / "E5 +E1–E4" when the current
 * episode was marked). Without that check such records read as a fresh
 * current-episode sync and the subtitle mislabels them as completed
 * instead of history backfill.
 */
export function isBackfillOnlyOutcome(outcome: SyncOutcomeLike): boolean {
    if (outcome.kind !== "succeeded" || nonEmpty(outcome.current_summary)) {
        return false;
    }
    return (
        (outcome.backfill_count ?? 0) > 0 ||
        nonEmpty(outcome.backfill_summary) ||
        Boolean(outcome.episodes_summary?.trim().startsWith("+"))
    );
}

/** Whether a succeeded outcome newly marked current-session progress. */
function hasNewCurrentOutcome(outcome: SyncOutcomeLike): boolean {
    // A succeeded outcome with no backfill signal at all (empty summaries,
    // e.g. a movie or a legacy record whose episodes_summary is "E5")
    // counts as current progress, matching the pre-helper behavior.
    return outcome.kind === "succeeded" && !isBackfillOnlyOutcome(outcome);
}

function recordHasBackfill(rec: SyncRecordLike): boolean {
    // Record-level count may itself be absent (0) on legacy records, so
    // also accept any backfill-only outcome as proof of backfill.
    return (
        (rec.backfill_count ?? 0) > 0 ||
        rec.results.some((r) => isBackfillOnlyOutcome(r.outcome))
    );
}

export type SyncSubtitleKind = "failed" | "already" | "backfill" | "completed";

/** Which subtitle label a recent-sync record gets. */
export function syncSubtitleKind(rec: SyncRecordLike): SyncSubtitleKind {
    const actionable = rec.results.filter((r) => r.outcome.kind !== "no_op");
    if (
        actionable.some(
            (r) => r.outcome.kind === "failed" || r.outcome.kind === "partial",
        )
    ) {
        return "failed";
    }
    if (
        actionable.length > 0 &&
        actionable.every((r) => r.outcome.kind === "already_watched")
    ) {
        return "already";
    }
    if (
        !actionable.some((r) => hasNewCurrentOutcome(r.outcome)) &&
        recordHasBackfill(rec)
    ) {
        return "backfill";
    }
    return "completed";
}

/**
 * Only https:// sync URLs may be handed to the OS opener. Record URLs come
 * from backend sync results; refuse anything else (http:, file:, custom
 * schemes, unparseable) instead of opening it.
 */
export function isOpenableSyncUrl(url: string): boolean {
    try {
        return new URL(url).protocol === "https:";
    } catch {
        return false;
    }
}

/**
 * What a platform pill renders as: an optional https link half
 * plus an optional Bangumi-mapping half. The two halves are
 * independent — a failed unmatched outcome can carry both (search
 * or subject link beside the `未匹配` mapping jump), either, or
 * neither (static pill).
 */
export interface SyncPillAction {
    /** Guard-passing https URL for the pill half, or null for static. */
    linkUrl: string | null;
    /** True when `linkUrl` is the Bangumi search URL, not a subject page. */
    linkIsSearch: boolean;
    /** True when the mapping-jump half renders beside the pill. */
    hasMapping: boolean;
    /** Prefill for the mapping jump; undefined when none was recorded. */
    mappingHint: string | undefined;
}

/**
 * Decide a platform pill's halves. Only https URLs link (see
 * `isOpenableSyncUrl`): a subject/search URL failing the guard
 * falls through to the next usable half instead of rendering a
 * button whose click can only fail — a failed outcome with a
 * dead subject URL still links its search URL, and one with both
 * dead keeps its mapping jump beside a static pill. The mapping
 * half requires a failed Bangumi outcome with `open_mapping`;
 * for such an outcome the search URL is the primary link (it is
 * how the user finds the subject to map), with the subject URL
 * as fallback. Other failed outcomes prefer the subject URL and
 * fall back to search; non-failed outcomes link only their
 * subject URL.
 */
export function syncPillAction(
    platform: string,
    outcome: SyncOutcomeLike,
): SyncPillAction {
    const hasMapping =
        platform === "bangumi" &&
        outcome.kind === "failed" &&
        Boolean(outcome.open_mapping);
    const subjectUrl = outcome.url && isOpenableSyncUrl(outcome.url) ? outcome.url : null;
    const searchUrl =
        outcome.kind === "failed" &&
        outcome.search_url &&
        isOpenableSyncUrl(outcome.search_url)
            ? outcome.search_url
            : null;
    const linkIsSearch = hasMapping
        ? searchUrl !== null
        : subjectUrl === null && searchUrl !== null;
    const linkUrl = linkIsSearch ? searchUrl : subjectUrl;
    return {
        linkUrl,
        linkIsSearch,
        hasMapping,
        mappingHint: hasMapping ? (outcome.mapping_hint ?? undefined) : undefined,
    };
}

/**
 * Whether the subtitle gets the "命中 N 个 Bangumi 条目" suffix: only
 * success-flavored kinds (completed / history backfill) spanning more
 * than one Bangumi subject. Backfill records carry it too — a history
 * backfill across split arcs hits several subjects just like a fresh
 * completion does.
 */
export function syncSubtitleShowsMultiBgm(
    kind: SyncSubtitleKind,
    bgmCount: number,
): boolean {
    return (kind === "backfill" || kind === "completed") && bgmCount > 1;
}

/**
 * Identity signature for the recent-sync list: the full serialized
 * records. The previous field-picked signature (id, timestamp,
 * result count, diagnostic presence, web_url) missed same-id
 * updates — a record whose outcome/summaries changed in place
 * never re-rendered. The list is capped at 20 records and polled
 * every 5s, so serializing it is cheaper than the render it skips.
 */
export function syncRecordsSignature(list: readonly unknown[]): string {
    return JSON.stringify(list);
}
