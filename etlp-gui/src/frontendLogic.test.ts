// Run with: npm test
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { test } from "node:test";

import {
    isTopModalTrap,
    modalTrapPopFocus,
    modalTrapZIndex,
    pushModalTrap,
    removeModalTrap,
    trapTabTargetIndex,
} from "./components/modalFocusTrapLogic.ts";
import {
    clampSelectHighlight,
    hasInertAncestor,
    resolveSelectDisplay,
} from "./components/selectMenuLogic.ts";
import { defaultDisplay, normalizeDisplaySettings } from "./display.ts";
import {
    canStartCurtainDrag,
    curtainDragMoveAction,
    curtainDragTeardownTarget,
    curtainDragUpAction,
    CURTAIN_REVEAL_TTL_MS,
    isCurtainDragPointer,
    isCurtainOpen,
    settlePendingCurtainReveal,
    transientOpenAfterRefreshFailure,
} from "./pages/curtainLogic.ts";
import {
    clearSavedCustomHosts,
    createSavedCustomHostStore,
    evaluateHostAdd,
    forgetSavedCustom,
    parseHostList,
    rememberSavedCustom,
    resolveSavedCustom,
    settleHostAdd,
} from "./pages/hostScope.ts";
import { isImeComposing } from "./keyboardLogic.ts";
import {
    appendCappedLogLines,
    createLogLoadGuard,
    isNearLogBottom,
    isSameLogBufferIdentity,
    logAppendCap,
    logBufferIdentity,
    logCursorAfterAppendTrim,
    planOlderLogPage,
    prependCappedLogLines,
} from "./pages/logLoadLogic.ts";
import {
    createKeyedSerialQueue,
    createLatestRequestGuard,
    createSharedGate,
    createSharedGateRegistry,
    createWaitLatestLoad,
    isSharedGateBlocked,
    isSharedGateOccupied,
    observeGateSettleReload,
    releaseAllSharedGates,
    releaseSharedGate,
    releaseSharedGateIfGeneration,
    releaseSharedHold,
    sharedGateFor,
    sharedGateSettleEpoch,
    subscribeSharedGate,
    tryAcquireAllSharedGates,
    tryAcquireGateIfRegistryIdle,
    tryAcquireSharedGate,
    tryAcquireSharedHold,
} from "./pages/sharedGateLogic.ts";
import {
    canStartMappingDrag,
    finishMappingMutation,
    fmtMappingEntry,
    mappingEntryIndex,
    parseMappingEntry,
    isMappingDragPointer,
    isMappingDragRelease,
    mappingDragMoveAction,
    tryStartMappingMutation,
    type MappingMutationKind,
} from "./pages/subjectMapLogic.ts";
import { canStartTagMutation, scopedTagIndex } from "./pages/tagListLogic.ts";
import {
    enqueueTraktAction,
    settleTraktQueueAfterCredentialWrite,
} from "./pages/traktPendingQueue.ts";
import { createTraktTerminalBuffer } from "./pages/traktTerminalBuffer.ts";
import { createTraktUsernameCacheGuard } from "./pages/traktUsernameCacheGuard.ts";

// Settings was split into a shell (pages/Settings.tsx) plus section
// components (pages/settings/*.tsx and their .ts plumbing); wiring
// assertions below pin the whole Settings surface, so they read the
// concatenation. File order
// is sorted for determinism; assertions that slice by indexOf must
// still find their anchors within one file's span.
function readSettingsSource(): string {
    const shell = readFileSync(new URL("./pages/Settings.tsx", import.meta.url), "utf8");
    const sections = readdirSync(new URL("./pages/settings/", import.meta.url))
        .filter((name) => name.endsWith(".tsx") || name.endsWith(".ts"))
        .sort()
        .map((name) =>
            readFileSync(new URL(`./pages/settings/${name}`, import.meta.url), "utf8"),
        );
    return [shell, ...sections].join("\n");
}

// ── SelectMenu unknown value ─────────────────────────────────────────────────

const OPTIONS = [
    { value: "mpv", label: "mpv" },
    { value: "vlc", label: "VLC" },
];

test("select display: known value shows its label", () => {
    assert.deepEqual(resolveSelectDisplay("vlc", OPTIONS), {
        selectedIdx: 1,
        label: "VLC",
        unknown: false,
    });
});

test("select display: unknown value shows verbatim, never the first option", () => {
    assert.deepEqual(resolveSelectDisplay("custom-player", OPTIONS), {
        selectedIdx: -1,
        label: "custom-player",
        unknown: true,
    });
    assert.deepEqual(resolveSelectDisplay("", OPTIONS), {
        selectedIdx: -1,
        label: "—",
        unknown: true,
    });
    assert.equal(resolveSelectDisplay("mpv", []).unknown, true);
});

// ── HostScope add evaluation ─────────────────────────────────────────────────

test("host add: single and pasted comma lists are accepted", () => {
    assert.deepEqual(evaluateHostAdd("emby.example.com", []), {
        kind: "accept",
        hosts: ["emby.example.com"],
        skippedDuplicates: false,
    });
    assert.deepEqual(evaluateHostAdd("a.com, b.com", ["c.com"]), {
        kind: "accept",
        hosts: ["c.com", "a.com", "b.com"],
        skippedDuplicates: false,
    });
});

test("host add: wildcard anywhere rejects the whole input", () => {
    assert.deepEqual(evaluateHostAdd(".", []), {
        kind: "reject",
        reason: "wildcard",
    });
    assert.deepEqual(evaluateHostAdd("a.com, .", []), {
        kind: "reject",
        reason: "wildcard",
    });
});

test("host add: duplicates and empty tokens are rejected, partial dup flagged", () => {
    assert.deepEqual(evaluateHostAdd("a.com", ["a.com"]), {
        kind: "reject",
        reason: "duplicate",
    });
    assert.deepEqual(evaluateHostAdd("a.com, a.com", ["a.com"]), {
        kind: "reject",
        reason: "duplicate",
    });
    assert.deepEqual(evaluateHostAdd(",,,", []), {
        kind: "reject",
        reason: "empty",
    });
    assert.deepEqual(evaluateHostAdd("a.com, b.com, b.com", ["a.com"]), {
        kind: "accept",
        hosts: ["a.com", "b.com"],
        skippedDuplicates: true,
    });
});

test("parseHostList trims and drops empties", () => {
    assert.deepEqual(parseHostList(" a.com ,, b.com "), ["a.com", "b.com"]);
    assert.deepEqual(parseHostList(""), []);
});

// ── Trakt pending queue ──────────────────────────────────────────────────────

test("trakt queue: second action queues behind the first, never overwrites", () => {
    let queue = enqueueTraktAction([], "login");
    queue = enqueueTraktAction(queue, "switch");
    assert.deepEqual(queue, ["login", "switch"]);
    queue = enqueueTraktAction([], "switch");
    queue = enqueueTraktAction(queue, "login");
    assert.deepEqual(queue, ["switch", "login"]);
});

test("trakt queue: re-queueing the same action is a no-op", () => {
    assert.deepEqual(enqueueTraktAction(["login"], "login"), ["login"]);
    assert.deepEqual(enqueueTraktAction(["login", "switch"], "switch"), [
        "login",
        "switch",
    ]);
});

// ── Curtain transient override ───────────────────────────────────────────────

test("curtain: persisted preference governs without a transient override", () => {
    const base = { initialLoaded: true, recordsExist: true, transientOpen: false };
    assert.equal(isCurtainOpen({ ...base, pref: "closed" }), false);
    assert.equal(isCurtainOpen({ ...base, pref: "open" }), true);
    assert.equal(isCurtainOpen({ ...base, pref: null }), true);
});

test("curtain: notification override opens over a closed preference", () => {
    assert.equal(
        isCurtainOpen({
            initialLoaded: true,
            recordsExist: true,
            pref: "closed",
            transientOpen: true,
        }),
        true,
    );
});

test("curtain: override never opens before load or without records", () => {
    assert.equal(
        isCurtainOpen({
            initialLoaded: false,
            recordsExist: true,
            pref: "closed",
            transientOpen: true,
        }),
        false,
    );
    assert.equal(
        isCurtainOpen({
            initialLoaded: true,
            recordsExist: false,
            pref: "open",
            transientOpen: true,
        }),
        false,
    );
});

// ── HostScope save-failure settlement ────────────────────────────────────────

test("host add settlement: landed or superseded commit clears the input", () => {
    const accepted = evaluateHostAdd("a.com, b.com, b.com", ["a.com"]);
    assert.equal(accepted.kind, "accept");
    if (accepted.kind !== "accept") return;
    assert.deepEqual(settleHostAdd(accepted, true), {
        accepted: true,
        skippedDuplicates: true,
    });
});

test("host add settlement: failed commit retains input like a rejection", () => {
    const accepted = evaluateHostAdd("emby.example.com", []);
    assert.equal(accepted.kind, "accept");
    if (accepted.kind !== "accept") return;
    // accepted:false is the retain-input signal the tag row keys on;
    // the typed text must survive the optimistic rollback.
    assert.deepEqual(settleHostAdd(accepted, false), {
        accepted: false,
        reason: "save-failed",
    });
});

// ── Trakt queue credential-write settlement ──────────────────────────────────

test("trakt queue: successful credential write keeps queued actions in order", () => {
    assert.deepEqual(settleTraktQueueAfterCredentialWrite(["login"], true), {
        queue: ["login"],
        dropped: [],
    });
    assert.deepEqual(settleTraktQueueAfterCredentialWrite(["switch", "login"], true), {
        queue: ["switch", "login"],
        dropped: [],
    });
});

test("trakt queue: failed switch drops the login queued behind it", () => {
    // The login was clicked for the built-in Client ID; running it
    // after a failed switch would use the old custom ID.
    assert.deepEqual(settleTraktQueueAfterCredentialWrite(["login"], false), {
        queue: [],
        dropped: ["login"],
    });
    assert.deepEqual(settleTraktQueueAfterCredentialWrite(["login", "switch"], false), {
        queue: [],
        dropped: ["login", "switch"],
    });
    assert.deepEqual(settleTraktQueueAfterCredentialWrite([], false), {
        queue: [],
        dropped: [],
    });
});

test("trakt queue: client_secret save settles the queue like client_id", () => {
    // Switch/login clicked while a secret save is in flight queue
    // behind it (so the switch clears the settled secret instead of
    // the late write resurrecting it under the built-in ID); a failed
    // secret save drops them rather than running against stale
    // credentials, a successful one keeps click order.
    assert.deepEqual(settleTraktQueueAfterCredentialWrite(["switch"], true), {
        queue: ["switch"],
        dropped: [],
    });
    assert.deepEqual(settleTraktQueueAfterCredentialWrite(["switch", "login"], false), {
        queue: [],
        dropped: ["switch", "login"],
    });
});

// ── Curtain pending reveal settlement ────────────────────────────────────────

const PENDING = { generation: 3, issuedAt: 1_000 };

test("curtain reveal: own refresh finding records opens and consumes", () => {
    assert.deepEqual(
        settlePendingCurtainReveal({
            pending: PENDING,
            generation: 3,
            outcome: "records",
            authoritative: true,
            now: 1_500,
        }),
        { pending: null, transientOpen: true, expired: false },
    );
});

test("curtain reveal: own refresh empty/failed drops without opening", () => {
    for (const outcome of ["empty", "failed"] as const) {
        assert.deepEqual(
            settlePendingCurtainReveal({
                pending: PENDING,
                generation: 3,
                outcome,
                authoritative: true,
                now: 1_500,
            }),
            { pending: null, transientOpen: false, expired: false },
        );
    }
});

test("curtain reveal: unrelated empty/failed poll cannot cancel a pending reveal", () => {
    for (const outcome of ["empty", "failed"] as const) {
        assert.deepEqual(
            settlePendingCurtainReveal({
                pending: PENDING,
                generation: 3,
                outcome,
                authoritative: false,
                now: 1_500,
            }),
            { pending: PENDING, transientOpen: null, expired: false },
        );
    }
    // But any refresh finding records consumes it promptly.
    assert.deepEqual(
        settlePendingCurtainReveal({
            pending: PENDING,
            generation: 3,
            outcome: "records",
            authoritative: false,
            now: 1_500,
        }),
        { pending: null, transientOpen: true, expired: false },
    );
});

test("curtain reveal: stale generation settlement is ignored", () => {
    assert.deepEqual(
        settlePendingCurtainReveal({
            pending: PENDING,
            generation: 2,
            outcome: "records",
            authoritative: true,
            now: 1_500,
        }),
        { pending: PENDING, transientOpen: null, expired: false },
    );
    assert.deepEqual(
        settlePendingCurtainReveal({
            pending: null,
            generation: 3,
            outcome: "records",
            authoritative: true,
            now: 1_500,
        }),
        { pending: null, transientOpen: null, expired: false },
    );
});

test("curtain reveal: settlement past the TTL expires without opening", () => {
    const late = PENDING.issuedAt + CURTAIN_REVEAL_TTL_MS + 1;
    for (const outcome of ["records", "empty", "failed"] as const) {
        // expired flags the caller to invalidate the generation, so
        // the jump's own late refresh cannot revive the reveal the
        // way a poll-consumed pending=null legitimately would.
        assert.deepEqual(
            settlePendingCurtainReveal({
                pending: PENDING,
                generation: 3,
                outcome,
                authoritative: true,
                now: late,
            }),
            { pending: null, transientOpen: false, expired: true },
        );
    }
    // Exactly at the TTL the reveal is still valid.
    assert.deepEqual(
        settlePendingCurtainReveal({
            pending: PENDING,
            generation: 3,
            outcome: "records",
            authoritative: true,
            now: PENDING.issuedAt + CURTAIN_REVEAL_TTL_MS,
        }),
        { pending: null, transientOpen: true, expired: false },
    );
});

test("curtain reveal: refresh failure clears only a record-less override", () => {
    assert.equal(transientOpenAfterRefreshFailure(true, false), false);
    assert.equal(transientOpenAfterRefreshFailure(true, true), true);
    assert.equal(transientOpenAfterRefreshFailure(false, false), false);
    assert.equal(transientOpenAfterRefreshFailure(false, true), false);
});

// ── Curtain drag pointer ownership ───────────────────────────────────────────

test("curtain drag: only a primary pointer with no active drag may start", () => {
    assert.equal(
        canStartCurtainDrag({ activePointerId: null, isPrimary: true, button: 0 }),
        true,
    );
    // Second pointer while a drag is owned, even if primary for its type.
    assert.equal(
        canStartCurtainDrag({ activePointerId: 7, isPrimary: true, button: 0 }),
        false,
    );
    assert.equal(
        canStartCurtainDrag({ activePointerId: null, isPrimary: false, button: 0 }),
        false,
    );
    assert.equal(
        canStartCurtainDrag({ activePointerId: null, isPrimary: true, button: 2 }),
        false,
    );
});

test("curtain drag: move/up/cancel from another pointer are ignored", () => {
    assert.equal(isCurtainDragPointer(7, 7), true);
    assert.equal(isCurtainDragPointer(7, 8), false);
    assert.equal(isCurtainDragPointer(null, 7), false);
    assert.equal(isCurtainDragPointer(undefined, 7), false);
});

test("curtain drag: hover move after a missed release cancels the zombie", () => {
    // Owning pointer, primary button held: track (extra buttons ok).
    assert.equal(
        curtainDragMoveAction({ activePointerId: 7, pointerId: 7, buttons: 1 }),
        "track",
    );
    assert.equal(
        curtainDragMoveAction({ activePointerId: 7, pointerId: 7, buttons: 3 }),
        "track",
    );
    // Owning pointer but primary released (outside window / Alt-Tab,
    // pointerup never delivered): cancel, never drag on hover. A
    // still-held secondary button does not keep the drag alive.
    assert.equal(
        curtainDragMoveAction({ activePointerId: 7, pointerId: 7, buttons: 0 }),
        "cancel",
    );
    assert.equal(
        curtainDragMoveAction({ activePointerId: 7, pointerId: 7, buttons: 2 }),
        "cancel",
    );
    // Another pointer's buttonless move must not cancel this drag.
    assert.equal(
        curtainDragMoveAction({ activePointerId: 7, pointerId: 8, buttons: 0 }),
        "ignore",
    );
    assert.equal(
        curtainDragMoveAction({ activePointerId: null, pointerId: 7, buttons: 0 }),
        "ignore",
    );
});

test("curtain drag: undragged release toggles only back on the button", () => {
    const base = {
        activePointerId: 7,
        pointerId: 7,
        button: 0,
        moved: false,
        startedOnToggle: true,
    };
    assert.equal(curtainDragUpAction({ ...base, releasedOnToggle: true }), "toggle");
    // Pressed the lift/pull button, slid off, released elsewhere:
    // no toggle, and the trailing click is suppressed too.
    assert.equal(
        curtainDragUpAction({ ...base, releasedOnToggle: false }),
        "discard-suppress-click",
    );
    // Press started on the curtain body (dial core etc.): the click
    // belongs to whatever was actually clicked, never suppressed.
    assert.equal(
        curtainDragUpAction({
            ...base,
            startedOnToggle: false,
            releasedOnToggle: true,
        }),
        "discard",
    );
    assert.equal(
        curtainDragUpAction({
            ...base,
            startedOnToggle: false,
            releasedOnToggle: false,
        }),
        "discard",
    );
});

test("curtain drag: secondary release never finishes a primary drag", () => {
    const base = {
        activePointerId: 7,
        pointerId: 7,
        startedOnToggle: true,
        releasedOnToggle: true,
    };
    // Right button released while the left is still held, before and
    // after the movement threshold: ignored either way, so the real
    // primary release (and only it) finishes and suppresses its
    // click instead of toggling a second time.
    for (const moved of [false, true]) {
        assert.equal(curtainDragUpAction({ ...base, button: 2, moved }), "ignore");
        assert.equal(curtainDragUpAction({ ...base, button: 1, moved }), "ignore");
    }
    // Another pointer's primary release is likewise not ours.
    assert.equal(
        curtainDragUpAction({ ...base, pointerId: 8, button: 0, moved: true }),
        "ignore",
    );
    assert.equal(
        curtainDragUpAction({
            ...base,
            activePointerId: null,
            button: 0,
            moved: false,
        }),
        "ignore",
    );
});

