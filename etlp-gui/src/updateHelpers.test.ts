// The automatic update check moved to the backend
// (`run_startup_update_check`: 120s delay, `gui.check_update` gate,
// 6-hour cooldown stamp in the data directory). The frontend keeps no
// cooldown state: App renders the backend result via
// `get_startup_update` / `update-available`, and Settings runs manual
// checks through the `check_update` command. These tests pin the
// surviving helper (`mapUpdateError`) and that wiring, so re-adding a
// frontend localStorage cooldown (which nothing would read) or
// dropping the backend-result rendering turns red.
// Run with: npm test
//
// Recorded accepted residual: the wiring assertions below read source text
// and match regexes, so formatting, renames, or equivalent refactors can
// false-fail them, and a match does not prove the invoke runs at runtime.
// That brittleness is the accepted guardrail cost for pinning the wiring
// without a component-test harness mocking invoke; replace with runtime
// component tests if such a harness is ever added.
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { test } from "node:test";

import { mapUpdateError } from "./updateHelpers.ts";
import type { T } from "./i18n/index.ts";

const t = ((key: string) => key) as T;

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

test("mapUpdateError maps known backend errors, passes others through", () => {
    assert.equal(
        mapUpdateError(new Error("update already in progress"), t),
        "ov_update_in_progress",
    );
    assert.equal(
        mapUpdateError("check update: github rate limited", t),
        "ov_update_rate_limited",
    );
    assert.equal(
        mapUpdateError("update checksum mismatch: expected x", t),
        "ov_update_checksum_mismatch",
    );
    assert.equal(mapUpdateError(new Error("network unreachable"), t), null);
});

test("auto-update wiring stays in the backend, no frontend cooldown", () => {
    const helpers = readFileSync(new URL("./updateHelpers.ts", import.meta.url), "utf8");
    assert.doesNotMatch(helpers, /localStorage/);
    assert.doesNotMatch(
        helpers,
        /runAutoUpdateCheck|runManualUpdateCheck|recordAutoUpdateCheckNow|isAutoUpdateCooldownActive/,
    );

    const app = readFileSync(new URL("./App.tsx", import.meta.url), "utf8");
    // Backend startup-check result: stored value + live event.
    assert.match(app, /"get_startup_update"/);
    assert.match(app, /"update-available"/);
    assert.doesNotMatch(app, /runAutoUpdateCheck|recordAutoUpdateCheckNow/);

    const settings = readSettingsSource();
    // Manual check is a plain backend invoke.
    assert.match(settings, /invoke<UpdateInfo>\("check_update"\)/);
    assert.doesNotMatch(settings, /runManualUpdateCheck|recordAutoUpdateCheckNow/);
});
