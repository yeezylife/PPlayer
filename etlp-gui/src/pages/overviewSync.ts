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

export type SyncPillAction =
    | { kind: "link"; url: string }
    | { kind: "split"; mappingHint: string | undefined; searchUrl: string }
    | { kind: "mapping"; mappingHint: string | undefined }
    | { kind: "static" };

/**
 * What a platform pill does when clicked: open its subject page, jump to
 * Bangumi ID Mapping (split with a Bangumi search half when a usable
 * search URL is present), or nothing. A URL that fails the https guard
 * never produces a link/split half; the mapping jump still applies.
 */
export function syncPillAction(
    platform: string,
    outcome: SyncOutcomeLike,
): SyncPillAction {
    if (outcome.url && isOpenableSyncUrl(outcome.url)) {
        return { kind: "link", url: outcome.url };
    }
    if (platform === "bangumi" && outcome.kind === "failed" && outcome.open_mapping) {
        const mappingHint = outcome.mapping_hint ?? undefined;
        if (outcome.search_url && isOpenableSyncUrl(outcome.search_url)) {
            return { kind: "split", mappingHint, searchUrl: outcome.search_url };
        }
        return { kind: "mapping", mappingHint };
    }
    return { kind: "static" };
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