test("curtain drag: dragged primary release settles wherever it lands", () => {
    const base = {
        activePointerId: 7,
        pointerId: 7,
        button: 0,
        moved: true,
    };
    assert.equal(
        curtainDragUpAction({
            ...base,
            startedOnToggle: true,
            releasedOnToggle: false,
        }),
        "drag-finish",
    );
    assert.equal(
        curtainDragUpAction({
            ...base,
            startedOnToggle: false,
            releasedOnToggle: false,
        }),
        "drag-finish",
    );
});

// ── Modal focus trap ─────────────────────────────────────────────────────────

test("modal trap: Tab wraps at both edges, mid-list moves naturally", () => {
    // Confirm modal shape: [Cancel, Confirm].
    assert.equal(trapTabTargetIndex({ count: 2, currentIndex: 1, shiftKey: false }), 0);
    assert.equal(trapTabTargetIndex({ count: 2, currentIndex: 0, shiftKey: true }), 1);
    assert.equal(
        trapTabTargetIndex({ count: 2, currentIndex: 0, shiftKey: false }),
        null,
    );
    assert.equal(trapTabTargetIndex({ count: 2, currentIndex: 1, shiftKey: true }), null);
    // Single control (restore-failed acknowledgement) traps onto itself.
    assert.equal(trapTabTargetIndex({ count: 1, currentIndex: 0, shiftKey: false }), 0);
    assert.equal(trapTabTargetIndex({ count: 1, currentIndex: 0, shiftKey: true }), 0);
});

test("modal trap: no controls parks focus on the card, never behind it", () => {
    // Restore-progress while running: Tab/Shift+Tab stay on the card
    // instead of walking to reset/delete behind the overlay.
    for (const shiftKey of [false, true]) {
        assert.equal(trapTabTargetIndex({ count: 0, currentIndex: -1, shiftKey }), -1);
    }
});

test("modal trap: escaped focus is pulled back inside", () => {
    assert.equal(trapTabTargetIndex({ count: 3, currentIndex: -1, shiftKey: false }), 0);
    assert.equal(trapTabTargetIndex({ count: 3, currentIndex: -1, shiftKey: true }), 2);
    // Stale index past the end (controls unmounted mid-modal).
    assert.equal(trapTabTargetIndex({ count: 2, currentIndex: 5, shiftKey: false }), 0);
});

test("modal stack: only the top modal traps; popping reveals the one below", () => {
    // Tray show-about over a Confirm, or a refresh Confirm over About:
    // whichever opened last is the sole Tab/Escape handler.
    const stack: string[] = [];
    pushModalTrap(stack, "confirm");
    assert.equal(isTopModalTrap(stack, "confirm"), true);
    pushModalTrap(stack, "about");
    assert.equal(isTopModalTrap(stack, "about"), true);
    assert.equal(isTopModalTrap(stack, "confirm"), false);
    assert.deepEqual(removeModalTrap(stack, "about"), {
        wasTop: true,
        newTop: "confirm",
    });
    assert.equal(isTopModalTrap(stack, "confirm"), true);
    assert.deepEqual(removeModalTrap(stack, "confirm"), {
        wasTop: true,
        newTop: null,
    });
    assert.equal(isTopModalTrap(stack, "confirm"), false);
});

test("modal stack: lower modal unmounting under the top keeps the top trapping", () => {
    // The lower modal's section navigates away under the About card:
    // removal is out of order, the top stays top (and its background
    // inert is recomputed by the hook), and focus is not stolen.
    const stack = ["confirm", "about"];
    assert.deepEqual(removeModalTrap(stack, "confirm"), {
        wasTop: false,
        newTop: "about",
    });
    assert.equal(isTopModalTrap(stack, "about"), true);
    // Removing an absent entry (double cleanup) changes nothing.
    assert.deepEqual(removeModalTrap(stack, "confirm"), {
        wasTop: false,
        newTop: "about",
    });
    assert.deepEqual(stack, ["about"]);
});

test("modal stack: pop focus restores into the revealed modal, never inert/unmounted", () => {
    const base = { wasTop: true, hasNewTop: true };
    // Previous element inside the revealed modal and usable: restore it.
    assert.equal(
        modalTrapPopFocus({
            ...base,
            previousUsable: true,
            previousInsideNewTop: true,
        }),
        "restore-previous",
    );
    // Previous element behind the revealed modal (would be inert), or
    // unmounted/disabled while covered: land on the revealed modal.
    assert.equal(
        modalTrapPopFocus({
            ...base,
            previousUsable: true,
            previousInsideNewTop: false,
        }),
        "focus-new-top",
    );
    assert.equal(
        modalTrapPopFocus({
            ...base,
            previousUsable: false,
            previousInsideNewTop: true,
        }),
        "focus-new-top",
    );
    // Nothing underneath: restore a usable previous element only.
    assert.equal(
        modalTrapPopFocus({
            wasTop: true,
            hasNewTop: false,
            previousUsable: true,
            previousInsideNewTop: false,
        }),
        "restore-previous",
    );
    assert.equal(
        modalTrapPopFocus({
            wasTop: true,
            hasNewTop: false,
            previousUsable: false,
            previousInsideNewTop: false,
        }),
        "none",
    );
    // Out-of-order lower removal never moves focus from the open top.
    assert.equal(
        modalTrapPopFocus({
            wasTop: false,
            hasNewTop: true,
            previousUsable: true,
            previousInsideNewTop: true,
        }),
        "none",
    );
});

test("modal stack: visual layer rises with depth, below the toast layer", () => {
    // Bottom modal keeps the stylesheet base; each stacked layer
    // paints above the one below it regardless of DOM order (a
    // Confirm inside <main> over the App-root About overlay).
    assert.equal(modalTrapZIndex(0), 60);
    assert.equal(modalTrapZIndex(1), 62);
    assert.equal(modalTrapZIndex(2), 64);
    assert.ok(modalTrapZIndex(2) > modalTrapZIndex(1));
    // Toasts (z-index 90) stay readable over any modal, however
    // deep the stack; a negative depth never drops below base.
    assert.ok(modalTrapZIndex(100) < 90);
    assert.equal(modalTrapZIndex(-1), 60);
});

// ── Tag list mutation gate ───────────────────────────────────────────────────

test("tag gate: idle and not dragging allows every mutation kind", () => {
    for (const kind of [
        "add",
        "remove",
        "reorder-start",
        "reorder-commit",
        "toggle-drawer",
    ] as const) {
        assert.equal(
            canStartTagMutation(kind, { mutationBusy: false, dragging: false }),
            true,
            kind,
        );
    }
});

test("tag gate: a save in flight blocks add/remove/reorder/collapse alike", () => {
    // Callers persist a whole list built from their rendered snapshot,
    // so any second mutation mid-save races last-writer-wins: the new
    // tag is swallowed or the deleted chip resurrects.
    for (const kind of [
        "add",
        "remove",
        "reorder-start",
        "reorder-commit",
        "toggle-drawer",
    ] as const) {
        assert.equal(
            canStartTagMutation(kind, { mutationBusy: true, dragging: false }),
            false,
            kind,
        );
        assert.equal(
            canStartTagMutation(kind, { mutationBusy: true, dragging: true }),
            false,
            kind,
        );
    }
});

test("tag gate: mid-drag only the drag's own commit may proceed", () => {
    const dragging = { mutationBusy: false, dragging: true };
    assert.equal(canStartTagMutation("reorder-commit", dragging), true);
    // Keyboard Enter in the input, a second pointer's remove click, or
    // keyboard collapse must not race/unmount the live drag.
    assert.equal(canStartTagMutation("add", dragging), false);
    assert.equal(canStartTagMutation("remove", dragging), false);
    assert.equal(canStartTagMutation("reorder-start", dragging), false);
    assert.equal(canStartTagMutation("toggle-drawer", dragging), false);
});

// ── Shared gate (survives navigation unmount) ────────────────────────────────

test("shared gate: a write started before unmount still blocks the remount", () => {
    // The gate object is module-level; a "remount" is just a new
    // subscriber/attempt against the same object, unlike a ref that
    // would be recreated empty with the component.
    const gate = createSharedGate();
    assert.equal(tryAcquireSharedGate(gate), true);
    // Navigating away and back mid-write: the second attempt sees
    // the gate held instead of racing the in-flight write.
    assert.equal(tryAcquireSharedGate(gate), false);
    releaseSharedGate(gate);
    assert.equal(tryAcquireSharedGate(gate), true);
    releaseSharedGate(gate);
    // A stray release neither wedges nor corrupts the gate.
    releaseSharedGate(gate);
    assert.equal(tryAcquireSharedGate(gate), true);
});

test("shared gate: generation-checked release cannot free a later holder", () => {
    const gate = createSharedGate();
    tryAcquireSharedGate(gate);
    const flowA = gate.generation;
    releaseSharedGate(gate);
    tryAcquireSharedGate(gate);
    const flowB = gate.generation;
    // Flow A's late terminal event / cancel arrives after B
    // re-acquired: it must not release B's hold.
    assert.equal(releaseSharedGateIfGeneration(gate, flowA), false);
    assert.equal(gate.busy, true);
    assert.equal(releaseSharedGateIfGeneration(gate, flowB), true);
    assert.equal(gate.busy, false);
    // And a repeat release of the same generation is a no-op.
    assert.equal(releaseSharedGateIfGeneration(gate, flowB), false);
});

test("shared gate: subscribers observe acquire/release, incl. another mount's", () => {
    const gate = createSharedGate();
    const seen: boolean[] = [];
    const unsubscribe = subscribeSharedGate(gate, () => seen.push(gate.busy));
    tryAcquireSharedGate(gate);
    // A refused acquire changes nothing and does not notify.
    tryAcquireSharedGate(gate);
    releaseSharedGate(gate, false);
    assert.deepEqual(seen, [true, false]);
    unsubscribe();
    tryAcquireSharedGate(gate);
    releaseSharedGate(gate);
    assert.deepEqual(seen, [true, false]);
});

test("shared gate: failed generation is recorded for cross-mount queue drops", () => {
    const gate = createSharedGate();
    tryAcquireSharedGate(gate);
    const firstGen = gate.generation;
    releaseSharedGate(gate, false);
    // A queue formed behind this write by a later mount compares
    // its recorded generation against this and drops instead of
    // running against the credentials the failed write left behind.
    assert.equal(gate.failedGeneration, firstGen);
    tryAcquireSharedGate(gate);
    assert.notEqual(gate.generation, firstGen);
    releaseSharedGate(gate, true);
    assert.equal(gate.failedGeneration, 0);
    // A stray release does not overwrite the recorded settlement.
    tryAcquireSharedGate(gate);
    releaseSharedGate(gate, false);
    const failedGen = gate.failedGeneration;
    releaseSharedGate(gate, true);
    assert.equal(gate.failedGeneration, failedGen);
});

// ── Subject-map mutation gate ────────────────────────────────────────────────

const MAPPING_WRITERS: MappingMutationKind[] = [
    "add",
    "drag-commit",
    "delete",
    "import",
    "export",
];

test("shared gate: acquire is refused while a settle reload is pending", () => {
    // The gap between a previous mount's write settling and the
    // reload refreshing this mount's snapshot: a writer starting
    // here builds on the pre-write snapshot and swallows the
    // landed write. The refusal lives in the primitive, so a
    // call site that forgets its own blocked check (Enter in an
    // input whose button alone was disabled) cannot reopen it.
    const gate = createSharedGate();
    gate.reloadPending = true;
    assert.equal(tryAcquireSharedGate(gate), false);
    assert.equal(gate.busy, false);
    assert.equal(gate.generation, 0);
    for (const kind of MAPPING_WRITERS) {
        assert.equal(tryStartMappingMutation(gate, kind, false), false, kind);
    }
    gate.reloadPending = false;
    assert.equal(tryAcquireSharedGate(gate), true);
    releaseSharedGate(gate);
});

test("mapping gate: every whole-table writer excludes every other", () => {
    // Add/delete/import/drag-commit all persist a whole list built
    // from a snapshot (imports merge backend-side from the table at
    // import start): any pair in flight races last-writer-wins —
    // a delete confirmed during add validation swallows the add,
    // an add during a delete resurrects the entry, and any edit
    // during a seconds-long URL import is overwritten by it.
    for (const first of MAPPING_WRITERS) {
        for (const second of MAPPING_WRITERS) {
            const gate = createSharedGate();
            assert.equal(tryStartMappingMutation(gate, first, false), true, first);
            assert.equal(
                tryStartMappingMutation(gate, second, false),
                false,
                `${second} during ${first}`,
            );
            // Refusing must not disturb the holder; only its
            // settlement frees the gate for the next writer.
            assert.equal(gate.busy, true);
            finishMappingMutation(gate);
            assert.equal(tryStartMappingMutation(gate, second, false), true, second);
            finishMappingMutation(gate);
        }
    }
});

test("mapping gate: mid-drag only the drag's own commit may proceed", () => {
    const gate = createSharedGate();
    for (const kind of ["add", "delete", "import"] as const) {
        // Built from the pre-drag snapshot, each would race the
        // drop's commit; refusing must not acquire the gate either.
        assert.equal(tryStartMappingMutation(gate, kind, true), false, kind);
        assert.equal(gate.busy, false, kind);
    }
    assert.equal(tryStartMappingMutation(gate, "drag-commit", true), true);
    finishMappingMutation(gate);
    // A stray finish does not wedge or corrupt the gate.
    finishMappingMutation(gate);
    assert.equal(tryStartMappingMutation(gate, "add", false), true);
});

// ── Subject-map drag pointer ownership ───────────────────────────────────────

test("mapping drag: only a primary pointer may start, never during a mutation", () => {
    const idle = { activePointerId: null, pointerId: 7, mutationBusy: false };
    assert.equal(canStartMappingDrag({ ...idle, isPrimary: true, button: 0 }), true);
    // Right-click / non-primary touch must not start a reorder.
    assert.equal(canStartMappingDrag({ ...idle, isPrimary: true, button: 2 }), false);
    assert.equal(canStartMappingDrag({ ...idle, isPrimary: false, button: 0 }), false);
    // A mutation write in flight: the drop would commit a stale snapshot.
    assert.equal(
        canStartMappingDrag({ ...idle, isPrimary: true, button: 0, mutationBusy: true }),
        false,
    );
});

test("mapping drag: a second pointer cannot steal a live drag, a zombie can be replaced", () => {
    const live = { activePointerId: 7, isPrimary: true, button: 0, mutationBusy: false };
    // Second touch, or pen while the mouse drags (isPrimary is per
    // pointer type, so this one is primary too): refused.
    assert.equal(canStartMappingDrag({ ...live, pointerId: 8 }), false);
    // Fresh primary press reusing the owner's id proves its
    // pointerup was missed (a pointer cannot go down twice): the
    // zombie is replaced instead of blocking this press.
    assert.equal(canStartMappingDrag({ ...live, pointerId: 7 }), true);
    // …but a secondary-button press on that same mouse is not proof
    // of a missed release and must not cancel the live drag.
    assert.equal(canStartMappingDrag({ ...live, pointerId: 7, button: 2 }), false);
});

test("mapping drag: only the owner's primary release drops", () => {
    assert.equal(
        isMappingDragRelease({ activePointerId: 7, pointerId: 7, button: 0 }),
        true,
    );
    // Another pointer's up must not commit the hovered order.
    assert.equal(
        isMappingDragRelease({ activePointerId: 7, pointerId: 8, button: 0 }),
        false,
    );
    // A mouse shares one pointerId across buttons: releasing a
    // secondary button mid-drag is not a drop.
    assert.equal(
        isMappingDragRelease({ activePointerId: 7, pointerId: 7, button: 2 }),
        false,
    );
    assert.equal(
        isMappingDragRelease({ activePointerId: null, pointerId: 7, button: 0 }),
        false,
    );
    // pointercancel abandons only for the owner; others are ignored
    // (and the owner path cancels rather than committing).
    assert.equal(isMappingDragPointer(7, 7), true);
    assert.equal(isMappingDragPointer(7, 8), false);
    assert.equal(isMappingDragPointer(undefined, 7), false);
});

test("mapping drag: hover move after a missed release cancels the zombie", () => {
    // Owning pointer, primary button held: track (extra buttons ok).
    assert.equal(
        mappingDragMoveAction({ activePointerId: 7, pointerId: 7, buttons: 1 }),
        "track",
    );
    assert.equal(
        mappingDragMoveAction({ activePointerId: 7, pointerId: 7, buttons: 3 }),
        "track",
    );
    // Owning pointer but primary released (outside window / Alt-Tab,
    // pointerup never delivered): cancel without committing, never
    // drag on hover. A still-held secondary button does not keep
    // the drag alive.
    assert.equal(
        mappingDragMoveAction({ activePointerId: 7, pointerId: 7, buttons: 0 }),
        "cancel",
    );
    assert.equal(
        mappingDragMoveAction({ activePointerId: 7, pointerId: 7, buttons: 2 }),
        "cancel",
    );
    // Another pointer's buttonless move must not cancel this drag.
    assert.equal(
        mappingDragMoveAction({ activePointerId: 7, pointerId: 8, buttons: 0 }),
        "ignore",
    );
    assert.equal(
        mappingDragMoveAction({ activePointerId: null, pointerId: 7, buttons: 0 }),
        "ignore",
    );
});

// ── Cross-mount gate + snapshot settle reload ────────────────────────────────
//
// The DOM/React wiring (Settings registering the observer, sections
// disabling writers on `isSharedGateBlocked`) is asserted at source
// level below; these tests drive the extracted wiring helper
// through the mount → unmount → remount sequence a real navigation
// roundtrip produces, with a fake reload standing in for
// loadConfig. No React harness/jsdom exists in the lockfile, so
// this is the closest executable model of the remount.

function deferred() {
    let resolve!: () => void;
    const promise = new Promise<void>((r) => {
        resolve = r;
    });
    return { promise, resolve };
}

const tick = () => new Promise<void>((r) => setTimeout(r, 0));

