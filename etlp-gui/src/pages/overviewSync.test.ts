// Run with: npm test
import assert from "node:assert/strict";
import { test } from "node:test";

import {
    isBackfillOnlyOutcome,
    isOpenableSyncUrl,
    syncPillAction,
    syncSubtitleKind,
    syncRecordsSignature,
    syncSubtitleShowsMultiBgm,
} from "./overviewSync.ts";

const succeeded = (fields: Record<string, unknown> = {}) => ({
    outcome: {
        kind: "succeeded",
        current_summary: "",
        backfill_summary: "",
        backfill_count: 0,
        episodes_summary: "",
        ...fields,
    },
});
const outcome = (kind: string, fields: Record<string, unknown> = {}) => ({
    outcome: { kind, ...fields },
});

test("backfill-only: current empty with any backfill signal", () => {
    assert.equal(isBackfillOnlyOutcome(succeeded({ backfill_count: 3 }).outcome), true);
    assert.equal(
        isBackfillOnlyOutcome(succeeded({ backfill_summary: "E1–E3" }).outcome),
        true,
    );
    // Legacy record: split fields defaulted empty/0, only the "+…"
    // episodes_summary survives.
    assert.equal(
        isBackfillOnlyOutcome(succeeded({ episodes_summary: "+E1–E4" }).outcome),
        true,
    );
});

test("backfill-only: current progress or no signal is not backfill-only", () => {
    assert.equal(
        isBackfillOnlyOutcome(
            succeeded({
                current_summary: "E5",
                backfill_summary: "E1–E4",
                backfill_count: 4,
                episodes_summary: "E5 +E1–E4",
            }).outcome,
        ),
        false,
    );
    // Legacy current-episode record and summary-less success (movie).
    assert.equal(
        isBackfillOnlyOutcome(succeeded({ episodes_summary: "E5" }).outcome),
        false,
    );
    assert.equal(isBackfillOnlyOutcome(succeeded().outcome), false);
    assert.equal(
        isBackfillOnlyOutcome(outcome("partial", { backfill_count: 2 }).outcome),
        false,
    );
});

test("subtitle: failed and already take precedence", () => {
    assert.equal(
        syncSubtitleKind({
            backfill_count: 2,
            results: [succeeded({ backfill_count: 2 }), outcome("failed")],
        }),
        "failed",
    );
    assert.equal(syncSubtitleKind({ results: [outcome("partial")] }), "failed");
    assert.equal(
        syncSubtitleKind({
            results: [outcome("already_watched"), outcome("no_op")],
        }),
        "already",
    );
});

test("subtitle: backfill-only success is history backfill", () => {
    assert.equal(
        syncSubtitleKind({
            backfill_count: 4,
            results: [succeeded({ backfill_count: 4, backfill_summary: "E1–E4" })],
        }),
        "backfill",
    );
    // Legacy: record and outcome counts absent, "+…" summary only.
    assert.equal(
        syncSubtitleKind({
            results: [succeeded({ episodes_summary: "+E1–E4" })],
        }),
        "backfill",
    );
    // Backfill on one platform, already-watched on the other.
    assert.equal(
        syncSubtitleKind({
            backfill_count: 1,
            results: [succeeded({ backfill_count: 1 }), outcome("already_watched")],
        }),
        "backfill",
    );
});

test("subtitle: record-level backfill_count alone is a backfill signal", () => {
    // Only the record-level count says backfill: the sole outcome is
    // no_op, so no outcome carries a backfill signal of its own. Dropping
    // the record-level term from recordHasBackfill flips this to
    // "completed".
    assert.equal(
        syncSubtitleKind({ backfill_count: 3, results: [outcome("no_op")] }),
        "backfill",
    );
    // The record-level signal does not relabel a summary-less success
    // (movie / legacy current episode): that still counts as new current
    // progress, and already-watched precedence is likewise unaffected.
    assert.equal(
        syncSubtitleKind({ backfill_count: 3, results: [succeeded()] }),
        "completed",
    );
    assert.equal(
        syncSubtitleKind({
            backfill_count: 3,
            results: [outcome("already_watched")],
        }),
        "already",
    );
});

