/**
 * Pure helpers for the sync HostScope control, kept JSX-free so they can
 * be unit-tested with `node --test`.
 */

/** Split a comma-separated host keyword string into trimmed, non-empty tags. */
export function parseHostList(raw: string): string[] {
    return raw
        .split(",")
        .map((s) => s.trim())
        .filter((s) => s.length > 0);
}

export type HostAddResult =
    | {
          kind: "accept";
          /** Full next host list to commit. */
          hosts: string[];
          /** Some pasted entries were already present and were skipped. */
          skippedDuplicates: boolean;
      }
    | {
          kind: "reject";
          /**
           * Why nothing was added. The caller keeps the typed input and
           * shows feedback instead of silently swallowing it:
           * - `wildcard`: input contains a standalone `.` (all-servers
           *   marker, which belongs to the scope switch, not the tag list)
           * - `duplicate`: every entry is already in the list
           * - `empty`: input held no host tokens at all (e.g. `,,,`)
           */
          reason: "wildcard" | "duplicate" | "empty";
      };

/** Evaluate adding `input` (one host or a pasted comma list) to `existing`. */
export function evaluateHostAdd(
    input: string,
    existing: readonly string[],
): HostAddResult {
    const tokens = parseHostList(input);
    if (tokens.length === 0) return { kind: "reject", reason: "empty" };
    if (tokens.includes(".")) return { kind: "reject", reason: "wildcard" };
    const additions: string[] = [];
    let skippedDuplicates = false;
    for (const token of tokens) {
        if (existing.includes(token) || additions.includes(token)) {
            skippedDuplicates = true;
        } else {
            additions.push(token);
        }
    }
    if (additions.length === 0) return { kind: "reject", reason: "duplicate" };
    return {
        kind: "accept",
        hosts: [...existing, ...additions],
        skippedDuplicates,
    };
}

export type HostAddSettlement =
    | { accepted: true; skippedDuplicates: boolean }
    | {
          accepted: false;
          /**
           * The commit did not land (and was not superseded by a newer
           * user action). The caller must retain the typed input and
           * show feedback, exactly as for a `reject` above — an
           * optimistically shown tag rolling back must not take the
           * user's text with it.
           */
          reason: "save-failed";
      };

/**
 * Settle an accepted host add once its commit finishes. `consumed` is
 * true when the write landed, or when a newer user action superseded
 * it (scope switch, chip removal) and now owns the list state — in
 * both cases the input has done its job and may be cleared. Only a
 * plain failure keeps the input alive for a retry.
 */
export function settleHostAdd(
    result: Extract<HostAddResult, { kind: "accept" }>,
    consumed: boolean,
): HostAddSettlement {
    return consumed
        ? { accepted: true, skippedDuplicates: result.skippedDuplicates }
        : { accepted: false, reason: "save-failed" };
}

// ── Saved custom hosts (switch-back target) ─────────────────────────────────
//
// Switching to "all servers" persists only "." — the custom list
// survives nowhere in the config — so the one-click switch back
// to "specific domains" needs the list remembered outside the
// component: component memory dies on navigation, and returning
// to the section then offered an empty editor with the domains
// gone. The store lives at module level (the caller owns one
// instance for the app's lifetime), keyed by the field's stable
// gate key so the Bangumi and Trakt scopes never share a target.
//
// Each entry also records the persisted raw value it was
// remembered against. Resolving against a different raw value
// means the config changed outside this control (hand edit,
// reload after an external change): the remembered list is
// stale and must not resurrect — it is re-derived from the
// persisted value instead. A whole-file restore/reset can land
// on the identical raw value ("." over ".") and is therefore
// invisible to that check, so the caller clears the store
// outright when one settles.
//
// A commit remembers its target *before* its write lands, marked
// pending: until the write settles, the persisted value still
// holds the pre-commit raw value, so a remount resolving against
// it would see a raw mismatch and destructively re-derive —
// losing the very list the in-flight switch to "." is about to
// make unrecoverable from the config. A pending entry therefore
// resolves to its remembered target untouched; the commit's
// settlement confirms it (write landed) or restores the prior
// entry (write failed), and only then does raw-value checking
// resume.

export interface SavedCustomHostStore {
    entries: Map<string, { custom: string; raw: string; pending: boolean }>;
}

export function createSavedCustomHostStore(): SavedCustomHostStore {
    return { entries: new Map() };
}

/** Custom (non-wildcard) part of a raw host value, as a host string. */
function customPartOf(raw: string): string {
    return parseHostList(raw)
        .filter((host) => host !== ".")
        .join(", ");
}

/**
 * Remember `custom` as the switch-back target for `key`, valid
 * while the persisted value is `raw` (the value the commit that
 * produced this target persisted). `pending` marks a commit
 * whose write has not settled yet: resolving must not
 * re-derive over it (see the store comment above). Settling
 * re-remembers without the mark — confirming the landed target,
 * or restoring the prior entry after a failure.
 */
export function rememberSavedCustom(
    store: SavedCustomHostStore,
    key: string,
    custom: string,
    raw: string,
    pending = false,
): void {
    store.entries.set(key, { custom, raw, pending });
}

/**
 * The switch-back target for `key` given the currently persisted
 * raw value. A pending entry (its commit still in flight, the
 * persisted value not yet caught up) resolves to its remembered
 * target untouched. Otherwise a remembered target is honoured
 * only against the exact raw value it was remembered for;
 * anything else re-derives (and re-remembers) the target from
 * the persisted value, so an externally changed config never
 * resurrects a list it no longer holds.
 */
export function resolveSavedCustom(
    store: SavedCustomHostStore,
    key: string,
    persistedRaw: string,
): string {
    const entry = store.entries.get(key);
    if (entry?.pending) return entry.custom;
    if (entry && entry.raw === persistedRaw) return entry.custom;
    const custom = customPartOf(persistedRaw);
    store.entries.set(key, { custom, raw: persistedRaw, pending: false });
    return custom;
}

/** Drop every remembered target (a restore/reset replaced the file). */
export function clearSavedCustomHosts(store: SavedCustomHostStore): void {
    store.entries.clear();
}

/** Forget one remembered target (a failed commit restoring its prior entry). */
export function forgetSavedCustom(store: SavedCustomHostStore, key: string): void {
    store.entries.delete(key);
}