test("settle reload: previous mount's write reloads before writers re-enable", async () => {
    const registry = createSharedGateRegistry();
    const gate = sharedGateFor(registry, "subject-map");
    const mountA = {};
    const mountB = {};
    // Mount A starts an import, then unmounts (navigation away).
    assert.equal(tryAcquireSharedGate(gate, { owner: mountA }), true);
    // Mount B remounts mid-import and loads the pre-import config:
    // writers are blocked by the held gate…
    const reloadGate = deferred();
    let reloads = 0;
    const observer = observeGateSettleReload(registry, {
        owner: mountB,
        reload: () => {
            reloads += 1;
            return reloadGate.promise;
        },
    });
    assert.equal(isSharedGateBlocked(gate), true);
    // …and stay blocked after the import settles, until the
    // reload that refreshes B's stale snapshot has itself landed.
    // Without this gap B's next whole-table write would build on
    // the pre-import table and swallow the import.
    releaseSharedGate(gate);
    assert.equal(gate.busy, false);
    assert.equal(gate.reloadPending, true);
    assert.equal(isSharedGateBlocked(gate), true);
    assert.equal(reloads, 1);
    reloadGate.resolve();
    await tick();
    assert.equal(gate.reloadPending, false);
    assert.equal(isSharedGateBlocked(gate), false);
    observer.dispose();
});

test("settle reload: the current mount's own write triggers no reload", async () => {
    const registry = createSharedGateRegistry();
    const gate = sharedGateFor(registry, "trakt-credentials");
    const mount = {};
    let reloads = 0;
    const observer = observeGateSettleReload(registry, {
        owner: mount,
        reload: async () => {
            reloads += 1;
        },
    });
    // Own writes refreshed the live snapshot before releasing.
    tryAcquireSharedGate(gate, { owner: mount });
    releaseSharedGate(gate);
    await tick();
    assert.equal(reloads, 0);
    assert.equal(gate.reloadPending, false);
    observer.dispose();
});

test("settle reload: unmount then remount mid-write still reloads on settle", async () => {
    const registry = createSharedGateRegistry();
    const gate = sharedGateFor(registry, "tag:dev.version_prefer");
    const mountA = {};
    tryAcquireSharedGate(gate, { owner: mountA });
    // Mount B observes, unmounts before settlement; mount C is the
    // one alive when the write lands and must get the reload.
    const observerB = observeGateSettleReload(registry, {
        owner: {},
        reload: async () => {
            throw new Error("disposed observer must not reload");
        },
    });
    observerB.dispose();
    let reloads = 0;
    const observerC = observeGateSettleReload(registry, {
        owner: {},
        reload: async () => {
            reloads += 1;
        },
    });
    releaseSharedGate(gate);
    await tick();
    assert.equal(reloads, 1);
    assert.equal(isSharedGateBlocked(gate), false);
    observerC.dispose();
});

test("settle reload: write settling in the render-to-effect gap is not missed", async () => {
    const registry = createSharedGateRegistry();
    const gate = sharedGateFor(registry, "subject-map");
    tryAcquireSharedGate(gate, { owner: {} });
    // First render snapshots the busy generation; the write
    // settles before the effect registers the observer.
    const initialBusyGenerations = new Map([[gate, gate.generation]]);
    releaseSharedGate(gate);
    let reloads = 0;
    const observer = observeGateSettleReload(registry, {
        owner: {},
        reload: async () => {
            reloads += 1;
        },
        initialBusyGenerations,
    });
    assert.equal(gate.reloadPending, true);
    await tick();
    assert.equal(reloads, 1);
    assert.equal(isSharedGateBlocked(gate), false);
    observer.dispose();
});

test("settle reload: failed foreign write reloads and keeps failedGeneration", async () => {
    const registry = createSharedGateRegistry();
    const gate = sharedGateFor(registry, "trakt-credentials");
    tryAcquireSharedGate(gate, { owner: {} });
    const failedGen = gate.generation;
    let reloads = 0;
    const observer = observeGateSettleReload(registry, {
        owner: {},
        reload: async () => {
            reloads += 1;
        },
    });
    // A failed save may still have persisted before erroring, so
    // the snapshot reload is owed; but the reload must not clear
    // the failure record a queued login/switch is invalidated by.
    releaseSharedGate(gate, false);
    await tick();
    assert.equal(reloads, 1);
    assert.equal(gate.failedGeneration, failedGen);
    observer.dispose();
});

test("settle reload: read-only export settlement triggers no reload", async () => {
    const registry = createSharedGateRegistry();
    const gate = sharedGateFor(registry, "subject-map");
    // Export started by a previous mount still blocks writers…
    assert.equal(tryStartMappingMutation(gate, "export", false, { owner: {} }), true);
    assert.equal(tryStartMappingMutation(gate, "add", false), false);
    let reloads = 0;
    const observer = observeGateSettleReload(registry, {
        owner: {},
        reload: async () => {
            reloads += 1;
        },
    });
    finishMappingMutation(gate);
    await tick();
    // …but it changed nothing, so no snapshot reload is owed.
    assert.equal(reloads, 0);
    assert.equal(isSharedGateBlocked(gate), false);
    observer.dispose();
});

test("settle reload: settlements during a reload queue one more pass", async () => {
    const registry = createSharedGateRegistry();
    const subject = sharedGateFor(registry, "subject-map");
    const trakt = sharedGateFor(registry, "trakt-credentials");
    const previous = {};
    tryAcquireSharedGate(subject, { owner: previous });
    tryAcquireSharedGate(trakt, { owner: previous });
    const firstReload = deferred();
    let reloads = 0;
    const observer = observeGateSettleReload(registry, {
        owner: {},
        reload: () => {
            reloads += 1;
            return reloads === 1 ? firstReload.promise : Promise.resolve();
        },
    });
    releaseSharedGate(subject);
    assert.equal(reloads, 1);
    // The running reload may have read the config before this
    // second write landed, so its gate stays pending for a
    // second pass instead of clearing with the first.
    releaseSharedGate(trakt);
    firstReload.resolve();
    await tick();
    assert.equal(reloads, 2);
    assert.equal(isSharedGateBlocked(subject), false);
    assert.equal(isSharedGateBlocked(trakt), false);
    observer.dispose();
});

test("settle reload: a superseded reload keeps pending and re-runs", async () => {
    const registry = createSharedGateRegistry();
    const gate = sharedGateFor(registry, "subject-map");
    tryAcquireSharedGate(gate, { owner: {} });
    // First pass is superseded by a newer loadConfig and applies
    // nothing (resolves false); the newer load has not landed
    // either. Clearing reloadPending here would re-enable
    // writers against the stale snapshot in that gap, so the
    // observer must run another pass and clear only once a pass
    // actually applies.
    const secondPass = deferred();
    let reloads = 0;
    const observer = observeGateSettleReload(registry, {
        owner: {},
        reload: () => {
            reloads += 1;
            return reloads === 1
                ? Promise.resolve(false)
                : secondPass.promise.then(() => true);
        },
    });
    releaseSharedGate(gate);
    await tick();
    assert.equal(reloads, 2);
    assert.equal(gate.reloadPending, true);
    assert.equal(isSharedGateBlocked(gate), true);
    secondPass.resolve();
    await tick();
    assert.equal(gate.reloadPending, false);
    assert.equal(isSharedGateBlocked(gate), false);
    observer.dispose();
});

test("wait-latest load: a superseded caller waits for the newer load to apply", async () => {
    const loader = createWaitLatestLoad();
    const firstRead = deferred();
    const secondRead = deferred();
    const applied: string[] = [];
    // The restore/reset shape: caller A awaits its reload, then
    // releases every gate in `finally`. A section-change load B
    // supersedes A's reload before it applies; A must not
    // resolve — releasing the gates — until B has applied.
    const a = loader.load(async (isCurrent) => {
        await firstRead.promise;
        if (!isCurrent()) return false;
        applied.push("a");
        return true;
    });
    const b = loader.load(async (isCurrent) => {
        await secondRead.promise;
        if (!isCurrent()) return false;
        applied.push("b");
        return true;
    });
    let aResolved = false;
    void a.then(() => {
        aResolved = true;
    });
    firstRead.resolve();
    await tick();
    assert.equal(aResolved, false);
    assert.deepEqual(applied, []);
    secondRead.resolve();
    assert.equal(await a, true);
    assert.equal(await b, true);
    assert.deepEqual(applied, ["b"]);
});

test("wait-latest load: chained supersession waits for the last load", async () => {
    const loader = createWaitLatestLoad();
    const reads = [deferred(), deferred(), deferred()];
    const applied: number[] = [];
    const loads = reads.map((read, i) =>
        loader.load(async (isCurrent) => {
            await read.promise;
            if (!isCurrent()) return false;
            applied.push(i);
            return true;
        }),
    );
    reads[0].resolve();
    reads[1].resolve();
    await tick();
    // Neither superseded caller resolved into the gap.
    assert.deepEqual(applied, []);
    reads[2].resolve();
    assert.deepEqual(await Promise.all(loads), [true, true, true]);
    assert.deepEqual(applied, [2]);
    // A later load with no supersession applies on its own.
    assert.equal(
        await loader.load(async () => {
            applied.push(3);
            return true;
        }),
        true,
    );
    assert.deepEqual(applied, [2, 3]);
});

// ── Gate registry: field identity + restore/reset exclusion ──────────────────

test("registry: same field key finds the same gate across mounts", () => {
    const registry = createSharedGateRegistry();
    const first = sharedGateFor(registry, "tag:dev.version_prefer");
    tryAcquireSharedGate(first, { owner: {} });
    // A remounted row for the same field observes the held gate;
    // a different field's row is independent.
    const remount = sharedGateFor(registry, "tag:dev.version_prefer");
    assert.equal(remount, first);
    assert.equal(tryAcquireSharedGate(remount), false);
    const other = sharedGateFor(registry, "tag:dev.subtitle_priority");
    assert.notEqual(other, first);
    assert.equal(tryAcquireSharedGate(other), true);
});

test("acquire-all: restore excludes every writer, or refuses untouched", () => {
    const registry = createSharedGateRegistry();
    const subject = sharedGateFor(registry, "subject-map");
    const trakt = sharedGateFor(registry, "trakt-credentials");
    const tag = sharedGateFor(registry, "tag:dev.version_prefer");
    const file = sharedGateFor(registry, "config-file");
    // A writer in flight: restore refuses and acquires nothing,
    // so the write settles exactly as if restore never tried.
    tryAcquireSharedGate(subject, { owner: {} });
    // A recorded credential failure a queued login must still be
    // invalidated by: the refusal must not clear it (rolling
    // partial acquisitions back through release would), nor bump
    // any generation or the settle epoch.
    tryAcquireSharedGate(trakt, { owner: {} });
    releaseSharedGate(trakt, false);
    const failedGen = trakt.failedGeneration;
    const generations = [subject, trakt, tag, file].map((g) => g.generation);
    const epoch = sharedGateSettleEpoch();
    assert.equal(tryAcquireAllSharedGates(registry.gates.values(), { owner: {} }), null);
    assert.equal(trakt.busy, false);
    assert.equal(tag.busy, false);
    assert.equal(file.busy, false);
    assert.equal(trakt.failedGeneration, failedGen);
    assert.deepEqual(
        [subject, trakt, tag, file].map((g) => g.generation),
        generations,
    );
    assert.equal(sharedGateSettleEpoch(), epoch);
    releaseSharedGate(subject);
    // Idle: restore holds every gate, so each writer — subject,
    // credential, tag — is refused for the duration.
    const held = tryAcquireAllSharedGates(registry.gates.values(), { owner: {} });
    assert.ok(held);
    for (const gate of [subject, trakt, tag, file]) {
        assert.equal(isSharedGateBlocked(gate), true);
        assert.equal(tryAcquireSharedGate(gate), false);
    }
    releaseAllSharedGates(held);
    for (const gate of [subject, trakt, tag, file]) {
        assert.equal(isSharedGateBlocked(gate), false);
    }
});

test("acquire-all: a settle-reloading gate refuses restore; release keeps queue", () => {
    const registry = createSharedGateRegistry();
    const trakt = sharedGateFor(registry, "trakt-credentials");
    // Previous mount's credential write failed; its settle reload
    // is pending and a login is queued behind the failure record.
    tryAcquireSharedGate(trakt, { owner: {} });
    const failedGen = trakt.generation;
    const observer = observeGateSettleReload(registry, {
        owner: {},
        reload: () => new Promise<void>(() => {}),
    });
    releaseSharedGate(trakt, false);
    assert.equal(trakt.reloadPending, true);
    assert.equal(tryAcquireAllSharedGates(registry.gates.values()), null);
    observer.dispose();
    // Restore releasing the credential gate counts as success for
    // queue purposes: a login queued during restore drains
    // against the restored credentials instead of dropping.
    trakt.reloadPending = false;
    const held = tryAcquireAllSharedGates(registry.gates.values(), { owner: {} });
    assert.ok(held);
    releaseAllSharedGates(held);
    assert.equal(trakt.failedGeneration, 0);
    assert.notEqual(trakt.failedGeneration, failedGen);
});

test("registry-idle acquire: backup/delete refuse a pre-patch writer, untouched", () => {
    const registry = createSharedGateRegistry();
    const subject = sharedGateFor(registry, "subject-map");
    const trakt = sharedGateFor(registry, "trakt-credentials");
    const file = sharedGateFor(registry, "config-file");
    // A recorded credential failure a queued login must still be
    // invalidated by.
    tryAcquireSharedGate(trakt, { owner: {} });
    releaseSharedGate(trakt, false);
    const failedGen = trakt.failedGeneration;
    // A gated writer in its pre-patch phase (import fetching,
    // switch in flight) holds only its field gate: backup/delete
    // must refuse rather than insert ahead of its patch.
    tryAcquireSharedGate(subject, { owner: {} });
    const generations = [subject, trakt, file].map((g) => g.generation);
    const epoch = sharedGateSettleEpoch();
    assert.equal(
        tryAcquireGateIfRegistryIdle(registry, file, {
            owner: {},
            reloadOnSettle: false,
        }),
        false,
    );
    assert.equal(file.busy, false);
    assert.equal(trakt.failedGeneration, failedGen);
    assert.deepEqual(
        [subject, trakt, file].map((g) => g.generation),
        generations,
    );
    assert.equal(sharedGateSettleEpoch(), epoch);
    releaseSharedGate(subject);
    // A settle-reloading field gate refuses too, as does a scalar
    // patch shared-holding the config-file gate.
    subject.reloadPending = true;
    assert.equal(tryAcquireGateIfRegistryIdle(registry, file), false);
    subject.reloadPending = false;
    const mount = {};
    tryAcquireSharedHold(file, { owner: mount });
    assert.equal(tryAcquireGateIfRegistryIdle(registry, file), false);
    releaseSharedHold(file, { owner: mount });
    // Idle: the config-file gate is held exclusively — scalar
    // patches refuse for the duration — while field gates keep
    // their generations and failure record (their writers check
    // the config-file gate before acquiring their own).
    assert.equal(
        tryAcquireGateIfRegistryIdle(registry, file, {
            owner: {},
            reloadOnSettle: false,
        }),
        true,
    );
    assert.equal(file.busy, true);
    assert.equal(file.reloadOnSettle, false);
    assert.equal(tryAcquireSharedHold(file, { owner: {} }), false);
    assert.equal(trakt.failedGeneration, failedGen);
    releaseSharedGate(file);
    assert.equal(trakt.failedGeneration, failedGen);
});

// ── SelectMenu inert ancestor ────────────────────────────────────────────────

test("select inert: trigger inside an inert subtree is detected", () => {
    // Fake DOM shim: only `closest` is exercised.
    const inertTrigger = {
        closest: (selector: string) => (selector === "[inert]" ? {} : null),
    };
    const liveTrigger = { closest: () => null };
    assert.equal(hasInertAncestor(inertTrigger), true);
    assert.equal(hasInertAncestor(liveTrigger), false);
    assert.equal(hasInertAncestor(null), false);
    assert.equal(hasInertAncestor(undefined), false);
});

// ── Scalar shared holds vs whole-file actions ────────────────────────────────

test("shared hold: scalar patches co-run, exclusive and acquire-all refuse", () => {
    const registry = createSharedGateRegistry();
    const file = sharedGateFor(registry, "config-file");
    const tag = sharedGateFor(registry, "tag:dev.version_prefer");
    const mount = {};
    // Two concurrent scalar patches (and a gated writer patching
    // through update() while holding its field gate) never
    // exclude each other.
    assert.equal(tryAcquireSharedHold(file, { owner: mount }), true);
    assert.equal(tryAcquireSharedHold(file, { owner: mount }), true);
    assert.equal(tryAcquireSharedGate(tag, { owner: mount }), true);
    assert.equal(tryAcquireSharedHold(file, { owner: mount }), true);
    releaseSharedHold(file, { owner: mount });
    releaseSharedGate(tag);
    // Writers are not blocked by shared holds…
    assert.equal(isSharedGateBlocked(file), false);
    // …but the gate is occupied: a restore/reset/backup/delete
    // taking it exclusively, or acquire-all, must refuse while a
    // patch is in flight instead of letting it land after (and
    // overwrite fields of) the whole-file action.
    assert.equal(isSharedGateOccupied(file), true);
    assert.equal(tryAcquireSharedGate(file, { owner: {} }), false);
    const generations = [file, tag].map((g) => g.generation);
    const epoch = sharedGateSettleEpoch();
    assert.equal(tryAcquireAllSharedGates(registry.gates.values(), { owner: {} }), null);
    // The refusal is untouched: no generation or epoch movement.
    assert.deepEqual(
        [file, tag].map((g) => g.generation),
        generations,
    );
    assert.equal(sharedGateSettleEpoch(), epoch);
    releaseSharedHold(file, { owner: mount });
    releaseSharedHold(file, { owner: mount });
    assert.equal(isSharedGateOccupied(file), false);
    const held = tryAcquireAllSharedGates(registry.gates.values(), { owner: {} });
    assert.ok(held);
    // And the reverse direction: a patch starting during the
    // whole-file action refuses instead of patching the file
    // being replaced.
    assert.equal(tryAcquireSharedHold(file, { owner: mount }), false);
    releaseAllSharedGates(held);
    // A settle-reloading snapshot refuses patches too.
    file.reloadPending = true;
    assert.equal(tryAcquireSharedHold(file, { owner: mount }), false);
    // …except a gated writer already holding its field gate when
    // a previous mount's scalar patch settled: its whole-table
    // value does not build on the reloading field, and the
    // settle epoch makes the reload re-read past its patch, so
    // it proceeds instead of failing a safe write.
    assert.equal(
        tryAcquireSharedHold(file, { owner: mount, allowReloadPending: true }),
        true,
    );
    releaseSharedHold(file, { owner: mount });
    file.reloadPending = false;
    // The exception never overrides an exclusive hold: a
    // restore/reset replacing the file still refuses the patch.
    assert.equal(tryAcquireSharedGate(file, { owner: {} }), true);
    assert.equal(
        tryAcquireSharedHold(file, { owner: mount, allowReloadPending: true }),
        false,
    );
    releaseSharedGate(file);
});