test("subtitle: any new current progress is completed", () => {
    assert.equal(
        syncSubtitleKind({
            backfill_count: 4,
            results: [
                succeeded({
                    current_summary: "E5",
                    backfill_count: 4,
                    backfill_summary: "E1–E4",
                }),
            ],
        }),
        "completed",
    );
    // Legacy current+backfill record: episodes_summary does not lead "+".
    assert.equal(
        syncSubtitleKind({
            backfill_count: 4,
            results: [succeeded({ episodes_summary: "E5 +E1–E4" })],
        }),
        "completed",
    );
    // One platform backfill-only, another marked the current episode.
    assert.equal(
        syncSubtitleKind({
            backfill_count: 2,
            results: [
                succeeded({ backfill_count: 2 }),
                succeeded({ current_summary: "E5" }),
            ],
        }),
        "completed",
    );
    assert.equal(syncSubtitleKind({ results: [succeeded()] }), "completed");
    assert.equal(syncSubtitleKind({ results: [outcome("no_op")] }), "completed");
});

test("URL guard: only parseable https opens", () => {
    assert.equal(isOpenableSyncUrl("https://bgm.tv/subject/1"), true);
    assert.equal(isOpenableSyncUrl("HTTPS://bgm.tv/subject/1"), true);
    assert.equal(isOpenableSyncUrl("http://bgm.tv/subject/1"), false);
    assert.equal(isOpenableSyncUrl("file:///etc/passwd"), false);
    assert.equal(isOpenableSyncUrl("javascript:alert(1)"), false);
    assert.equal(isOpenableSyncUrl("//bgm.tv/subject/1"), false);
    assert.equal(isOpenableSyncUrl("/subject/1"), false);
    assert.equal(isOpenableSyncUrl(""), false);
});

const failedMapping = (fields: Record<string, unknown> = {}) => ({
    kind: "failed",
    url: null,
    open_mapping: true,
    mapping_hint: "bangumi:",
    ...fields,
});

test("pill: unmatched prefers search link, mapping half beside it", () => {
    assert.deepEqual(
        syncPillAction(
            "bangumi",
            failedMapping({
                url: "https://bgm.tv/subject/1",
                search_url: "https://bgm.tv/subject_search/x",
            }),
        ),
        {
            linkUrl: "https://bgm.tv/subject_search/x",
            linkIsSearch: true,
            hasMapping: true,
            mappingHint: "bangumi:",
        },
    );
    // No usable search URL: the subject URL links instead, and the
    // mapping half still renders beside it.
    for (const search_url of [null, "", "http://bgm.tv/subject_search/x", "file:///x"]) {
        assert.deepEqual(
            syncPillAction(
                "bangumi",
                failedMapping({ url: "https://bgm.tv/subject/1", search_url }),
            ),
            {
                linkUrl: "https://bgm.tv/subject/1",
                linkIsSearch: false,
                hasMapping: true,
                mappingHint: "bangumi:",
            },
        );
    }
});

test("pill: dead URLs fall through, mapping survives beside static pill", () => {
    for (const search_url of [null, "", "http://bgm.tv/subject_search/x", "file:///x"]) {
        assert.deepEqual(syncPillAction("bangumi", failedMapping({ search_url })), {
            linkUrl: null,
            linkIsSearch: false,
            hasMapping: true,
            mappingHint: "bangumi:",
        });
    }
    // Non-https subject URL does not block the search fallback.
    assert.deepEqual(
        syncPillAction(
            "bangumi",
            failedMapping({
                url: "http://bgm.tv/subject/1",
                search_url: "https://bgm.tv/subject_search/x",
            }),
        ),
        {
            linkUrl: "https://bgm.tv/subject_search/x",
            linkIsSearch: true,
            hasMapping: true,
            mappingHint: "bangumi:",
        },
    );
});

