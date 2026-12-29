// Regression test for the detail episode picker in
// page.html. Run by the lint.sh web suite (which already
// requires node); the Rust CI has no node, so also run by
// hand after touching the picker code:
//
//   node scripts/test-episode-picker.js
//
// The picker reuses the roster loaded for the selected
// season tab (zero added requests), so its guard is what
// keeps a previous season's or a previous detail visit's
// list from being shown/opened while the new one loads:
// a stale render seq or a season tab switched away from
// must reject the ctx. Tile rendering must prefer the
// visible rows' played state over the roster payload and
// escape episode names/ids. It extracts the shipped pure
// helpers from page.html, so it tests the shipped logic,
// not a copy. Layout/overflow still need a browser.
const fs = require("fs");
const path = require("path");
const assert = require("assert");

const html = fs.readFileSync(path.join(__dirname, "..",
  "crates/etlp-server/src/routes/page.html"), "utf8");
// Syntax-check every inline script block.
for (const m of html.matchAll(/<script>([\s\S]*?)<\/script>/g))
  new Function(m[1]);
const start = html.indexOf("function episodePickerCtxUsable");
const end = html.indexOf("async function refreshDetailPlayed");
if (start < 0 || end < 0 || end <= start)
  throw new Error("extract failed");
// esc is a page global the tile renderer closes over; use
// the same escaping contract as the page.
const esc = s => String(s ?? "").replace(/[&<>"']/g,
  c => ({"&": "&amp;", "<": "&lt;", ">": "&gt;",
         '"': "&quot;", "'": "&#39;"}[c]));
eval(html.slice(start, end));

// --- ctx guard ---
const ctx = {seriesId: "s1", seasonId: "season2",
             server: "srv", seq: 7, eps: [{Id: "e1"}]};
const want = {page: "detail", seq: 7, seriesId: "s1",
              server: "srv", seasonId: "season2"};
assert.strictEqual(episodePickerCtxUsable(ctx, want), true);
// Re-entered detail / load in flight: stale seq rejected.
assert.strictEqual(episodePickerCtxUsable(ctx,
  {...want, seq: 8}), false);
// Season tab switched, new roster not landed yet.
assert.strictEqual(episodePickerCtxUsable(ctx,
  {...want, seasonId: "season3"}), false);
// Wrong series/server/page, missing roster.
assert.strictEqual(episodePickerCtxUsable(ctx,
  {...want, seriesId: "s2"}), false);
assert.strictEqual(episodePickerCtxUsable(ctx,
  {...want, server: "other"}), false);
assert.strictEqual(episodePickerCtxUsable(ctx,
  {...want, page: "home"}), false);
assert.strictEqual(episodePickerCtxUsable(
  {...ctx, eps: null}, want), false);
assert.strictEqual(episodePickerCtxUsable(null, want), false);
// No active tab (seasons not rendered): seq+series+server
// still gate; a matching ctx is usable.
assert.strictEqual(episodePickerCtxUsable(ctx,
  {...want, seasonId: null}), true);
// Null server matches null server only.
assert.strictEqual(episodePickerCtxUsable(
  {...ctx, server: null}, {...want, server: null}), true);
assert.strictEqual(episodePickerCtxUsable(
  {...ctx, server: null}, want), false);

// --- playable filter ---
const eps = [
  {Id: "e1", IndexNumber: 1, Name: "One",
   UserData: {Played: true}},
  {Id: "e2", IndexNumber: 2, Name: "Two"},
  {Id: "e3", IndexNumber: 3, IsMissing: true},
  {Id: "e4", IndexNumber: 4, LocationType: "Virtual"},
  {Id: "", IndexNumber: 5},
  {Id: "e6", IndexNumber: 6, Type: "Movie"},
];
assert.deepStrictEqual(
  episodePickerPlayable(eps).map(e => e.Id), ["e1", "e2"]);

// --- played state: visible row wins over payload ---
const rowPlayed = new Map([["e1", false], ["e2", true]]);
assert.strictEqual(episodePickerPlayed(eps[0], rowPlayed),
  false);  // payload played, row unmarked -> unplayed
assert.strictEqual(episodePickerPlayed(eps[1], rowPlayed),
  true);   // payload unplayed, row marked -> played
assert.strictEqual(episodePickerPlayed(eps[0], new Map()),
  true);   // no row: payload decides

// --- tiles: classes, numbering, escaping ---
const tricky = [{Id: 'e"><script>', IndexNumber: "<7>",
                 Name: 'A & "B" <C>', UserData: {}}];
const tiles = episodePickerTilesHtml(
  [...episodePickerPlayable(eps), ...tricky],
  rowPlayed, "e2");
assert.ok(tiles.includes('data-id="e1"'));
assert.ok(!/data-id="e1"[^>]*played/.test(tiles),
  "row-unmarked tile must not carry .played");
assert.ok(/data-id="e2"\s+class="current played"/.test(tiles),
  "current + row-played tile classes");
assert.ok(tiles.includes('data-id="e&quot;&gt;&lt;script&gt;"'),
  "id escaped");
assert.ok(tiles.includes("&lt;7&gt;"), "index escaped");
assert.ok(tiles.includes("A &amp; &quot;B&quot; &lt;C&gt;"),
  "name escaped");
assert.ok(!tiles.includes("<script>"), "no raw markup injected");
// Missing IndexNumber falls back to position.
const noIndex = episodePickerTilesHtml(
  [{Id: "x1"}, {Id: "x2"}], new Map(), "");
assert.ok(noIndex.includes(">1</button>") &&
          noIndex.includes(">2</button>"));
// No current episode (series detail, nothing selected
// yet): no tile is highlighted, not even the first
// unplayed one.
assert.ok(!noIndex.includes("current"),
  "empty currentId highlights nothing");
const seriesTiles = episodePickerTilesHtml(
  episodePickerPlayable(eps), new Map(), "");
assert.ok(!seriesTiles.includes("current"),
  "series detail highlights no episode before selection");

// --- refresh call order (source-level) ---
// The open panel reads the rows' played state, so
// refreshDetailPlayed must refresh it only after manual
// toggles have been replayed onto the rows; refreshing
// right after applyEpisodePlayedRows renders stale state
// that nothing later corrects.
const refreshStart = html.indexOf(
  "async function refreshDetailPlayed");
const refreshEnd = html.indexOf("let currentPage", refreshStart);
assert.ok(refreshStart >= 0 && refreshEnd > refreshStart,
  "refreshDetailPlayed extract failed");
const refreshSrc = html.slice(refreshStart, refreshEnd);
const order = ["applyEpisodePlayedRows(rows, eps)",
               "applyPlayedToggles(rows,",
               "replayDetailPlayedToggles(toggleMark)",
               "episodePickerRefresh(ctx)"]
  .map(token => refreshSrc.indexOf(token));
assert.ok(order.every(i => i >= 0),
  "refreshDetailPlayed call sites present: " + order);
assert.ok(order.every((v, i) => i === 0 || order[i - 1] < v),
  "picker refresh runs after toggle replay: " + order);
assert.strictEqual(
  refreshSrc.split("episodePickerRefresh(ctx)").length - 1, 1,
  "exactly one picker refresh call in refreshDetailPlayed");
// Panel scroll survives a tile rebuild, and an unplayable
// roster clears/closes the open panel instead of leaving
// stale tiles live.
assert.ok(html.includes("const scrollTop = panel.scrollTop;") &&
          html.includes("panel.scrollTop = scrollTop;"),
  "panel scrollTop preserved across tile rebuild");
assert.ok(html.includes("if (renderTiles() === null)"),
  "refresh handles unplayable roster");

// --- tile click opens detail, does not play (source-level) ---
// A tile behaves like the episode row below it: openItem
// to that episode's detail page, server-bound to the
// roster's server. It must not take the direct-play path.
// History replace (pushNav="replace") deliberately
// matches the row click: selecting several episodes swaps
// the current detail entry instead of stacking, so Back
// exits the detail pages in one step (to home when the
// series was entered from home), never episode by episode.
const tilesStart = html.indexOf("const renderTiles = () => {");
const tilesEnd = html.indexOf("episodePickerRefresh = ctx => {",
  tilesStart);
assert.ok(tilesStart >= 0 && tilesEnd > tilesStart,
  "renderTiles extract failed");
const tilesSrc = html.slice(tilesStart, tilesEnd);
assert.ok(/openItem\s*\(\s*tile\.dataset\.id\s*,\s*"Episode"\s*,\s*"replace"\s*,/
  .test(tilesSrc),
  "tile click opens episode detail like the row click");
assert.ok(!tilesSrc.includes("playFromCard"),
  "tile click must not direct-play");
// Highlight only the actual current episode: a series
// detail passes no current id (nothing selected yet);
// an episode detail passes its own id. The first
// unplayed episode must not be pre-highlighted.
assert.ok(/const currentId = isSeries \? "" : String\(item\.Id\);/
  .test(tilesSrc),
  "series detail highlights nothing, episode detail its own id");
assert.ok(!tilesSrc.includes("playable.find"),
  "no first-unplayed pre-highlight");

// --- episode navigation replaces, never stacks ---
// The episode row click must use the same replace mode,
// and openItem must replaceState only after the fetch
// succeeds (a failed open keeps the current detail entry)
// while true still pushes and false (popstate) is inert.
assert.ok(/openItem\s*\(\s*el\.dataset\.id\s*,\s*"Episode"\s*,\s*"replace"\s*,/
  .test(html),
  "episode row click replaces detail history entry");
const openStart = html.indexOf("async function openItem");
const openEnd = html.indexOf("function versionLabel", openStart);
assert.ok(openStart >= 0 && openEnd > openStart,
  "openItem extract failed");
const openSrc = html.slice(openStart, openEnd);
assert.ok(openSrc.includes("if (pushNav === true)"),
  "openItem pushes only for pushNav=true, not \"replace\"");
const fetchAt = openSrc.indexOf('await api("item?id="');
const replaceAt = openSrc.indexOf('pushNav === "replace"');
assert.ok(fetchAt >= 0 && replaceAt > fetchAt,
  "replace happens after successful fetch");
assert.ok(openSrc.includes("replaceHistory({kind: \"detail\""),
  "replace writes a detail history entry");

// --- legacy duplicate rows: hand-pick signal ---
// One episode number listed per version: choosing a
// duplicate row/tile (or right-click playing it) is a
// hand pick, so later episodes follow that version
// instead of re-applying version_prefer. Derived from
// the loaded roster only.
const dupEps = [
  {Id: "a1", ParentIndexNumber: 1, IndexNumber: 1},
  {Id: "b1", ParentIndexNumber: 1, IndexNumber: 1},
  {Id: "a2", ParentIndexNumber: 1, IndexNumber: 2},
  {Id: "s2e1", ParentIndexNumber: 2, IndexNumber: 1},
  {Id: "miss", ParentIndexNumber: 1, IndexNumber: 2,
   IsMissing: true},
  {Id: "noidx", ParentIndexNumber: 1},
  {Id: "noidx2", ParentIndexNumber: 1},
];
assert.deepStrictEqual(
  [...episodeDuplicateIds(dupEps)].sort(), ["a1", "b1"],
  "only same-season same-number variants are duplicates");
assert.deepStrictEqual([...episodeDuplicateIds([])], []);
assert.deepStrictEqual([...episodeDuplicateIds(null)], []);
const dupTiles = episodePickerTilesHtml(
  episodePickerPlayable(dupEps), new Map(), "",
  episodeDuplicateIds(dupEps));
assert.ok(/data-id="a1" data-duplicate="1"/.test(dupTiles) &&
          /data-id="b1" data-duplicate="1"/.test(dupTiles),
  "duplicate tiles carry the hand-pick mark");
assert.ok(!/data-id="a2" data-duplicate/.test(dupTiles),
  "unique episode tile is not marked");
// Signal plumbing (source-level): row click, tile click
// and context-menu play all forward the duplicate mark;
// openItem keeps it in history and hands it to
// renderDetail; play sends it in the body.
assert.ok(/el\.dataset\.duplicate === "1"/.test(html),
  "episode row click forwards duplicate hand pick");
assert.ok(/tile\.dataset\.duplicate === "1"/.test(html),
  "picker tile click forwards duplicate hand pick");
assert.ok(/ctxCard\.dataset\.duplicate === "1"/.test(html),
  "context-menu play forwards duplicate hand pick");
assert.ok(html.includes("handPicked: !!handPicked"),
  "detail history entry keeps the hand pick");
assert.ok(/openItem\(nav\.id, null, false, nav\.server \|\| null,\s*!!nav\.handPicked\)/
  .test(html), "popstate replay restores the hand pick");
assert.ok(html.includes("handPicked === undefined ? null : !!handPicked"),
  "play forwards the three-state hand-pick signal");
assert.ok(/play\(next\.Id,[\s\S]{0,120}undefined, false\)/.test(html),
  "series NextUp sends explicit default-start false");
assert.ok(html.includes("c.handPicked ? true : undefined"),
  "detail play leaves unknown entries to backend duplicate detection");
assert.ok(html.includes(
  "handPicked: entryHandPicked || versionTouched"),
  "detail choice merges entry and picker hand picks");

console.log("episode picker tests passed");