test("shared hold: settlement advances the epoch, stray releases move nothing", () => {
    const gate = createSharedGate();
    const mount = {};
    const before = sharedGateSettleEpoch();
    releaseSharedHold(gate, { owner: mount }); // stray: nothing held
    assert.equal(sharedGateSettleEpoch(), before);
    tryAcquireSharedHold(gate, { owner: mount });
    assert.equal(sharedGateSettleEpoch(), before);
    // An owner-mismatched release must not drop another mount's
    // hold or fake a settlement a load would re-read past.
    releaseSharedHold(gate, { owner: {} });
    assert.equal(gate.sharedHolders, 1);
    assert.equal(sharedGateSettleEpoch(), before);
    releaseSharedHold(gate, { owner: mount });
    assert.equal(gate.sharedHolders, 0);
    // The epoch move is what makes a loadConfig that read before
    // the patch landed re-read instead of overwriting the
    // patch's snapshot update.
    assert.equal(sharedGateSettleEpoch(), before + 1);
});

test("settle reload: previous mount's scalar patch reloads, own does not", async () => {
    const registry = createSharedGateRegistry();
    const file = sharedGateFor(registry, "config-file");
    const previous = {};
    const mount = {};
    tryAcquireSharedHold(file, { owner: previous });
    const reloadGate = deferred();
    let reloads = 0;
    const observer = observeGateSettleReload(registry, {
        owner: mount,
        reload: () => {
            reloads += 1;
            return reloadGate.promise;
        },
    });
    // The previous mount's patch settles against a snapshot this
    // mount loaded before it landed: writers block through the
    // reload exactly as for an exclusive write.
    releaseSharedHold(file, { owner: previous });
    assert.equal(reloads, 1);
    assert.equal(file.reloadPending, true);
    assert.equal(isSharedGateBlocked(file), true);
    reloadGate.resolve();
    await tick();
    assert.equal(isSharedGateBlocked(file), false);
    // This mount's own patch refreshed the live snapshot before
    // releasing, so it triggers nothing.
    tryAcquireSharedHold(file, { owner: mount });
    releaseSharedHold(file, { owner: mount });
    await tick();
    assert.equal(reloads, 1);
    observer.dispose();
});

test("settle reload: scalar patch settling in the render-to-effect gap", async () => {
    const registry = createSharedGateRegistry();
    const file = sharedGateFor(registry, "config-file");
    const previous = {};
    tryAcquireSharedHold(file, { owner: previous });
    // First render snapshots the shared hold; it settles before
    // the effect registers the observer.
    const initialSharedHolds = new Map([
        [file, { holders: file.sharedHolders, generation: file.sharedGeneration }],
    ]);
    releaseSharedHold(file, { owner: previous });
    let reloads = 0;
    const observer = observeGateSettleReload(registry, {
        owner: {},
        reload: async () => {
            reloads += 1;
        },
        initialSharedHolds,
    });
    assert.equal(file.reloadPending, true);
    await tick();
    assert.equal(reloads, 1);
    assert.equal(isSharedGateBlocked(file), false);
    observer.dispose();
    // Turnover in the gap (one settled, another started, count
    // intact) is caught by the generation moving.
    tryAcquireSharedHold(file, { owner: previous });
    const snapshot = new Map([
        [file, { holders: file.sharedHolders, generation: file.sharedGeneration }],
    ]);
    releaseSharedHold(file, { owner: previous });
    tryAcquireSharedHold(file, { owner: previous });
    let reloads2 = 0;
    const observer2 = observeGateSettleReload(registry, {
        owner: {},
        reload: async () => {
            reloads2 += 1;
        },
        initialSharedHolds: snapshot,
    });
    await tick();
    assert.equal(reloads2, 1);
    observer2.dispose();
    releaseSharedHold(file, { owner: previous });
});

// ── HostScope saved custom hosts across remount ──────────────────────────────

test("saved custom: switch-back target survives remount while scope is all", () => {
    const store = createSavedCustomHostStore();
    // Custom list persisted; switching to all commits "." and
    // remembers the list against it.
    assert.equal(
        resolveSavedCustom(store, "bangumi.enable_host", "a.com, b.com"),
        "a.com, b.com",
    );
    rememberSavedCustom(store, "bangumi.enable_host", "a.com, b.com", ".");
    // Navigation away and back: a fresh component resolves
    // against the persisted "." and recovers the list instead
    // of offering an empty editor with the domains gone.
    assert.equal(resolveSavedCustom(store, "bangumi.enable_host", "."), "a.com, b.com");
    // The other scope's target is independent.
    assert.equal(resolveSavedCustom(store, "trakt.enable_host", "."), "");
});

test("saved custom: external config change never resurrects a stale list", () => {
    const store = createSavedCustomHostStore();
    rememberSavedCustom(store, "bangumi.enable_host", "a.com", ".");
    // Hand edit / reload lands a different custom list: the
    // remembered list is re-derived from the persisted value.
    assert.equal(resolveSavedCustom(store, "bangumi.enable_host", "c.com"), "c.com");
    // External change to a mixed wildcard list keeps only its
    // custom part as the target.
    assert.equal(resolveSavedCustom(store, "bangumi.enable_host", "d.com, ."), "d.com");
    // External change to empty: no resurrection of d.com.
    assert.equal(resolveSavedCustom(store, "bangumi.enable_host", ""), "");
    // A restore/reset settling clears outright — it can land on
    // the identical "." the raw check cannot tell apart.
    rememberSavedCustom(store, "bangumi.enable_host", "a.com", ".");
    forgetSavedCustom(store, "bangumi.enable_host");
    assert.equal(resolveSavedCustom(store, "bangumi.enable_host", "."), "");
    rememberSavedCustom(store, "bangumi.enable_host", "a.com", ".");
    clearSavedCustomHosts(store);
    assert.equal(resolveSavedCustom(store, "bangumi.enable_host", "."), "");
});

test("saved custom: pending commit survives remount resolving pre-commit raw", () => {
    const store = createSavedCustomHostStore();
    // Switch to all: the commit remembers the list against "."
    // before its write lands, marked pending.
    assert.equal(
        resolveSavedCustom(store, "bangumi.enable_host", "a.com, b.com"),
        "a.com, b.com",
    );
    rememberSavedCustom(store, "bangumi.enable_host", "a.com, b.com", ".", true);
    // Navigation roundtrip while the patch is still in flight:
    // the remount resolves against the persisted pre-commit raw
    // value. Re-deriving here would overwrite the entry with the
    // pre-commit list keyed to itself, and the commit landing
    // "." afterwards would leave switch-back with nothing.
    assert.equal(
        resolveSavedCustom(store, "bangumi.enable_host", "a.com, b.com"),
        "a.com, b.com",
    );
    assert.deepEqual(store.entries.get("bangumi.enable_host"), {
        custom: "a.com, b.com",
        raw: ".",
        pending: true,
    });
    // Settlement confirms the entry; raw checking resumes, so a
    // later external change re-derives instead of resurrecting.
    rememberSavedCustom(store, "bangumi.enable_host", "a.com, b.com", ".");
    assert.equal(resolveSavedCustom(store, "bangumi.enable_host", "."), "a.com, b.com");
    assert.equal(resolveSavedCustom(store, "bangumi.enable_host", "c.com"), "c.com");
    // A failed commit restores the prior entry unmarked: the
    // persisted value never changed, and resolving against it
    // returns the pre-commit target, not the failed one.
    rememberSavedCustom(
        store,
        "bangumi.enable_host",
        "c.com, d.com",
        "c.com, d.com",
        true,
    );
    assert.equal(
        resolveSavedCustom(store, "bangumi.enable_host", "c.com"),
        "c.com, d.com",
    );
    rememberSavedCustom(store, "bangumi.enable_host", "c.com", "c.com");
    assert.equal(resolveSavedCustom(store, "bangumi.enable_host", "c.com"), "c.com");
});

// ── Curtain drag teardown ────────────────────────────────────────────────────

test("curtain teardown: settles to the latest open state, not drag-start", () => {
    // Drag started open, state flipped closed under it: the
    // passive cleanup must settle closed, matching the layout
    // settle it runs after — settling open would stick the
    // curtain raised over a closed, inert timeline.
    assert.equal(curtainDragTeardownTarget({ moved: true, latestOpen: false }), 0);
    assert.equal(curtainDragTeardownTarget({ moved: true, latestOpen: true }), 1);
    // An unmoved press has nothing to settle either way.
    assert.equal(curtainDragTeardownTarget({ moved: false, latestOpen: false }), null);
    assert.equal(curtainDragTeardownTarget({ moved: false, latestOpen: true }), null);
});

// ── Tag drag hit-test scoping ────────────────────────────────────────────────

test("tag hit-test: only the owning list's index counts", () => {
    assert.equal(scopedTagIndex({ index: "2", owned: true }), 2);
    assert.equal(scopedTagIndex({ index: "0", owned: true }), 0);
    // Dragging over an adjacent row: its index is foreign and
    // must not reorder this list by that position.
    assert.equal(scopedTagIndex({ index: "2", owned: false }), null);
    assert.equal(scopedTagIndex(null), null);
    assert.equal(scopedTagIndex({ index: undefined, owned: true }), null);
    assert.equal(scopedTagIndex({ index: "-1", owned: true }), null);
    assert.equal(scopedTagIndex({ index: "1.5", owned: true }), null);
});

// ── IME composition guard ────────────────────────────────────────────────────

test("ime: composing Enter/Escape are recognised in every event shape", () => {
    // Native KeyboardEvent (document-level handlers).
    assert.equal(isImeComposing({ isComposing: true }), true);
    // React synthetic event (field handlers).
    assert.equal(isImeComposing({ nativeEvent: { isComposing: true } }), true);
    // Legacy IME-processing keyCode, either shape.
    assert.equal(isImeComposing({ keyCode: 229 }), true);
    assert.equal(isImeComposing({ nativeEvent: { keyCode: 229 } }), true);
    // A plain Enter/Escape after composition ends is a real
    // submit/cancel and must go through.
    assert.equal(isImeComposing({ isComposing: false, keyCode: 13 }), false);
    assert.equal(
        isImeComposing({ nativeEvent: { isComposing: false, keyCode: 27 } }),
        false,
    );
    assert.equal(isImeComposing({}), false);
});

// ── Source wiring (mutation-discriminating) ──────────────────────────────────
//
// The helpers above only help if Settings/SelectMenu actually call
// them; these assertions fail if the wiring is removed or a call
// site loses its stable gate key, which is exactly how the
// cross-mount races would silently return.