test("pill: mapping requires bangumi failed + open_mapping", () => {
    // Trakt / no-mapping failures still link (subject preferred,
    // search as fallback) but never render the mapping half.
    assert.deepEqual(
        syncPillAction("trakt", failedMapping({ search_url: "https://x.example" })),
        {
            linkUrl: "https://x.example",
            linkIsSearch: true,
            hasMapping: false,
            mappingHint: undefined,
        },
    );
    assert.deepEqual(
        syncPillAction(
            "bangumi",
            failedMapping({
                open_mapping: false,
                url: "https://bgm.tv/subject/1",
                search_url: "https://bgm.tv/subject_search/x",
            }),
        ),
        {
            linkUrl: "https://bgm.tv/subject/1",
            linkIsSearch: false,
            hasMapping: false,
            mappingHint: undefined,
        },
    );
    assert.deepEqual(syncPillAction("bangumi", { kind: "succeeded", url: null }), {
        linkUrl: null,
        linkIsSearch: false,
        hasMapping: false,
        mappingHint: undefined,
    });
    // Absent hint normalizes to undefined for the mapping prefill,
    // while hasMapping still renders the jump.
    assert.deepEqual(syncPillAction("bangumi", failedMapping({ mapping_hint: null })), {
        linkUrl: null,
        linkIsSearch: false,
        hasMapping: true,
        mappingHint: undefined,
    });
});

test("pill: https subject URL links for trakt and already-watched", () => {
    // The link half is platform- and kind-agnostic: any outcome
    // with a guard-passing subject URL links, not just Bangumi
    // successes. Non-failed outcomes never fall back to search.
    for (const [platform, outcome, linkUrl] of [
        [
            "trakt",
            { kind: "succeeded", url: "https://trakt.tv/shows/x" },
            "https://trakt.tv/shows/x",
        ],
        [
            "trakt",
            { kind: "already_watched", url: "https://trakt.tv/shows/x" },
            "https://trakt.tv/shows/x",
        ],
        [
            "bangumi",
            { kind: "already_watched", url: "https://bgm.tv/subject/1" },
            "https://bgm.tv/subject/1",
        ],
        [
            "bangumi",
            { kind: "partial", url: "https://bgm.tv/subject/1" },
            "https://bgm.tv/subject/1",
        ],
    ] as const) {
        assert.deepEqual(syncPillAction(platform, outcome), {
            linkUrl,
            linkIsSearch: false,
            hasMapping: false,
            mappingHint: undefined,
        });
    }
    // Already-watched / succeeded without a usable subject URL
    // stays static — a stray search_url does not link.
    for (const outcome of [
        { kind: "already_watched", url: null },
        { kind: "already_watched", url: "http://trakt.tv/shows/x" },
        { kind: "succeeded", url: "http://trakt.tv/x" },
        {
            kind: "succeeded",
            url: null,
            search_url: "https://bgm.tv/subject_search/x",
        },
    ]) {
        assert.deepEqual(syncPillAction("trakt", outcome), {
            linkUrl: null,
            linkIsSearch: false,
            hasMapping: false,
            mappingHint: undefined,
        });
    }
});

test("multi-BGM suffix: backfill and completed, only when >1 subject", () => {
    // History backfill across split arcs shows the suffix too (kept
    // behavior, pinned here); failed/already never do.
    assert.equal(syncSubtitleShowsMultiBgm("backfill", 2), true);
    assert.equal(syncSubtitleShowsMultiBgm("completed", 3), true);
    assert.equal(syncSubtitleShowsMultiBgm("backfill", 1), false);
    assert.equal(syncSubtitleShowsMultiBgm("completed", 1), false);
    assert.equal(syncSubtitleShowsMultiBgm("failed", 2), false);
    assert.equal(syncSubtitleShowsMultiBgm("already", 2), false);
});

test("sync records signature: same-id in-place update changes it", () => {
    const before = [
        {
            id: 1,
            timestamp_ms: 5,
            results: [{ outcome: { kind: "failed", reason: "a" } }],
        },
    ];
    const after = [
        { id: 1, timestamp_ms: 5, results: [{ outcome: { kind: "succeeded" } }] },
    ];
    assert.notEqual(syncRecordsSignature(before), syncRecordsSignature(after));
    assert.equal(
        syncRecordsSignature(before),
        syncRecordsSignature(structuredClone(before)),
    );
});
