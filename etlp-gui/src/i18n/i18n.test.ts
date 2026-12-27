// Run with: npm test
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { test } from "node:test";

import { interpolate } from "./interpolate.ts";

test("interpolate: $-sequences in values are inserted literally", () => {
    // As a replacement string, $& would re-insert the matched "{target}",
    // $' / $` the text after / before it, and $1 a capture group. Titles
    // containing them must survive verbatim.
    const template = "Search Bangumi for {target}!";
    for (const target of ["A $& B", "A $' B", "A $` B", "A $1 B", "$$"]) {
        assert.equal(interpolate(template, { target }), `Search Bangumi for ${target}!`);
    }
});

test("interpolate: plain substitution, numbers, and no-vars passthrough", () => {
    assert.equal(interpolate("{count} eps", { count: 3 }), "3 eps");
    assert.equal(interpolate("no placeholders"), "no placeholders");
    assert.equal(interpolate("{target}", {}), "{target}");
});

// Every locale overrides the recent-sync pill keys with its own
// translation. A dropped key would silently inherit zh-CN (locale
// files spread zhCN), and a dropped/duplicated {target} would leave
// the search pill's accessible name without (or with a repeated)
// title, since makeT only substitutes the first occurrence. Guard
// the source of all 20 locale files, not the merged objects (a
// missing override would inherit zh-CN's value and pass).
const guardedKeys: { key: string; placeholders: number }[] = [
    { key: "ov_recent_sync_search_bangumi", placeholders: 1 },
    { key: "ov_recent_sync_open_link_tip", placeholders: 0 },
];

test("locales: recent-sync pill keys defined per file with placeholders", () => {
    const dir = new URL(".", import.meta.url);
    const localeFiles = readdirSync(dir)
        .filter(
            (name) =>
                name.endsWith(".ts") &&
                name !== "index.ts" &&
                name !== "interpolate.ts" &&
                !name.endsWith(".test.ts"),
        )
        .sort();
    assert.equal(localeFiles.length, 20, localeFiles.join(", "));
    for (const name of localeFiles) {
        const source = readFileSync(new URL(name, dir), "utf8");
        for (const { key, placeholders } of guardedKeys) {
            const entries = [
                ...source.matchAll(
                    new RegExp(`${key}:\\s*(["'])((?:\\\\.|(?!\\1).)*)\\1`, "g"),
                ),
            ];
            assert.equal(entries.length, 1, `${name}: ${key} defined once`);
            const found = entries[0][2].split("{target}").length - 1;
            assert.equal(
                found,
                placeholders,
                `${name}: ${key} has ${placeholders} {target}`,
            );
        }
    }
});