test("wiring: Settings registers settle reload and gates restore/reset/export", () => {
    const settings = readSettingsSource();
    assert.match(settings, /observeGateSettleReload\(configGateRegistry/);
    // loadConfig re-reads when a gated write settled during its
    // read instead of applying the possibly pre-write snapshot.
    assert.match(settings, /settleEpoch !== sharedGateSettleEpoch\(\)/);
    assert.match(settings, /initialBusyGenerations/);
    // Restore, reset, and restart acquire the whole registry and
    // refuse with feedback instead of racing a writer.
    assert.equal(
        settings.match(/tryAcquireAllSharedGates\(configGateRegistry/g)?.length,
        3,
    );
    // Backup, delete, and launching the config editor (which
    // seeds a missing file) take the config-file gate
    // exclusively only while the whole registry is idle, so a
    // gated writer in its pre-patch phase refuses them at the
    // handler (the confirm modal outlives the rendered
    // disabled state); backup/delete settlement is read-only:
    // no reload owed, no credential failure record cleared. The
    // other two reloadOnSettle:false acquisitions are the custom
    // icon pick/reset gate (outside the config surface).
    assert.equal(
        settings.match(
            /tryAcquireGateIfRegistryIdle\(configGateRegistry, configFileGate/g,
        )?.length,
        3,
    );
    assert.equal(settings.match(/reloadOnSettle: false/g)?.length, 4);
    // A HostScope commit remembers its switch-back target as
    // pending until settlement, so a remount resolving against
    // the pre-commit persisted value cannot re-derive over it;
    // the resolve effect re-runs on gate settlement so a failed
    // commit's restored entry corrects the remount's ref.
    assert.match(settings, /customTarget,\s*nextRaw,\s*true,\s*\)/);
    assert.match(settings, /\[gateKey, rawHost, savedCustomRef, tagMutationBusy\]/);
    // update() lets a gated writer's patch for its own field
    // through a previous mount's scalar settle reload instead
    // of failing it; plain scalar patches still refuse.
    assert.match(settings, /allowReloadPending: gatedWriterPatch/);
    // Restore/reset clear remembered HostScope switch-back
    // targets: the file they were keyed to was replaced.
    assert.equal(
        settings.match(/clearSavedCustomHosts\(savedCustomHostStore\)/g)?.length,
        2,
    );
    // The switch-back store is module-level (survives navigation)
    // and resolved/remembered through the pure helpers.
    assert.match(
        settings,
        /const savedCustomHostStore = createSavedCustomHostStore\(\);/,
    );
    assert.match(settings, /resolveSavedCustom\(/);
    assert.match(settings, /rememberSavedCustom\(/);
    // Tag drag hit-tests are scoped to the owning list.
    assert.match(settings, /tagIndexAtPoint\(e\.clientX, e\.clientY, listRef\.current\)/);
    // Every Settings keydown handler guards IME composition:
    // no Enter/Escape handler may submit/cancel mid-composition.
    assert.equal(
        settings.match(/isImeComposing\(e\)/g)?.length,
        settings.match(/onKeyDown=\{\(e\) => \{/g)?.length,
    );
    assert.match(settings, /cfg_write_in_progress/);
    // Export takes the subject-map gate; no component-local
    // export busy state remains to die with a mount.
    assert.match(settings, /tryStartMutation\("export"\)/);
    assert.doesNotMatch(settings, /exportBusy/);
    // Every tag/host row carries a stable field gate key: four
    // TagListRows, two HostScopeRows, plus HostScopeRow forwarding
    // its key to its TagListRow.
    assert.equal(settings.match(/gateKey=/g)?.length, 7);
    for (const key of [
        "dev.version_prefer",
        "dev.subtitle_priority",
        "dev.sub_extract_priority",
        "dev.redirect_check_host",
        "bangumi.enable_host",
        "trakt.enable_host",
    ]) {
        assert.ok(settings.includes(`gateKey="${key}"`), key);
    }
    // No component-local tag gate mirror remains.
    assert.doesNotMatch(settings, /onMutationBusyChange/);
    // Scalar update() shared-holds the config-file gate from
    // queue time until the patch settles — acquired before the
    // write joins the per-field chain (refusing while a
    // restore/reset holds or settle-reloads it, and never
    // refusing a queued write against the settle reload its
    // own predecessor triggers) and released in finally after
    // the snapshot update, so a restore starting mid-patch
    // refuses instead of being overwritten by the patch
    // landing after it.
    const writeFn = settings.indexOf("const writeScalarField = useCallback(");
    const updateFn = settings.indexOf("const update = useCallback(");
    assert.ok(writeFn >= 0 && updateFn > writeFn);
    const firstPatch = settings.indexOf("await patch(sec, key, value)", writeFn);
    const scalarRelease = settings.indexOf("releaseSharedHold(configFileGate", writeFn);
    assert.ok(firstPatch > writeFn && scalarRelease > firstPatch);
    const scalarGuard = settings.indexOf("tryAcquireSharedHold(configFileGate", updateFn);
    const queued = settings.indexOf("scalarWriteQueue.run(field", updateFn);
    assert.ok(scalarGuard > updateFn && queued > scalarGuard);
    // The chain is module-level (cross-mount) and keyed by
    // field; the autostart toggle rides it under its own key.
    assert.match(settings, /const scalarWriteQueue = createKeyedSerialQueue\(\);/);
    assert.match(settings, /scalarWriteQueue\.run\("autostart"/);
    // A failed own write reloads authoritatively before its
    // caller can release the gate: awaited, never fire-and-forget.
    assert.match(settings, /await loadConfig\(\);\s*return false;/);
    assert.doesNotMatch(settings, /void loadConfig\(\);/);
    // loadConfig runs through the wait-latest loader: a load
    // superseded before applying hands its wait to the newer
    // load, so every `await loadConfig()` (update failure,
    // restore/reset, Trakt resync) resolves only after an
    // applied snapshot — no gate releases into the gap.
    assert.match(settings, /configLoader\.load\(async \(isCurrent\) => \{/);
    assert.match(settings, /if \(!isCurrent\(\)\) return false;/);
    assert.doesNotMatch(settings, /loadSeq/);
    // Drag commit acquires before saving: a refused acquire
    // abandons the drop unwritten instead of landing ungated.
    const dragAcquire = settings.indexOf('tryStartMutation("drag-commit")');
    const dragSave = settings.indexOf("save(nextGroups)", dragAcquire);
    assert.ok(dragAcquire >= 0 && dragSave > dragAcquire);
    assert.doesNotMatch(settings, /written = save\(/);
});

test("wiring: Trakt queue drain waits out the config-file gate", () => {
    const settings = readSettingsSource();
    const traktStart = settings.indexOf("function TraktSection(");
    assert.ok(traktStart >= 0);
    const trakt = settings.slice(traktStart);
    // Premise: login queues while the config-file gate alone is
    // blocked (backup/delete hold only it; switch queues through
    // tryAcquireCredentialGate refusing on the same gate), so the
    // drain must wait that gate too — otherwise it pops the head,
    // startLogin/switchToBuiltin re-enqueues it, and the queue
    // spins pop/requeue every macrotask until the gate releases.
    assert.match(
        trakt,
        /isSharedGateBlocked\(configFileGate\)\s*\) \{\s*enqueuePendingAction\("login"\);/,
    );
    assert.match(trakt, /const configFileBusy = useSharedGateBusy\(configFileGate\);/);
    const drainStart = trakt.indexOf(
        "Actions clicked while a client_id/client_secret save",
    );
    const drainEnd = trakt.indexOf("const testAuth", drainStart);
    assert.ok(drainStart >= 0 && drainEnd > drainStart);
    const drain = trakt.slice(drainStart, drainEnd);
    // The wait guards execution only: failed-generation
    // invalidation (credential gate only) still runs first, so a
    // doomed queue drops immediately instead of waiting out an
    // unrelated config-file hold.
    const invalidated = drain.indexOf("failedGeneration");
    const waits = drain.indexOf("configFileBusy");
    assert.ok(invalidated >= 0 && waits > invalidated);
    assert.match(
        drain,
        /if \(awaiting \|\| starting \|\| configFileBusy \|\| authBusy\) return;/,
    );
    // The macrotask rechecks both gates before popping: a hold
    // taken after the effect ran leaves the queue intact instead
    // of one pop/requeue churn, and its release re-runs the
    // effect through the configFileBusy dependency.
    assert.match(
        drain,
        /isSharedGateBlocked\(traktCredentialGate\) \|\|\s*isSharedGateBlocked\(configFileGate\) \|\|\s*isSharedGateBlocked\(traktAuthGate\)/,
    );
    const recheck = drain.indexOf("isSharedGateBlocked(configFileGate)");
    const pop = drain.indexOf("replacePendingQueue(currentRest)");
    assert.ok(recheck >= 0 && pop > recheck);
    assert.match(drain, /credentialBusy,\s*configFileBusy,\s*authBusy,/);
});

test("wiring: SelectMenu closes on inert before handling any key", () => {
    const selectMenu = readFileSync(
        new URL("./components/SelectMenu.tsx", import.meta.url),
        "utf8",
    );
    const handler = selectMenu.indexOf("const onKeyDown");
    assert.ok(handler >= 0);
    const inertGuard = selectMenu.indexOf(
        "hasInertAncestor(triggerRef.current)",
        handler,
    );
    const firstPreventDefault = selectMenu.indexOf("e.preventDefault()", handler);
    assert.ok(inertGuard > handler, "inert guard present in keydown handler");
    assert.ok(
        inertGuard < firstPreventDefault,
        "inert guard runs before any preventDefault/onChange path",
    );
    assert.match(selectMenu, /addEventListener\("focusin"/);
    // IME composition keys never pick/close/move the menu.
    assert.match(selectMenu, /isImeComposing\(e\)/);
});

test("wiring: curtain teardown and modal trap respect latest state and IME", () => {
    const overview = readFileSync(
        new URL("./pages/Overview.tsx", import.meta.url),
        "utf8",
    );
    // Drag teardown settles to the layout-updated latest open
    // state, never the drag effect's closure value.
    assert.match(overview, /isOpenRef\.current = isOpen/);
    assert.match(overview, /latestOpen: isOpenRef\.current/);
    assert.doesNotMatch(overview, /settleCurtain\(isOpen \? 1 : 0/);
    const trap = readFileSync(
        new URL("./hooks/useModalFocusTrap.ts", import.meta.url),
        "utf8",
    );
    // Escape during IME composition cancels the composition,
    // not the modal.
    const trapHandler = trap.indexOf("function onTrapKeyDown");
    const imeGuard = trap.indexOf("isImeComposing(e)", trapHandler);
    const escapeBranch = trap.indexOf('e.key === "Escape"', trapHandler);
    assert.ok(imeGuard > trapHandler && imeGuard < escapeBranch);
});

test("settle epoch: only a real settlement moves it", () => {
    const gate = createSharedGate();
    const before = sharedGateSettleEpoch();
    releaseSharedGate(gate); // stray: nothing settled
    assert.equal(sharedGateSettleEpoch(), before);
    tryAcquireSharedGate(gate);
    assert.equal(sharedGateSettleEpoch(), before);
    releaseSharedGate(gate);
    assert.equal(sharedGateSettleEpoch(), before + 1);
});

test("latest-request guard: only the newest response applies", () => {
    const guard = createLatestRequestGuard();
    const first = guard.next();
    const second = guard.next();
    assert.equal(guard.isCurrent(first), false);
    assert.equal(guard.isCurrent(second), true);
    guard.invalidate();
    assert.equal(guard.isCurrent(second), false);
    const third = guard.next();
    assert.equal(guard.isCurrent(third), true);
});

test("mapping entry: @ in group name round-trips escaped", () => {
    const stored = fmtMappingEntry("a@b%c", "tmdb:1|type:tv -> bgm:2");
    assert.equal(stored, "@a%40b%25c@tmdb:1|type:tv -> bgm:2");
    assert.deepEqual(parseMappingEntry(stored), {
        group: "a@b%c",
        mapping: "tmdb:1|type:tv -> bgm:2",
    });
    // Literal %40 in the name is not collapsed into @.
    assert.equal(parseMappingEntry(fmtMappingEntry("x%40y", "m")).group, "x%40y");
    assert.deepEqual(parseMappingEntry("tmdb:1|type:tv -> bgm:2"), {
        group: "#",
        mapping: "tmdb:1|type:tv -> bgm:2",
    });
    assert.equal(fmtMappingEntry("#", "m"), "m");
    // Identity resolution for delete/drag targets.
    assert.equal(mappingEntryIndex(["a", "b"], "b"), 1);
    assert.equal(mappingEntryIndex(["a"], "gone"), -1);
});

test("wiring: SelectMenu mouse channel closes on inert without picking", () => {
    const selectMenu = readFileSync(
        new URL("./components/SelectMenu.tsx", import.meta.url),
        "utf8",
    );
    // Option click: inert guard before onChange.
    const optionClick = selectMenu.indexOf(
        "onClick={(e) => {",
        selectMenu.indexOf("select-option"),
    );
    assert.ok(optionClick >= 0);
    const guard = selectMenu.indexOf("hasInertAncestor(triggerRef.current)", optionClick);
    const pick = selectMenu.indexOf("onChange(opt.value)", optionClick);
    assert.ok(guard > optionClick && guard < pick);
    // Document pointerdown closes instead of treating the
    // portal list as inside while inerted.
    const pointerDown = selectMenu.indexOf("const onPointerDown");
    const pointerGuard = selectMenu.indexOf(
        "hasInertAncestor(triggerRef.current)",
        pointerDown,
    );
    const insideCheck = selectMenu.indexOf("listRef.current?.contains", pointerDown);
    assert.ok(pointerGuard > pointerDown && pointerGuard < insideCheck);
});

test("wiring: auth flows hold registered gates; drain rechecks local guards", () => {
    const settings = readSettingsSource();
    const configGates = readFileSync(
        new URL("./pages/configGates.ts", import.meta.url),
        "utf8",
    );
    assert.match(configGates, /sharedGateFor\(configGateRegistry, "bangumi-auth"\)/);
    assert.match(configGates, /sharedGateFor\(configGateRegistry, "trakt-auth"\)/);
    // Terminal events release the Trakt auth gate at module
    // level, even with the section unmounted.
    assert.match(settings, /listen<TraktDeviceAuthStatus>\("trakt-device-auth-status"/);
    // Only the tracked flow's own terminal event releases, by
    // generation; a superseded flow's late event cannot free a
    // later flow, and a starting flow releases only at its own
    // settlement (cancel marks it superseded, never releases).
    assert.match(
        settings,
        /releaseSharedGateIfGeneration\(traktAuthGate, flow\.generation/,
    );
    assert.match(settings, /flow\.superseded = true/);
    assert.match(settings, /if \(flow && flow\.phase === "awaiting"\)/);
    // Status-read recovery releases a flow whose terminal
    // event was lost, outside the expiry save window.
    assert.match(settings, /Status-read recovery/);
    assert.match(settings, /flowAtRead\.expiresAtMs \+ 60_000/);
    // Credential writers never displace a connection test, and
    // a manual action supersedes the queued opposite action.
    assert.match(settings, /traktAuthFlow\?\.phase === "testing"/);
    assert.match(settings, /dropQueuedOpposite\("login"\)/);
    assert.match(settings, /dropQueuedOpposite\("switch"\)/);
    // Bangumi refresh writes nothing after its invoke; the
    // token field is disabled while verify/test runs.
    assert.match(settings, /disabled=\{busy \|\| testing\}/);
    // Paste-then-test: credential commits are tracked and
    // test/refresh await them before probing, so the verdict
    // describes the just-pasted token (and completeness sees
    // the just-filled username); the auth gate additionally
    // refuses behind any scalar patch shared-holding the
    // config file, covering a previous mount's commit this
    // mount cannot await. The username field is disabled
    // while verify/test runs, like the token field.
    assert.match(settings, /pendingCredentialCommitsRef/);
    assert.match(settings, /isSharedGateOccupied\(configFileGate\)/);
    assert.match(settings, /disabled=\{auth\.busy \|\| auth\.testing\}/);
    const awaitCommits = settings.indexOf("afterCredentialCommits().then");
    const probe = settings.indexOf("auth.doTest(completeNow)");
    assert.ok(awaitCommits >= 0 && probe > awaitCommits);
    // A pending snapshot naming a superseded flow must not be
    // adopted over the live flow's epoch (its terminal event
    // would then be ignored and the gate wedged); adoption
    // and the waiting UI require an unknown or matching epoch.
    assert.match(
        settings,
        /flowAtRead\.epoch === null \|\|\s*pending\?\.epoch === flowAtRead\.epoch/,
    );
    assert.match(settings, /if \(pending && pendingIsLiveFlow && flowStillLive\)/);
    // Remount during `starting`: the settlement closure belongs
    // to the dead mount, so promotion/release notify the live
    // mount to re-read, and a pre-settlement read landing after
    // the release must not revive the waiting UI (flowStillLive
    // identity + phase check at adopt time).
    assert.match(
        settings,
        /traktAuthFlow === flowAtRead &&\s*flowAtRead\.phase !== "testing"/,
    );
    assert.match(
        settings,
        /subscribeTraktAuthSettlement\(\(\) => void refreshAccount\(\)\)/,
    );
    assert.match(settings, /if \(wasTracked\) notifyTraktAuthSettlement\(\);/);
    const startLoginFn = settings.indexOf("const startLogin = useCallback(");
    const promote = settings.indexOf("setAwaiting(true)", startLoginFn);
    const notify = settings.indexOf("notifyTraktAuthSettlement()", promote);
    assert.ok(startLoginFn >= 0 && promote > startLoginFn && notify > promote);
    assert.match(settings, /tryAcquireSharedGate\(traktAuthGate/);
    // Drain timer rechecks the synchronous local-guard mirror
    // before popping, so a manual login starting after the
    // effect ran cannot swallow the queued head.
    const drainStart = settings.indexOf("const [head] = pendingQueue;");
    const guardCheck = settings.indexOf("drainGuardRef.current", drainStart);
    const pop = settings.indexOf("replacePendingQueue(currentRest)", drainStart);
    assert.ok(drainStart >= 0 && guardCheck > drainStart && pop > guardCheck);
    // Cached username alone never proves connection.
    assert.doesNotMatch(settings, /trakt_token_present === true \|\| cachedUsername/);
});

// ── Keyed serial queue (same-field scalar writes) ─────────────────────────────

test("keyed serial queue: same key runs in submission order, idle key starts sync", async () => {
    const queue = createKeyedSerialQueue();
    const order: string[] = [];
    const firstGate = deferred();
    // The rapid double-toggle shape: write 2 is submitted while
    // write 1 is still in flight and must not start — let alone
    // finish — before write 1 settles.
    const first = queue.run("gui.check_update", async () => {
        order.push("first:start");
        await firstGate.promise;
        order.push("first:end");
        return true;
    });
    // Idle-key submission starts synchronously, preserving the
    // caller's same-tick acquisitions.
    assert.deepEqual(order, ["first:start"]);
    const second = queue.run("gui.check_update", async () => {
        order.push("second:start");
        return false;
    });
    // A different field co-runs instead of queueing behind.
    const other = queue.run("gui.silent_start", async () => {
        order.push("other:start");
        return true;
    });
    assert.deepEqual(order, ["first:start", "other:start"]);
    assert.equal(await other, true);
    firstGate.resolve();
    assert.equal(await first, true);
    assert.equal(await second, false);
    assert.deepEqual(order, ["first:start", "other:start", "first:end", "second:start"]);
});

test("keyed serial queue: a failure rejects only its caller, chain continues", async () => {
    const queue = createKeyedSerialQueue();
    const order: string[] = [];
    const failing = queue.run("trakt.enabled", async () => {
        order.push("failing");
        throw new Error("patch failed");
    });
    const behind = queue.run("trakt.enabled", async () => {
        order.push("behind");
        return true;
    });
    await assert.rejects(failing, /patch failed/);
    assert.equal(await behind, true);
    assert.deepEqual(order, ["failing", "behind"]);
    // The drained key is evicted: a later submission starts
    // synchronously again instead of chaining onto a stale tail.
    let started = false;
    const later = queue.run("trakt.enabled", async () => {
        started = true;
        return true;
    });
    assert.equal(started, true);
    assert.equal(await later, true);
});

// ── Trakt terminal buffer (verdict during `starting`) ─────────────────────────

test("trakt terminal buffer: start settlement replays its own epoch", () => {
    const buffer = createTraktTerminalBuffer<{ epoch?: number; status: string }>();
    // Nothing buffered: the flow is genuinely awaiting approval.
    assert.equal(buffer.take(7), null);
    // The backend poll emitted before the start invoke returned.
    buffer.offer({ epoch: 7, status: "error" });
    assert.deepEqual(buffer.take(7), { epoch: 7, status: "error" });
    // Taken exactly once.
    assert.equal(buffer.take(7), null);
});

test("trakt terminal buffer: a superseded flow's verdict never replays", () => {
    const buffer = createTraktTerminalBuffer<{ epoch?: number; status: string }>();
    // Stale verdict first, then the live flow's: the live one wins.
    buffer.offer({ epoch: 6, status: "authorized" });
    buffer.offer({ epoch: 7, status: "denied" });
    assert.deepEqual(buffer.take(7), { epoch: 7, status: "denied" });
    // Live verdict first, stale one landing after it in the same
    // starting window must not overwrite it.
    buffer.offer({ epoch: 8, status: "expired" });
    buffer.offer({ epoch: 7, status: "authorized" });
    assert.deepEqual(buffer.take(8), { epoch: 8, status: "expired" });
    // Only a stale verdict buffered: discarded, flow awaits.
    buffer.offer({ epoch: 8, status: "authorized" });
    assert.equal(buffer.take(9), null);
    // take() cleared it — it cannot leak into the next flow.
    assert.equal(buffer.take(8), null);
});

test("trakt terminal buffer: epochless matches, clear drops everything", () => {
    const buffer = createTraktTerminalBuffer<{ epoch?: number; status: string }>();
    buffer.offer({ status: "authorized" });
    assert.deepEqual(buffer.take(3), { status: "authorized" });
    // Both listeners offer the same event: idempotent overwrite.
    buffer.offer({ epoch: 4, status: "error" });
    buffer.offer({ epoch: 4, status: "error" });
    buffer.clear();
    assert.equal(buffer.take(4), null);
});

// ── Wiring: the five frontend race fixes ──────────────────────────────────────

test("wiring: trakt terminal during starting is buffered and replayed", () => {
    const settings = readSettingsSource();
    // Both listeners buffer during `starting` (module level for
    // the unmounted section, section level while mounted), and
    // neither buffers the cancelled-with-error report that
    // applies immediately.
    assert.equal(settings.match(/traktTerminalBuffer\.offer\(payload\)/g)?.length, 2);
    assert.equal(
        settings.match(/!\(.*status === "cancelled" && payload\.error\)/g)?.length,
        2,
    );
    // The settlement takes its own epoch's verdict and replays
    // it through the shared terminal path before entering the
    // waiting state; a superseded or failed start discards the
    // buffer instead.
    const startLogin = settings.indexOf("const startLogin = useCallback(");
    assert.ok(startLogin >= 0);
    const take = settings.indexOf("traktTerminalBuffer.take(flow.epoch)", startLogin);
    const replay = settings.indexOf("applyTraktTerminal(bufferedTerminal)", startLogin);
    const waiting = settings.indexOf("setAwaiting(true)", startLogin);
    assert.ok(take > startLogin && replay > take && waiting > replay);
    assert.match(settings, /const applyTraktTerminal = useCallback\(/);
    // Replay is also a gate release (the module listener already
    // consumed the event into the buffer).
    const apply = settings.indexOf("const applyTraktTerminal = useCallback(");
    const release = settings.indexOf("releaseTraktAuthFlow(flow)", apply);
    const authorized = settings.indexOf('payload.status === "authorized"', apply);
    assert.ok(release > apply && authorized > release);
});

test("wiring: edit_config is registry-gated; manual switch drops before awaiting", () => {
    const settings = readSettingsSource();
    // Handler authority: registry-idle acquisition before the
    // invoke, release in finally; button is its rendered twin.
    const handler = settings.indexOf("const handleEditConfig = async () => {");
    assert.ok(handler >= 0);
    const acquire = settings.indexOf(
        "tryAcquireGateIfRegistryIdle(configGateRegistry, configFileGate",
        handler,
    );
    const invokeEdit = settings.indexOf('invoke("edit_config")', handler);
    const release = settings.indexOf("releaseSharedGate(configFileGate)", handler);
    assert.ok(acquire > handler && invokeEdit > acquire && release > invokeEdit);
    assert.match(
        settings,
        /disabled=\{busy \|\| configWriteBlocked\}\s*onClick=\{\(\) => void handleEditConfig\(\)\}/,
    );
    // Manual switch supersedes the queued login synchronously
    // with its credential acquisition — before the settle
    // await — symmetric with startLogin, so a login clicked
    // during the switch still drains after it.
    const switchFn = settings.indexOf("const switchToBuiltin = useCallback(");
    assert.ok(switchFn >= 0);
    const drop = settings.indexOf('dropQueuedOpposite("switch")', switchFn);
    const settle = settings.indexOf("await settleAuthFlowForCredentialWrite()", switchFn);
    assert.ok(drop > switchFn && settle > drop);
    const loginFn = settings.indexOf("const startLogin = useCallback(");
    const loginDrop = settings.indexOf('dropQueuedOpposite("login")', loginFn);
    const loginInvoke = settings.indexOf('"start_trakt_device_auth"', loginFn);
    assert.ok(loginDrop > loginFn && loginInvoke > loginDrop);
});

test("wiring: refreshers apply only the latest response", () => {
    const settings = readSettingsSource();
    const overview = readFileSync(
        new URL("./pages/Overview.tsx", import.meta.url),
        "utf8",
    );
    const app = readFileSync(new URL("./App.tsx", import.meta.url), "utf8");
    // Each refresher takes a sequence and checks it after the
    // await before touching state (success and failure alike).
    for (const [source, ref, checks] of [
        [settings, "backupsSeqRef", 2],
        [settings, "cacheSizeSeqRef", 2],
        [settings, "checkUpdateSeqRef", 3],
        [overview, "configSeqRef", 2],
        // refreshStatus's catch is a no-op, so one check suffices.
        [app, "statusSeqRef", 1],
    ] as const) {
        assert.match(
            source,
            new RegExp(`${ref} = useRef\\(createLatestRequestGuard\\(\\)\\)`),
        );
        assert.match(source, new RegExp(`const seq = ${ref}\\.current\\.next\\(\\)`));
        assert.ok(
            (source.match(new RegExp(`${ref}\\.current\\.isCurrent\\(seq\\)`, "g"))
                ?.length ?? 0) >= checks,
            ref,
        );
    }
    // A channel switch invalidates an in-flight update check
    // (and clears the checking state its finally now strands);
    // a service toggle invalidates pre-toggle status polls.
    assert.match(
        settings,
        /checkUpdateSeqRef\.current\.invalidate\(\);\s*setChecking\(false\);/,
    );
    assert.equal(app.match(/statusSeqRef\.current\.invalidate\(\)/g)?.length, 2);
    // The font scan is deduplicated across mounts instead of
    // racing two fetches whose failure fallback could win.
    assert.match(settings, /let pendingFonts: Promise<string\[\]> \| null = null;/);
    assert.match(settings, /void loadSystemFonts\(\)\.then/);
});

// ── Logs load guard (tail / older / clear share one epoch) ───────────────────

test("log guard: invalidate stales in-flight reads, new epoch is current", () => {
    const guard = createLogLoadGuard();
    // A tail (or older-page) read captures the epoch it starts in;
    // a source switch or clear moves the epoch, so the read's rows
    // and cursor are discarded on resolution instead of landing
    // in the new buffer.
    const started = guard.currentEpoch();
    assert.equal(guard.isCurrent(started), true);
    guard.invalidate();
    assert.equal(guard.isCurrent(started), false);
    assert.equal(guard.isCurrent(guard.currentEpoch()), true);
    // Repeated invalidations keep staling: an epoch from two
    // switches ago never becomes current again.
    guard.invalidate();
    assert.equal(guard.isCurrent(started), false);
});

test("log guard: one tail read per epoch, overlapping poll tick refused", () => {
    const guard = createLogLoadGuard();
    const epoch = guard.currentEpoch();
    assert.equal(guard.tryBeginTail(epoch), true);
    // The 800ms tick landing while the previous read is still in
    // flight must not re-read from the same cursor (duplicate
    // append); it is skipped and the next tick catches up.
    assert.equal(guard.tryBeginTail(epoch), false);
    guard.endTail(epoch);
    assert.equal(guard.tryBeginTail(epoch), true);
    guard.endTail(epoch);
    // A stale epoch can never begin a tail read.
    guard.invalidate();
    assert.equal(guard.tryBeginTail(epoch), false);
});

test("log guard: new epoch tails past a stale read, stale end keeps its hold", () => {
    const guard = createLogLoadGuard();
    const oldEpoch = guard.currentEpoch();
    assert.equal(guard.tryBeginTail(oldEpoch), true);
    // Source switch / clear while that read is still running: the
    // new buffer's first poll is admitted immediately instead of
    // waiting out a read whose result will be discarded.
    guard.invalidate();
    const newEpoch = guard.currentEpoch();
    assert.equal(guard.tryBeginTail(newEpoch), true);
    // The stale read settling must not release the new read's
    // hold — the next tick would overlap it and duplicate rows.
    guard.endTail(oldEpoch);
    assert.equal(guard.tryBeginTail(newEpoch), false);
    guard.endTail(newEpoch);
    assert.equal(guard.tryBeginTail(newEpoch), true);
    guard.endTail(newEpoch);
});

test("log clear identity: reset only while the cleared file is on screen", () => {
    // No switch while the clear flew: the reset applies.
    assert.equal(
        isSameLogBufferIdentity(
            logBufferIdentity("app", "/logs/mpv.log"),
            logBufferIdentity("app", "/logs/mpv.log"),
        ),
        true,
    );
    assert.equal(
        isSameLogBufferIdentity(
            logBufferIdentity("mpv", "/logs/mpv.log"),
            logBufferIdentity("mpv", "/logs/mpv.log"),
        ),
        true,
    );
    // Switched source mid-clear: the new source's buffer, cursors
    // and initialized flag must survive the clear's completion.
    assert.equal(
        isSameLogBufferIdentity(
            logBufferIdentity("app", "/logs/mpv.log"),
            logBufferIdentity("mpv", "/logs/mpv.log"),
        ),
        false,
    );
    assert.equal(
        isSameLogBufferIdentity(
            logBufferIdentity("mpv", "/logs/mpv.log"),
            logBufferIdentity("app", "/logs/mpv.log"),
        ),
        false,
    );
    // Same source, different mpv file (picked / reset / remembered
    // pick dropped mid-clear): also a different buffer.
    assert.equal(
        isSameLogBufferIdentity(
            logBufferIdentity("mpv", "/logs/old.log"),
            logBufferIdentity("mpv", "/logs/new.log"),
        ),
        false,
    );
    assert.equal(
        isSameLogBufferIdentity(
            logBufferIdentity("mpv", "/logs/old.log"),
            logBufferIdentity("mpv", null),
        ),
        false,
    );
    // ABA: away and back to the cleared file is the same identity
    // again, so the reset still applies to the possibly pre-clear
    // page it reloaded — an epoch comparison would wrongly skip.
    const target = logBufferIdentity("mpv", "/logs/mpv.log");
    const away = logBufferIdentity("app", "/logs/mpv.log");
    const back = logBufferIdentity("mpv", "/logs/mpv.log");
    assert.equal(isSameLogBufferIdentity(target, away), false);
    assert.equal(isSameLogBufferIdentity(target, back), true);
    // The mpv path moving under the app source (default resolving,
    // remembered pick dropped) is not a switch: the app buffer is
    // untouched, so an app clear still resets it. App and
    // mpv-with-no-file stay distinct despite the shared null path.
    assert.equal(
        isSameLogBufferIdentity(
            logBufferIdentity("app", null),
            logBufferIdentity("app", "/logs/mpv.log"),
        ),
        true,
    );
    assert.equal(
        isSameLogBufferIdentity(
            logBufferIdentity("app", null),
            logBufferIdentity("mpv", null),
        ),
        false,
    );
});

// ── Service gate in the config registry ──────────────────────────────────────

test("service gate: toggle and whole-registry holders exclude each other", async () => {
    const registry = createSharedGateRegistry();
    const service = sharedGateFor(registry, "service");
    const file = sharedGateFor(registry, "config-file");
    // The toggle (App) acquires only its own gate, read-only
    // against the config snapshot.
    assert.equal(tryAcquireSharedGate(service, { reloadOnSettle: false }), true);
    // Restart/restore/reset acquire-all refuses while the toggle
    // flies, untouched: the config-file gate stays idle.
    assert.equal(tryAcquireAllSharedGates(registry.gates.values()), null);
    assert.equal(file.busy, false);
    // Backup/delete/edit (registry-idle) refuse too.
    assert.equal(tryAcquireGateIfRegistryIdle(registry, file), false);
    releaseSharedGate(service);
    // The other direction: a whole-registry holder (restart)
    // excludes the toggle.
    const held = tryAcquireAllSharedGates(registry.gates.values());
    assert.ok(held);
    assert.equal(tryAcquireSharedGate(service, { reloadOnSettle: false }), false);
    releaseAllSharedGates(held);
    assert.equal(tryAcquireSharedGate(service, { reloadOnSettle: false }), true);
    releaseSharedGate(service);
    // A toggle settling under a Settings observer reloads nothing
    // and blocks no writer: it wrote no config, so the snapshot
    // cannot be stale against it.
    let reloads = 0;
    const observer = observeGateSettleReload(registry, {
        owner: {},
        reload: async () => {
            reloads += 1;
        },
    });
    assert.equal(tryAcquireSharedGate(service, { reloadOnSettle: false }), true);
    releaseSharedGate(service);
    await tick();
    assert.equal(reloads, 0);
    assert.equal(service.reloadPending, false);
    observer.dispose();
});

test("wiring: Logs reads share the guard epoch; clear invalidates with reset", () => {
    const logs = readFileSync(new URL("./pages/Logs.tsx", import.meta.url), "utf8");
    // Every buffer read captures and rechecks the shared epoch:
    // live tail, older page, and the initial tail page (which
    // reloads instead of applying a pre-clear page).
    assert.match(logs, /createLogLoadGuard\(\)/);
    assert.equal(logs.match(/guard\.currentEpoch\(\)/g)?.length, 3);
    assert.ok((logs.match(/guard\.isCurrent\(epoch\)/g)?.length ?? 0) >= 3);
    // The poll's in-flight hold is taken before the invoke and
    // released in finally; the cursor advances only under the
    // epoch check, inside fetchTail — callers never assign it.
    const fetchTail = logs.indexOf("const fetchTail = useCallback(");
    assert.ok(fetchTail >= 0);
    const begin = logs.indexOf("guard.tryBeginTail(epoch)", fetchTail);
    const invokeTail = logs.indexOf('invoke<LogResponse>("get_log_lines"', fetchTail);
    const epochCheck = logs.indexOf(
        "if (!guard.isCurrent(epoch)) return false;",
        fetchTail,
    );
    const cursor = logs.indexOf("posRef.current = resp.next_bytes;", fetchTail);
    const end = logs.indexOf("guard.endTail(epoch)", fetchTail);
    assert.ok(
        begin > fetchTail &&
            invokeTail > begin &&
            epochCheck > invokeTail &&
            cursor > epochCheck &&
            end > cursor,
    );
    assert.doesNotMatch(logs, /fetchTail\(posRef\.current/);
    // Clear resets through the shared buffer reset exactly once,
    // in its success path (a failed clear leaves in-flight reads
    // applying normally), and the source-switch cleanup / pick /
    // reset share the same helper instead of hand-rolling cursor
    // resets. The helper is the only invalidate site: it also
    // marks the buffer uninitialized, which the clear's reload
    // nonce then re-initializes from the tail page.
    const clearLog = logs.indexOf("const clearLog = useCallback(");
    const clearReset = logs.indexOf("resetLogBuffer();", clearLog);
    assert.ok(clearReset > clearLog);
    assert.equal(logs.match(/loadGuardRef\.current\.invalidate\(\)/g)?.length, 1);
    // A clear resolving after a mid-invoke source switch must not
    // reset the new source's buffer: the target identity is
    // captured before the invoke, the current identity is
    // layout-synced from source + buffer mpv path, and the
    // mismatch return sits between the invoke and the reset —
    // removing it (or comparing the epoch instead, which would
    // skip an ABA switch back) fails here.
    assert.match(
        logs,
        /useLayoutEffect\(\(\) => \{\s*bufferIdentityRef\.current = logBufferIdentity\(source, bufferMpvPath\);/,
    );
    const clearTarget = logs.indexOf(
        "const target = logBufferIdentity(source, bufferMpvPath);",
        clearLog,
    );
    const clearInvoke = logs.indexOf('invoke("clear_log_file"', clearLog);
    const clearIdentityCheck = logs.indexOf(
        "if (!isSameLogBufferIdentity(target, bufferIdentityRef.current)) return;",
        clearLog,
    );
    assert.ok(
        clearTarget > clearLog &&
            clearInvoke > clearTarget &&
            clearIdentityCheck > clearInvoke &&
            clearReset > clearIdentityCheck,
    );
    assert.doesNotMatch(logs.slice(clearLog, clearReset), /currentEpoch|isCurrent/);
    assert.match(logs, /return resetLogBuffer;/);
    // Buffer-identity dependencies key on the normalized path,
    // never the raw effective one: the mpv default resolving
    // under the app source must not reset the app buffer or
    // restart its poll (behavior pinned in Logs.test.tsx).
    assert.match(
        logs,
        /const bufferMpvPath = logBufferIdentity\(source, effectiveMpvPath\)\.mpvPath;/,
    );
    assert.match(logs, /\}, \[source, bufferMpvPath, resetLogBuffer\]\);/);
    assert.doesNotMatch(logs, /\[source, effectiveMpvPath/);
    // Pick, reset-to-default, and clear share the reset helper.
    assert.equal(logs.match(/resetLogBuffer\(\);/g)?.length, 3);
});

test("wiring: service toggle holds the registered gate, buttons render it", () => {
    const configGates = readFileSync(
        new URL("./pages/configGates.ts", import.meta.url),
        "utf8",
    );
    const app = readFileSync(new URL("./App.tsx", import.meta.url), "utf8");
    // Registered in the same registry restart/restore/reset
    // acquire whole, in the module both sides import.
    assert.match(
        configGates,
        /export const serviceGate = sharedGateFor\(configGateRegistry, "service"\);/,
    );
    assert.match(
        app,
        /import \{ configGateRegistry, serviceGate, updateGate \} from "\.\/pages\/configGates";/,
    );
    // Handler authority: synchronous acquisition (no snapshot
    // reload owed) before either lifecycle invoke, release in
    // finally; no component-local busy ref remains to bypass it.
    const toggle = app.indexOf("const toggleService = useCallback(");
    assert.ok(toggle >= 0);
    const acquire = app.indexOf(
        "tryAcquireSharedGate(serviceGate, { reloadOnSettle: false })",
        toggle,
    );
    const stop = app.indexOf('invoke("stop_server")', toggle);
    const start = app.indexOf('invoke<number>("start_server")', toggle);
    const release = app.indexOf("releaseSharedGate(serviceGate)", toggle);
    assert.ok(acquire > toggle && stop > acquire && start > acquire);
    assert.ok(release > start);
    assert.doesNotMatch(app, /serverBusyRef|setServerBusy/);
    // Rendered twin: subscribed to the gate (so a restart holding
    // the registry disables the brand button too, not just an
    // in-flight toggle) and passed to the Overview dial.
    assert.match(app, /subscribeSharedGate\(serviceGate, listener\)/);
    assert.match(app, /isSharedGateBlocked\(serviceGate\)/);
    assert.match(app, /className="brand-btn"[\s\S]*?disabled=\{serverBusy\}/);
    assert.match(app, /serviceBusy=\{serverBusy\}/);
});

// ── Frontend P2 round: select / logs / display / trakt cache / icon ─────────

test("select highlight: shrink clamps into range, empty stays 0", () => {
    assert.equal(clampSelectHighlight(0, 3), 0);
    assert.equal(clampSelectHighlight(2, 3), 2);
    // Options shrank under the open menu: last option, not past it.
    assert.equal(clampSelectHighlight(9, 3), 2);
    assert.equal(clampSelectHighlight(9, 1), 0);
    assert.equal(clampSelectHighlight(9, 0), 0);
    assert.equal(clampSelectHighlight(-1, 3), 0);
});

test("wiring: SelectMenu closes when disabled or emptied while open", () => {
    const selectMenu = readFileSync(
        new URL("./components/SelectMenu.tsx", import.meta.url),
        "utf8",
    );
    // Render/handlers treat disabled-or-empty as closed at once,
    // and the stored state resets so re-enabling cannot reopen.
    assert.match(selectMenu, /const isOpen = open && !disabled && options\.length > 0;/);
    assert.match(
        selectMenu,
        /if \(open && !isOpen\) \{\s*setOpen\(false\);\s*setCoords\(null\);/,
    );
    // Highlight consumers use the clamped index, never the raw state.
    assert.match(selectMenu, /clampSelectHighlight\(highlight, options\.length\)/);
    assert.match(selectMenu, /options\[activeHighlight\]/);
    assert.doesNotMatch(selectMenu, /options\[highlight\]|children\[highlight\]/);
    // Document + option handlers refuse while disabled, like inert.
    assert.ok((selectMenu.match(/disabled \|\|\s*hasInertAncestor/g)?.length ?? 0) >= 5);
});

test("log cap: append trims oldest, prepend trims newest, ids survive", () => {
    const rows = (ids: number[]) => ids.map((id) => ({ id }));
    assert.deepEqual(
        appendCappedLogLines(rows([1, 2]), rows([3]), 3).map((r) => r.id),
        [1, 2, 3],
    );
    assert.deepEqual(
        appendCappedLogLines(rows([1, 2, 3]), rows([4, 5]), 3).map((r) => r.id),
        [3, 4, 5],
    );
    assert.deepEqual(
        prependCappedLogLines(rows([1]), rows([2, 3]), 3).map((r) => r.id),
        [1, 2, 3],
    );
    // Scroll-up paging past the cap drops the newest end instead
    // of growing the DOM; the prepended page itself is kept whole
    // when it fits under the cap with the retained window.
    assert.deepEqual(
        prependCappedLogLines(rows([1, 2]), rows([3, 4, 5]), 3).map((r) => r.id),
        [1, 2, 3],
    );
    assert.deepEqual(
        prependCappedLogLines(rows([1, 2, 3, 4]), rows([5]), 3).map((r) => r.id),
        [1, 2, 3],
    );
    // Scrolled up, the caller passes the hard cap instead of the
    // at-bottom cap: the same append that trims at MAX retains
    // the rows above the reader until the hard bound.
    assert.deepEqual(
        appendCappedLogLines(rows([1, 2, 3]), rows([4, 5]), 6).map((r) => r.id),
        [1, 2, 3, 4, 5],
    );
    assert.deepEqual(
        appendCappedLogLines(rows([1, 2, 3, 4, 5, 6]), rows([7]), 6).map((r) => r.id),
        [2, 3, 4, 5, 6, 7],
    );
});

test("log bottom: near-bottom test pins appends, scrolled-up does not", () => {
    // Exactly at the bottom and within the threshold: pinned.
    assert.equal(isNearLogBottom(1000, 600, 400), true);
    assert.equal(isNearLogBottom(1000, 561, 400), true);
    // At/past the threshold: the reader scrolled up.
    assert.equal(isNearLogBottom(1000, 560, 400), false);
    assert.equal(isNearLogBottom(1000, 0, 400), false);
    // Content shorter than the viewport is at the bottom by
    // construction. A hidden panel's zeroes satisfy the raw
    // test too — which is why append capping goes through
    // logAppendCap, not this test alone.
    assert.equal(isNearLogBottom(200, 0, 400), true);
    assert.equal(isNearLogBottom(0, 0, 0), true);
});

test("log cap: only a visible unfiltered bottom takes the ordinary cap", () => {
    const view = (scrollHeight: number, scrollTop: number, clientHeight: number) => ({
        scrollHeight,
        scrollTop,
        clientHeight,
    });
    // Visibly pinned to the bottom, no filter: ordinary cap.
    assert.equal(logAppendCap(view(1000, 600, 400), false, 3000, 6000), 3000);
    assert.equal(logAppendCap(view(200, 0, 400), false, 3000, 6000), 3000);
    // Scrolled up reading: hard cap.
    assert.equal(logAppendCap(view(1000, 0, 400), false, 3000, 6000), 6000);
    // Hidden panel: display:none zeroes every metric, so an
    // in-flight poll resolving after a page switch must not
    // read as "at bottom" and trim the scrolled-up buffer.
    assert.equal(logAppendCap(view(0, 0, 0), false, 3000, 6000), 6000);
    // Filter active: near-bottom of the filtered subset says
    // nothing about the buffer, even pinned to its bottom.
    assert.equal(logAppendCap(view(1000, 600, 400), true, 3000, 6000), 6000);
    // No element: cannot prove bottom, hard cap.
    assert.equal(logAppendCap(null, false, 3000, 6000), 6000);
});

test("wiring: Logs keys rows by stable id and caps the prepend", () => {
    const logs = readFileSync(new URL("./pages/Logs.tsx", import.meta.url), "utf8");
    assert.doesNotMatch(logs, /key=\{i\}/);
    assert.match(logs, /key=\{entry\.id\}/);
    // Prepends cap at the HARD_MAX_LINES bound, slicing only
    // the incoming older page (never resident rows); the request
    // is sized to the room left and the slice/cursor are planned
    // at apply time against the synchronous resident mirror, so
    // a live append landing mid-load cannot make the cursor jump
    // over sliced-off lines. Appends
    // pick MAX_LINES only via logAppendCap — visibly pinned to
    // the unfiltered bottom — else the hard bound. Trimming at
    // MAX_LINES on the raw near-bottom test shifted the
    // viewport under a scrolled-up reader, and a hidden
    // panel's zeroed metrics read as "at bottom" to it.
    assert.match(
        logs,
        /prependCappedLogLines\(\s*entries,\s*linesRef\.current,\s*HARD_MAX_LINES,\s*\)/,
    );
    assert.match(logs, /planOlderLogPage\(/);
    assert.match(logs, /maxLines: Math\.min\(PAGE_SIZE, room\)/);
    assert.match(logs, /const room = HARD_MAX_LINES - linesRef\.current\.length;/);
    // The resident mirror is assigned synchronously by every
    // mutation, never synced from a passive effect a render late.
    assert.doesNotMatch(logs, /linesRef\.current = lines;/);
    assert.match(logs, /const HARD_MAX_LINES = MAX_LINES \* 2;/);
    assert.match(
        logs,
        /logAppendCap\(\s*bodyRef\.current,\s*filterActiveRef\.current,\s*MAX_LINES,\s*HARD_MAX_LINES,\s*\)/,
    );
    // The filter mirror is layout-updated, so the stable
    // fetchTail caps against the filter as of append time.
    assert.match(logs, /filterActiveRef\.current = filter !== "";/);
    assert.match(
        logs,
        /appendCappedLogLines\(\s*linesRef\.current,\s*entries,\s*cap,?\s*\)/,
    );
    assert.doesNotMatch(
        logs,
        /appendCappedLogLines\(\s*linesRef\.current,\s*entries,\s*MAX_LINES,?\s*\)/,
    );
    // Auto-scroll uses the same near-bottom test, one threshold,
    // judged from metrics captured at scroll-event time (while
    // visible) so a frame landing after the viewer hides does
    // not read zeroed layout values.
    assert.match(
        logs,
        /isNearLogBottom\(\s*metrics\.scrollHeight,\s*metrics\.scrollTop,\s*metrics\.clientHeight,\s*\)/,
    );
    assert.match(logs, /scrollMetricsRef\.current = \{/);
    // No scroll write while hidden: the auto-scroll effect is
    // gated on viewer visibility (zeroed scrollHeight under
    // display:none would clamp the preserved position to top).
    assert.match(logs, /if \(autoScroll && viewerVisible && bodyRef\.current\)/);
    // Scroll restore anchors on the stable row id, not height delta
    // (the cap trim below the anchor would corrupt the delta).
    assert.match(logs, /data-log-id=\{id\}/);
    assert.doesNotMatch(logs, /prevHeight/);
});

test("log older page: cursor follows the kept slice, never jumps dropped lines", () => {
    const page = (count: number, startBytes: number, withOffsets = true) => ({
        lines: Array.from({ length: count }, (_, i) => `old${i}`),
        offsets: withOffsets
            ? Array.from({ length: count }, (_, i) => startBytes + i * 10)
            : undefined,
        startBytes,
    });
    // Ordinary paging: whole page fits, cursor is the page start,
    // more older lines may follow.
    assert.deepEqual(planOlderLogPage(page(200, 5000), 100, 3000), {
        keepCount: 200,
        nextOldestBytes: 5000,
        hasOlder: true,
    });
    // Page exactly fills the resident cap: cursor still exact,
    // but paging cannot continue in this buffer.
    assert.deepEqual(planOlderLogPage(page(200, 5000), 2800, 3000), {
        keepCount: 200,
        nextOldestBytes: 5000,
        hasOlder: false,
    });
    // Near-cap slice: only the newest 10 fit; the cursor names
    // the first kept line (offset of old190), not the page start,
    // so the dropped span is never jumped over.
    assert.deepEqual(planOlderLogPage(page(200, 0), 2990, 3000), {
        keepCount: 10,
        nextOldestBytes: 1900,
        hasOlder: false,
    });
    // Append race: the request was sized for room 10, an append
    // landing mid-load shrank the room to 5. Keep the newest 5,
    // cursor at the first kept line.
    assert.deepEqual(planOlderLogPage(page(10, 1000), 2995, 3000), {
        keepCount: 5,
        nextOldestBytes: 1050,
        hasOlder: false,
    });
    // Append race filling the buffer: consume nothing, cursor
    // unchanged, no older-page promise at the cap.
    assert.deepEqual(planOlderLogPage(page(10, 1000), 3000, 3000), {
        keepCount: 0,
        nextOldestBytes: null,
        hasOlder: false,
    });
    assert.deepEqual(planOlderLogPage(page(10, 1000), 4500, 3000), {
        keepCount: 0,
        nextOldestBytes: null,
        hasOlder: false,
    });
    // No offsets (older backend) and a slice would be needed:
    // discard the page whole, cursor unchanged, retry may ask
    // for a page sized to the current room.
    assert.deepEqual(planOlderLogPage(page(10, 1000, false), 2995, 3000), {
        keepCount: 0,
        nextOldestBytes: null,
        hasOlder: true,
    });
    // Malformed offsets are not a cursor source either.
    assert.deepEqual(
        planOlderLogPage(
            { lines: ["a", "b", "c"], offsets: [100, 110], startBytes: 100 },
            2999,
            3000,
        ),
        { keepCount: 0, nextOldestBytes: null, hasOlder: true },
    );
    assert.deepEqual(
        planOlderLogPage(
            { lines: ["a", "b"], offsets: [100, 100], startBytes: 100 },
            2999,
            3000,
        ),
        { keepCount: 0, nextOldestBytes: null, hasOlder: true },
    );
    // Head of file reached: no older lines, whole page kept.
    assert.deepEqual(planOlderLogPage(page(50, 0), 100, 3000), {
        keepCount: 50,
        nextOldestBytes: 0,
        hasOlder: false,
    });
    // Empty page: exhausted, cursor unchanged.
    assert.deepEqual(planOlderLogPage(page(0, 0), 100, 3000), {
        keepCount: 0,
        nextOldestBytes: null,
        hasOlder: false,
    });
});

test("log append trim: paging cursor follows the surviving top", () => {
    // Prepends grew the buffer to the hard cap (hasOlder false),
    // then a bottom append trimmed it back to MAX_LINES: the
    // cursor advances to the surviving top row and paging
    // revives now that room freed — the trimmed span stays
    // exactly pageable instead of jumped or unreachable.
    assert.deepEqual(logCursorAfterAppendTrim(3000, 45000, 5000, 3000, 6000), {
        nextOldestBytes: 45000,
        hasOlder: true,
    });
    // Trim at the hard cap (scrolled up): cursor still follows,
    // but no room, so no older-page promise.
    assert.deepEqual(logCursorAfterAppendTrim(1, 5010, 5000, 6000, 6000), {
        nextOldestBytes: 5010,
        hasOlder: false,
    });
    // Trim from file head: older rows now exist above the top.
    assert.deepEqual(logCursorAfterAppendTrim(10, 100, 0, 3000, 6000), {
        nextOldestBytes: 100,
        hasOlder: true,
    });
    // No trim: cursor and hasOlder untouched.
    assert.deepEqual(logCursorAfterAppendTrim(0, 5000, 5000, 3000, 6000), {
        nextOldestBytes: null,
        hasOlder: null,
    });
    // Rotation-invalidated paging never revives from a trim:
    // resident rows straddle two files.
    assert.deepEqual(logCursorAfterAppendTrim(3000, 45000, -1, 3000, 6000), {
        nextOldestBytes: null,
        hasOlder: false,
    });
    // Unnameable top (older backend, no offsets): invalidate
    // paging rather than guess a cursor that skips lines.
    assert.deepEqual(logCursorAfterAppendTrim(3000, undefined, 5000, 3000, 6000), {
        nextOldestBytes: -1,
        hasOlder: false,
    });
    assert.deepEqual(logCursorAfterAppendTrim(1, Number.NaN, 5000, 3000, 6000), {
        nextOldestBytes: -1,
        hasOlder: false,
    });
    // Wiring: Logs feeds the helper the trim count and the
    // surviving top row's offset, and rows carry offsets from
    // every read (tail page, live append, older page).
    const logs = readFileSync(new URL("./pages/Logs.tsx", import.meta.url), "utf8");
    assert.match(logs, /logCursorAfterAppendTrim\(/);
    assert.match(logs, /next\[0\]\?\.offset/);
    assert.match(logs, /assignEntries\(resp\.lines, resp\.offsets\)/);
    // Older page: only a complete parallel offsets array may be
    // sliced into row offsets (a malformed one could match
    // keepCount while naming the wrong rows).
    assert.match(logs, /resp\.offsets\?\.length === resp\.lines\.length/);
    assert.match(logs, /resp\.offsets\.slice\(-plan\.keepCount\)/);
});

test("wiring: Settings stale snapshot refuses both write paths, no dead configRev", () => {
    const settings = readSettingsSource();
    // The snapshot revision channel App never fed is gone; focus
    // regain is the invalidation signal. Recording it is the
    // resident AppInner's job (Settings unmounts on Overview, and
    // a derivation it started must still be condemned by a regain
    // there — behavior-pinned in SettingsFocusRefresh.test.tsx);
    // the Settings shell keeps only the reload half, deferred on
    // Appearance. This pin only guards the AppInner call site,
    // which the behavior tests cannot reach without mounting the
    // whole shell.
    assert.doesNotMatch(settings, /configRev/);
    const app = readFileSync(new URL("./App.tsx", import.meta.url), "utf8");
    assert.match(app, /useConfigSnapshotStaleRecorder\(\);/);
    const shell = readFileSync(new URL("./pages/Settings.tsx", import.meta.url), "utf8");
    assert.doesNotMatch(shell, /markConfigSnapshotStale/);
    assert.match(
        settings,
        /if \(loadedRef\.current && !isConfigSnapshotStale\(\)\) return;/,
    );
    // Scalar/whole-table update() and the unified proxy commit
    // both refuse while stale and re-check the generation at
    // execution, so a write queued before the focus regain
    // cannot land a pre-edit value after the reload.
    assert.equal(settings.match(/if \(isConfigSnapshotStale\(\)\) \{/g)?.length, 2);
    assert.equal(
        settings.match(/staleGenAtQueue !== configSnapshotGeneration\(\)/g)?.length,
        2,
    );
    // Gated writers derive before update() is enqueued (import
    // fetch, mapping validation, tag-commit queue, credential
    // settle wait), so each gate acquisition stamps the
    // derivation generation and update() refuses a value whose
    // derivation predates a focus regain — even after the
    // reload cleared staleness. One stamp per acquisition site:
    // subject-map, tag row, HostScope scope switch, Trakt
    // credentials (whose built-in switch checks it directly,
    // bypassing update()).
    assert.match(settings, /recordGateDerivation\(subjectMapMutationGate\)/);
    assert.equal(settings.match(/recordGateDerivation\(gate\)/g)?.length, 2);
    assert.match(settings, /recordGateDerivation\(traktCredentialGate\)/);
    assert.match(settings, /derivationGen !== configSnapshotGeneration\(\)/);
    assert.match(settings, /isDerivationCurrent\(derivationGen\)/);
    // Queued Trakt login/switch intent likewise captures its
    // generation at enqueue, not at drain-time gate acquisition.
    assert.match(settings, /queuedDerivationGenRef\.current = isConfigSnapshotStale\(\)/);
    assert.match(settings, /!isDerivationCurrent\(queuedGen\)/);
});

test("display normalize: theme/lang fall back, fontSize/zoom clamp", () => {
    const base = defaultDisplay();
    assert.deepEqual(normalizeDisplaySettings(null), base);
    assert.deepEqual(normalizeDisplaySettings("junk"), base);
    assert.deepEqual(normalizeDisplaySettings([1, 2]), base);
    const loaded = normalizeDisplaySettings({
        theme: "sepia",
        lang: "xx-YY",
        fontSize: 9999,
        zoom: 0,
    });
    assert.equal(loaded.theme, "system");
    assert.equal(loaded.lang, "system");
    assert.equal(loaded.fontSize, 16);
    assert.equal(loaded.zoom, 0.8);
    const low = normalizeDisplaySettings({ fontSize: 2, zoom: 99 });
    assert.equal(low.fontSize, 12);
    assert.equal(low.zoom, 2);
    // Valid values survive; fractional font size rounds, zoom keeps.
    const ok = normalizeDisplaySettings({
        theme: "dark",
        lang: "ja",
        fontSize: 14.6,
        zoom: 1.25,
    });
    assert.equal(ok.theme, "dark");
    assert.equal(ok.lang, "ja");
    assert.equal(ok.fontSize, 15);
    assert.equal(ok.zoom, 1.25);
    // Corrupted types fall back instead of clamping to an extreme
    // (Number(null) === 0 must not become fontSize 12 / zoom 0.8).
    const corrupt = normalizeDisplaySettings({
        theme: 7,
        lang: null,
        fontSize: null,
        zoom: true,
        materialBlur: null,
    });
    assert.equal(corrupt.theme, "system");
    assert.equal(corrupt.lang, "system");
    assert.equal(corrupt.fontSize, base.fontSize);
    assert.equal(corrupt.zoom, base.zoom);
    assert.equal(corrupt.materialBlur, 9);
});

test("trakt cache guard: stale refresh cannot overwrite a newer write", () => {
    const guard = createTraktUsernameCacheGuard();
    const writes: string[] = [];
    // Refresh A starts, then a login terminal writes the new name
    // unconditionally; A landing afterwards is rejected.
    const stale = guard.capture();
    assert.equal(
        guard.tryWrite(undefined, () => writes.push("new")),
        true,
    );
    assert.equal(
        guard.tryWrite(stale, () => writes.push("old")),
        false,
    );
    assert.deepEqual(writes, ["new"]);
    // A refresh captured after the write may write.
    const fresh = guard.capture();
    assert.equal(
        guard.tryWrite(fresh, () => writes.push("fresh")),
        true,
    );
    // Two refreshes captured together: first to land wins, the
    // older snapshot still in flight cannot overwrite it.
    const first = guard.capture();
    const second = guard.capture();
    assert.equal(
        guard.tryWrite(second, () => writes.push("second")),
        true,
    );
    assert.equal(
        guard.tryWrite(first, () => writes.push("first")),
        false,
    );
    // Credential settlement invalidates captures without writing;
    // the post-settlement refresh captures anew and writes.
    const preSwitch = guard.capture();
    guard.invalidate();
    assert.equal(
        guard.tryWrite(preSwitch, () => writes.push("pre")),
        false,
    );
    assert.equal(
        guard.tryWrite(guard.capture(), () => writes.push("post")),
        true,
    );
    assert.deepEqual(writes, ["new", "fresh", "second", "post"]);
});

test("wiring: trakt cache writes are seq-gated across mounts", () => {
    const settings = readSettingsSource();
    assert.match(
        settings,
        /const traktUsernameCacheGuard = createTraktUsernameCacheGuard\(\);/,
    );
    assert.match(settings, /const cacheSeq = traktUsernameCacheGuard\.capture\(\);/);
    assert.match(settings, /writeCachedTraktUsername\(status\.username, cacheSeq\)/);
    assert.match(settings, /writeCachedTraktUsername\(null, cacheSeq\)/);
    // Terminal verdict writes unconditionally (no ticket).
    assert.match(settings, /writeCachedTraktUsername\(payload\.username \?\? null\);/);
    // Built-in switch + Client ID change invalidate pre-change tickets.
    assert.equal(settings.match(/traktUsernameCacheGuard\.invalidate\(\);/g)?.length, 2);
});

test("wiring: custom icon gate is module-level; App read is seq-gated", () => {
    const settings = readSettingsSource();
    const app = readFileSync(new URL("./App.tsx", import.meta.url), "utf8");
    assert.match(settings, /const customIconGate = createSharedGate\(\);/);
    assert.match(settings, /const busy = useSharedGateBusy\(customIconGate\);/);
    assert.equal(
        settings.match(
            /tryAcquireSharedGate\(customIconGate, \{ reloadOnSettle: false \}\)/g,
        )?.length,
        2,
    );
    assert.equal(settings.match(/releaseSharedGate\(customIconGate\);/g)?.length, 2);
    // Initial read takes a sequence; pick/reset writes invalidate it.
    assert.match(app, /const seq = customIconSeqRef\.current\.next\(\);/);
    assert.match(app, /customIconSeqRef\.current\.isCurrent\(seq\)/);
    assert.match(
        app,
        /const handleCustomIconChange = useCallback\(\(url: string \| null\) => \{\s*customIconSeqRef\.current\.invalidate\(\);/,
    );
    assert.match(app, /onCustomIconChange=\{handleCustomIconChange\}/);
});

test("wiring: overview pills render through syncPillAction only", () => {
    const overview = readFileSync(
        new URL("./pages/Overview.tsx", import.meta.url),
        "utf8",
    );
    // Prettier wraps the call across lines at the deeper indent
    // levels, so allow whitespace (and the trailing comma) between
    // the arguments instead of pinning the single-line form.
    assert.match(overview, /syncPillAction\(\s*r\.platform,\s*o,?\s*\)/);
    // No ungated outcome URL reaches a button or title anymore.
    assert.doesNotMatch(overview, /o\.url|entry\.url|entry\.searchUrl/);
});

test("wiring: font dedup, focus listener cleanup, group header keys", () => {
    const settings = readSettingsSource();
    const activity = readFileSync(
        new URL("./hooks/useWindowActivity.ts", import.meta.url),
        "utf8",
    );
    assert.match(settings, /new Set\(fonts\.filter/);
    // A listener whose registration lands after cleanup
    // unlistens itself instead of being assigned.
    assert.match(activity, /if \(cancelled\) safeUnlisten\(fn\);\s*else assign\(fn\);/);
    // Seeds start only after every listener registration has
    // settled: an event in the registration gap is never
    // delivered, so a seed started first could overwrite it
    // with the pre-event value (focus, visibility, minimized).
    const settle = activity.indexOf("Promise.allSettled(registrations)");
    assert.ok(settle >= 0);
    for (const seed of ["win.isFocused()", "win.isVisible()", "queryMinimized();"]) {
        const seedAt = activity.lastIndexOf(seed);
        assert.ok(seedAt > settle, `${seed} must seed after registrations settle`);
    }
    for (const reg of [
        'listen<boolean>("main-window-visibility"',
        "win.onFocusChanged(",
        "win.onResized(",
        "win.onMoved(",
    ]) {
        const regAt = activity.indexOf(reg);
        assert.ok(regAt >= 0 && regAt < settle, `${reg} registers before seeds`);
    }
    // Collapsible headers are keyboard reachable with expanded state.
    assert.match(
        settings,
        /map-group-header-clickable"[\s\S]*?role="button"[\s\S]*?aria-expanded=\{!isCollapsed\}/,
    );
    assert.match(settings, /aria-expanded=\{expanded\}/);
    assert.match(settings, /aria-expanded=\{advancedOpen\}/);
});

// ── Modal layer / select / overview / logs / update gate round ──────────────

test("wiring: trap stack layers overlays by depth and restores inline style", () => {
    const trap = readFileSync(
        new URL("./hooks/useModalFocusTrap.ts", import.meta.url),
        "utf8",
    );
    // The layer element is the wrapping overlay (card containers)
    // or the container itself (About's overlay container), and
    // its pre-trap inline z-index is captured for restore.
    assert.match(
        trap,
        /container\.closest<HTMLElement>\("\.modal-overlay"\) \?\? container/,
    );
    assert.match(trap, /previousZIndex: overlay\.style\.zIndex/);
    // Push and pop both recompute every remaining layer; pop
    // restores the popped overlay first (shared-overlay safe).
    const push = trap.indexOf("function pushTrap");
    const pop = trap.indexOf("function popTrap");
    assert.ok(push >= 0 && pop > push);
    assert.ok(trap.indexOf("applyTrapZIndexes();", push) > push);
    const restore = trap.indexOf(
        "entry.overlay.style.zIndex = entry.previousZIndex;",
        pop,
    );
    const relayer = trap.indexOf("applyTrapZIndexes();", pop);
    assert.ok(restore > pop && relayer > restore);
    assert.match(
        trap,
        /entry\.overlay\.style\.zIndex = String\(modalTrapZIndex\(depth\)\)/,
    );
    // Depth layers only compete if no ancestor caps them: the
    // viewport (Confirm/Restore's ancestor) must not be a
    // stacking context, or its z-index would keep those overlays
    // under the App-root About overlay at any assigned depth.
    const css = readFileSync(new URL("./styles/global.css", import.meta.url), "utf8");
    const viewport = css.indexOf(".viewport {");
    assert.ok(viewport >= 0);
    assert.doesNotMatch(css.slice(viewport, css.indexOf("}", viewport)), /z-index/);
});

test("wiring: select popover layers below modals, inert press stops there", () => {
    const css = readFileSync(new URL("./styles/global.css", import.meta.url), "utf8");
    const popover = css.indexOf(".select-popover {");
    const modal = css.indexOf(".modal-overlay {");
    assert.ok(popover >= 0 && modal > popover);
    const popoverZ = Number(css.slice(popover, modal).match(/z-index: (\d+);/)?.[1]);
    const modalZ = Number(css.slice(modal).match(/z-index: (\d+);/)?.[1]);
    assert.ok(popoverZ < modalZ, "popover dims under the modal backdrop");
    assert.ok(popoverZ > 20, "popover still above page headers/tooltips");
    const selectMenu = readFileSync(
        new URL("./components/SelectMenu.tsx", import.meta.url),
        "utf8",
    );
    // Inert mousedown/click on the popover surface (options
    // bubble through it) stops propagation before closing, so
    // the press cannot reach an overlay dismiss handler; the
    // option click guard stops it too, before any onChange.
    const surfaceDown = selectMenu.indexOf("onMouseDown={(e) => {");
    const surfaceStop = selectMenu.indexOf("e.stopPropagation();", surfaceDown);
    const surfaceClose = selectMenu.indexOf("close();", surfaceDown);
    assert.ok(surfaceDown >= 0 && surfaceStop > surfaceDown);
    assert.ok(surfaceClose > surfaceStop);
    assert.match(selectMenu, /onClick=\{\(e\) => \{[\s\S]*?e\.stopPropagation\(\);/);
    const optionClick = selectMenu.indexOf(
        "onClick={(e) => {",
        selectMenu.indexOf("select-option"),
    );
    const optionStop = selectMenu.indexOf("e.stopPropagation();", optionClick);
    const pick = selectMenu.indexOf("onChange(opt.value)", optionClick);
    assert.ok(optionClick >= 0 && optionStop > optionClick && optionStop < pick);
});

test("wiring: superseded sync refresh reports stale, not its stale list", () => {
    const overview = readFileSync(
        new URL("./pages/Overview.tsx", import.meta.url),
        "utf8",
    );
    const refresh = overview.indexOf("const refreshSyncs = useCallback(");
    assert.ok(refresh >= 0);
    const superseded = overview.indexOf(
        'if (epoch !== syncsEpochRef.current) return "epoch-stale";',
        refresh,
    );
    const failure = overview.indexOf("} catch {", refresh);
    assert.ok(superseded > refresh && failure > superseded);
    // Seq-superseded exits (success list and failure) report
    // "stale" so the jump waits out the newer refresh instead of
    // settling authoritatively on it; an epoch move (history
    // cleared underneath) reports "epoch-stale" distinctly.
    // Only the current refresh reports what its own response saw
    // ("ok"/"empty", or "error" on failure).
    const successSlice = overview.slice(superseded, failure);
    assert.match(successSlice, /return "stale";/);
    assert.equal(
        successSlice.match(/return records\.length > 0 \? "ok" : "empty";/g)?.length,
        1,
    );
    // The stale exit precedes any state/mirror write from the
    // superseded response.
    assert.ok(
        successSlice.indexOf('return "stale";') <
            successSlice.indexOf("recordsExistRef.current = records.length > 0;"),
    );
    assert.ok(
        successSlice.indexOf('return "stale";') <
            successSlice.indexOf('return records.length > 0 ? "ok" : "empty";'),
    );
    const refreshEnd = overview.indexOf("[applyRevealSettlement],", failure);
    assert.ok(refreshEnd > failure);
    const failureSlice = overview.slice(failure, refreshEnd);
    // Superseded failure exits as "stale" before any reveal
    // settlement; only the current refresh settles the pending
    // reveal / transient override and reports "error".
    assert.match(
        failureSlice,
        /if \(!syncsSeqRef\.current\.isCurrent\(seq\)\) return "stale";/,
    );
    assert.match(failureSlice, /return "epoch-stale";/);
    // The jump waits out the superseding refresh on "stale"
    // rather than consuming itself as an authoritative failure.
    const jumpWait = overview.indexOf('while (refreshed === "stale")', refreshEnd);
    assert.ok(jumpWait > refreshEnd);
    assert.ok(
        overview.indexOf("await latest;", jumpWait) > jumpWait,
        "stale jump awaits the latest refresh",
    );
    assert.ok(
        failureSlice.indexOf('return "stale";') <
            failureSlice.indexOf("applyRevealSettlement("),
    );
    assert.match(failureSlice, /return "error";/);
});

test("wiring: abandoned moved curtain drags suppress the trailing click", () => {
    const overview = readFileSync(
        new URL("./pages/Overview.tsx", import.meta.url),
        "utf8",
    );
    // suppressNextClick is defined before cancelCurtainDrags so
    // the cancel path can use it (it only touches refs).
    const suppressDef = overview.indexOf("const suppressNextClick = useCallback(");
    const cancel = overview.indexOf("const cancelCurtainDrags = useCallback(");
    assert.ok(suppressDef >= 0 && cancel > suppressDef);
    assert.equal(overview.match(/const suppressNextClick/g)?.length, 1);
    // Cancel path: moved drags suppress before settling.
    const cancelSuppress = overview.indexOf("if (moved) suppressNextClick();", cancel);
    const cancelSettle = overview.indexOf("settleCurtain(target, true);", cancel);
    assert.ok(cancelSuppress > cancel && cancelSettle > cancelSuppress);
    // Passive effect cleanup (dependency flip / unmount mid-drag)
    // suppresses the same way.
    const cleanup = overview.indexOf('window.removeEventListener("blur", onBlur);');
    assert.ok(cleanup > cancel);
    const cleanupSuppress = overview.indexOf("if (moved) suppressNextClick();", cleanup);
    const cleanupSettle = overview.indexOf("settleCurtain(target, true);", cleanup);
    assert.ok(cleanupSuppress > cleanup && cleanupSettle > cleanupSuppress);
});

test("wiring: Logs clear reloads the tail page; init failure retries", () => {
    const logs = readFileSync(new URL("./pages/Logs.tsx", import.meta.url), "utf8");
    // Clear success: full reset (uninitialized) plus a nonce bump
    // that restarts the init effect, instead of zeroed cursors
    // under a still-initialized poll.
    const clearLog = logs.indexOf("const clearLog = useCallback(");
    const clearReset = logs.indexOf("resetLogBuffer();", clearLog);
    const nonceBump = logs.indexOf("setReloadNonce((nonce) => nonce + 1);", clearLog);
    assert.ok(clearLog >= 0 && clearReset > clearLog && nonceBump > clearReset);
    assert.doesNotMatch(
        logs.slice(clearLog, nonceBump),
        /posRef\.current = 0;|oldestRef\.current = 0;/,
    );
    // The nonce is an init-effect dependency, so the tail page
    // reloads with fresh cursors after a clear.
    assert.match(logs, /const \[reloadNonce, setReloadNonce\] = useState\(0\);/);
    const initEffect = logs.indexOf("let live = true;");
    assert.ok(initEffect >= 0);
    assert.match(logs.slice(initEffect), /reloadNonce,\s*onLogActivity,\s*\]\);/);
    // Init tail failure counts idle and returns; the tick's
    // finally schedules the next tick with backoff while live,
    // so the tail page retries instead of the poll staying
    // gated off forever.
    const tailInvoke = logs.indexOf('invoke<TailResponse>("tail_log"', initEffect);
    const idleCount = logs.indexOf("idleStreak += 1;", tailInvoke);
    const retrySchedule = logs.indexOf(
        "schedule(nextLogPollDelayMs(idleStreak));",
        idleCount,
    );
    assert.ok(tailInvoke > initEffect && idleCount > tailInvoke);
    assert.ok(retrySchedule > idleCount);
    assert.match(logs, /while \(live && !initializedRef\.current\)/);
});

test("wiring: update install holds the whole registry, buttons render it", () => {
    const configGates = readFileSync(
        new URL("./pages/configGates.ts", import.meta.url),
        "utf8",
    );
    const app = readFileSync(new URL("./App.tsx", import.meta.url), "utf8");
    const settings = readSettingsSource();
    // Registered in the same registry restart/restore/reset
    // acquire whole, in the module both sides import.
    assert.match(
        configGates,
        /export const updateGate = sharedGateFor\(configGateRegistry, "update-install"\);/,
    );
    assert.match(
        app,
        /import \{ configGateRegistry, serviceGate, updateGate \} from "\.\/pages\/configGates";/,
    );
    // Handler authority: synchronous acquire-all (no snapshot
    // reload owed) before the install invoke, refusal toasts the
    // existing in-progress key, release-all on error and on
    // non-exiting completion, held through the exiting handoff.
    // Holding only updateGate would exclude restart/restore/
    // reset but let a scalar patch, gated writer, or service
    // toggle start mid-install.
    const install = app.indexOf("const startInstallUpdate = useCallback(");
    assert.ok(install >= 0);
    const acquire = app.indexOf("tryAcquireAllSharedGates(", install);
    assert.match(
        app.slice(acquire, acquire + 200),
        /configGateRegistry\.gates\.values\(\),\s*\{ reloadOnSettle: false \}/,
    );
    const invokeInstall = app.indexOf(
        'invoke<boolean>("download_and_apply_update"',
        install,
    );
    assert.ok(acquire > install && invokeInstall > acquire);
    assert.match(
        app.slice(acquire, invokeInstall),
        /addToast\(t\("cfg_write_in_progress"\), true\);/,
    );
    const installSlice = app.slice(install, app.indexOf("const updateInstall", install));
    assert.doesNotMatch(installSlice, /tryAcquireSharedGate\(updateGate/);
    assert.doesNotMatch(installSlice, /releaseSharedGate\(updateGate\);/);
    // Exactly one release, in `finally` behind the exiting
    // check: per-branch releases let an exception in error
    // mapping/toast/setters wedge the whole registry.
    assert.equal(installSlice.match(/releaseAllSharedGates\(heldGates\);/g)?.length, 1);
    assert.match(
        installSlice,
        /\} finally \{\s*if \(!exiting\) \{[\s\S]*?releaseAllSharedGates\(heldGates\);/,
    );
    // Rendered twins: banner button subscribes like serviceGate;
    // Settings button uses the shared-gate hook.
    assert.match(app, /subscribeSharedGate\(updateGate, listener\)/);
    assert.match(app, /isSharedGateBlocked\(updateGate\)/);
    assert.match(app, /className="update-banner-btn"\s*disabled=\{updateGateBusy\}/);
    assert.match(settings, /const updateGateBusy = useSharedGateBusy\(updateGate\);/);
    assert.match(
        settings,
        /className="update-result-install"\s*disabled=\{updateGateBusy\}/,
    );
});

test("wiring: curtain pull claims its own touch drags", () => {
    const css = readFileSync(new URL("./styles/global.css", import.meta.url), "utf8");
    // The pull sits outside .ov-curtain (which carries
    // touch-action: none), so without its own declaration a
    // touch/pen drag on it is claimed as scrolling and the
    // drag dies on pointercancel.
    const pull = css.indexOf(".curtain-pull {");
    assert.ok(pull >= 0);
    assert.match(css.slice(pull, css.indexOf("}", pull)), /touch-action: none;/);
});

test("wiring: sync-notify jump reaches Settings from the Overview entry", () => {
    const app = readFileSync(new URL("./App.tsx", import.meta.url), "utf8");
    // The highlight in SyncRecordsSection is dead code unless App
    // both issues the seq intent (landing on sync/records) and
    // passes it through Settings; upstream's coachmark trigger
    // is excluded locally, so the Overview entry is the source.
    assert.match(app, /onOpenSyncNotify=\{handleOpenSyncNotify\}/);
    assert.match(app, /pendingSyncNotifyJump=\{syncNotifyJump\}/);
    assert.match(app, /onConsumeSyncNotifyJump=\{\s*handleConsumeSyncNotifyJump\s*\}/);
    const handler = app.indexOf("const handleOpenSyncNotify");
    assert.ok(handler >= 0);
    const handlerSlice = app.slice(handler, app.indexOf("}, []);", handler));
    assert.match(handlerSlice, /setSection\("sync"\)/);
    assert.match(handlerSlice, /sync: "records"/);
    assert.match(handlerSlice, /setSyncNotifyJump\(\{ seq \}\)/);
});

test("wiring: Trakt reports interface-busy; every native dialog arms regain suppression", () => {
    const trakt = readFileSync(
        new URL("./pages/settings/TraktSection.tsx", import.meta.url),
        "utf8",
    );
    // Device-code wait / test / switch / credential save must
    // block focused-idle low memory like Bangumi/Config/System.
    assert.match(
        trakt,
        /useReportInterfaceBusy\(\s*starting \|\|\s*awaiting \|\|\s*testing \|\|\s*switching/,
    );
    // Every native file/folder dialog arms the one-shot
    // focus-regain suppression before opening, so its close
    // regain cannot condemn unrelated in-flight derivations:
    // config import, custom icon, Logs mpv pick, Bangumi
    // export (plus the pre-existing import/player/download).
    const dialogs: Array<[string, string]> = [
        ["./pages/settings/ConfigSection.tsx", "openDialog({"],
        ["./pages/settings/rows.tsx", '"pick_custom_app_icon"'],
        ["./pages/Logs.tsx", "await open({"],
        ["./pages/settings/BangumiSection.tsx", '"export_bangumi_map"'],
        ["./pages/settings/BangumiSection.tsx", '"import_bangumi_map"'],
        ["./pages/settings/rows.tsx", '"pick_player_path"'],
        ["./pages/settings/NetworkSection.tsx", '"pick_folder"'],
    ];
    for (const [file, marker] of dialogs) {
        const src = readFileSync(new URL(file, import.meta.url), "utf8");
        const at = src.indexOf(marker);
        assert.ok(at >= 0, `${file}: ${marker} present`);
        const arm = src.lastIndexOf("suppressNextFocusRegainStale()", at);
        assert.ok(arm >= 0 && at - arm < 600, `${file}: ${marker} armed before dialog`);
    }
});
