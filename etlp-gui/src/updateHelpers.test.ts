// Auto-update cooldown recording: a check attempt records the
// timestamp on success and on failure/rate-limit alike (callers in
// App.tsx / Settings.tsx invoke recordAutoUpdateCheckNow in both
// paths), so a restart does not immediately re-hit GitHub.
// Run with: npm test
import assert from "node:assert/strict";
import { test } from "node:test";

const store = new Map<string, string>();
(globalThis as { localStorage?: unknown }).localStorage = {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => {
        store.set(k, v);
    },
};

const { recordAutoUpdateCheckNow, isAutoUpdateCooldownActive } =
    await import("./updateHelpers.ts");

test("recorded check activates the cooldown", () => {
    store.clear();
    assert.equal(isAutoUpdateCooldownActive(), false);
    recordAutoUpdateCheckNow();
    assert.equal(isAutoUpdateCooldownActive(), true);
    // Six hours later the cooldown has expired.
    assert.equal(isAutoUpdateCooldownActive(Date.now() + 6 * 60 * 60 * 1000 + 1), false);
});

test("cooldown survives a simulated restart (persisted timestamp)", () => {
    store.clear();
    recordAutoUpdateCheckNow();
    const raw = store.get("etlp-update-last-auto-check");
    assert.ok(raw && Number(raw) > 0);
    assert.equal(isAutoUpdateCooldownActive(), true);
});

// ── Call-site orchestration (v7 review P2: helper-only tests were
// false-green — deleting the App/Settings failure-path record kept
// them passing). These pin the decision logic the call sites route
// through, plus the wiring itself. ──
import { readFileSync } from "node:fs";

const { runAutoUpdateCheck, runManualUpdateCheck } = await import("./updateHelpers.ts");

function recorder() {
    let calls = 0;
    return {
        record: () => {
            calls += 1;
        },
        calls: () => calls,
    };
}

test("manual check records cooldown on success and on failure", async () => {
    const ok = recorder();
    assert.equal(await runManualUpdateCheck(async () => "info", ok.record), "info");
    assert.equal(ok.calls(), 1);

    const bad = recorder();
    await assert.rejects(
        runManualUpdateCheck(async () => {
            throw new Error("github rate limited");
        }, bad.record),
        /rate limited/,
    );
    assert.equal(bad.calls(), 1);
});

test("manual check default record writes the real cooldown", async () => {
    // Production call sites pass no record and rely on the default
    // (recordAutoUpdateCheckNow). Pin it end-to-end against the
    // store: replacing the default with a no-op must turn this red,
    // otherwise the cooldown silently never persists.
    store.clear();
    assert.equal(isAutoUpdateCooldownActive(), false);
    assert.equal(await runManualUpdateCheck(async () => "info"), "info");
    assert.equal(isAutoUpdateCooldownActive(), true);

    store.clear();
    assert.equal(isAutoUpdateCooldownActive(), false);
    await assert.rejects(
        runManualUpdateCheck(async () => {
            throw new Error("github rate limited");
        }),
        /rate limited/,
    );
    assert.equal(isAutoUpdateCooldownActive(), true);
});

test("auto check records only once a check is attempted", async () => {
    // Success: records once.
    const ok = recorder();
    assert.equal(
        await runAutoUpdateCheck({
            loadConfig: async () => ({ check_update: true }),
            check: async () => "info",
            record: ok.record,
        }),
        "info",
    );
    assert.equal(ok.calls(), 1);

    // Check failure (incl. rate-limit): records once, error propagates.
    const bad = recorder();
    await assert.rejects(
        runAutoUpdateCheck({
            loadConfig: async () => ({ check_update: true }),
            check: async () => {
                throw new Error("github rate limited");
            },
            record: bad.record,
        }),
        /rate limited/,
    );
    assert.equal(bad.calls(), 1);

    // Config-read failure: no record, check never runs — the next
    // launch must still get its check.
    const cfgBad = recorder();
    let checkRan = false;
    await assert.rejects(
        runAutoUpdateCheck({
            loadConfig: async () => {
                throw new Error("config unreadable");
            },
            check: async () => {
                checkRan = true;
                return "info";
            },
            record: cfgBad.record,
        }),
        /config unreadable/,
    );
    assert.equal(cfgBad.calls(), 0);
    assert.equal(checkRan, false);

    // Setting off: no record, no check, null result.
    const off = recorder();
    assert.equal(
        await runAutoUpdateCheck({
            loadConfig: async () => ({ check_update: false }),
            check: async () => {
                checkRan = true;
                return "info";
            },
            record: off.record,
        }),
        null,
    );
    assert.equal(off.calls(), 0);
    assert.equal(checkRan, false);
});

test("App/Settings call sites route through the cooldown helpers", () => {
    // Wiring pin: reverting a call site to a bare invoke (dropping
    // the failure-path cooldown record) must turn this red.
    const app = readFileSync(new URL("./App.tsx", import.meta.url), "utf8");
    assert.match(app, /runAutoUpdateCheck\(\{/);
    assert.doesNotMatch(app, /recordAutoUpdateCheckNow\(\)/);
    const settings = readFileSync(
        new URL("./pages/Settings.tsx", import.meta.url),
        "utf8",
    );
    assert.match(settings, /runManualUpdateCheck\(\(\) =>/);
    assert.doesNotMatch(settings, /recordAutoUpdateCheckNow\(\)/);
});
