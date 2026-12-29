// Regression test for the local selector's played-toggle
// sync in page.html. Run by the lint.sh web suite (which
// already requires node); the Rust CI has no node, so also
// run by hand after touching the toggle code:
//
//   node scripts/test-played-toggle.js
//
// A mark/unmark issued anywhere (context menu on a poster
// or episode row, detail mark button) must sync the visible
// episode rows and the detail button when the request lands,
// even if the user navigated into the detail page while it
// was in flight; an episodes fetch that started before the
// toggle landed replays it onto the rows it renders, while
// a fetch started after it reads fresh data and replays
// none. It extracts the shipped toggle code from page.html
// and drives it with a fake episode list, so it tests the
// shipped logic, not a copy. Real layout and the actual
// request timing still need a browser.
const fs = require("fs");
const path = require("path");

const html = fs.readFileSync(path.join(__dirname, "..",
  "crates/etlp-server/src/routes/page.html"), "utf8");
// Syntax-check every inline script block.
for (const m of html.matchAll(/<script>([\s\S]*?)<\/script>/g))
  new Function(m[1]);
const start = html.indexOf("let playedToggleSeq");
const end = html.indexOf("let currentPage");
if (start < 0 || end < 0) throw new Error("extract failed");
// var, not let/const, so the eval below leaks the toggle
// state into this scope for the assertions to drive.
const src = html.slice(start, end)
  .replace("let playedToggleSeq", "var playedToggleSeq")
  .replace("const playedToggles", "var playedToggles")
  .replace("let detailPlayedSync", "var detailPlayedSync")
  .replace("let playedVersion", "var playedVersion")
  .replace("let detailEpisodesCtx", "var detailEpisodesCtx")
  .replace("let detailPlayedRefreshSeq",
           "var detailPlayedRefreshSeq");

// Fake episode list: rows are plain objects with a dataset,
// the list answers querySelectorAll(".episode") with them.
let list = null;
const document = {getElementById: id =>
  id === "episodeList" ? list : null};
function makeList(seriesId, ids, played) {
  const rows = ids.map(id =>
    ({dataset: {id: String(id), played: played ? "1" : ""}}));
  return {dataset: {seriesId: String(seriesId)}, rows,
          querySelectorAll: () => rows};
}
const playedOf = l => l.rows.map(r => r.dataset.played);
// Stubs for the poll-refresh code extracted with the toggle
// slice: page globals it closes over, driven by the tests.
const esc = s => String(s ?? "").replace(/[&<>"']/g,
  c => ({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;",
         "'":"&#39;"}[c]));
function subText(ep) { return ep.sub || ""; }
let currentPage = "detail";
let renderSeq = 0;
let apiImpl = async () => ({items: []});
const api = (...args) => apiImpl(...args);
const serverQuery = server =>
  server ? "&server=" + encodeURIComponent(server) : "";
// No "use strict": eval must leak the extracted declarations.
eval(src);
const imgStart = html.indexOf("function imgUrl(");
const imgEnd = html.indexOf("function subText(", imgStart);
if (imgStart < 0 || imgEnd < 0) throw new Error("imgUrl extract failed");
eval(html.slice(imgStart, imgEnd));

let passed = 0;
function eq(actual, expected, name) {
  const a = JSON.stringify(actual), e = JSON.stringify(expected);
  if (a !== e) throw new Error(name + ": got " + a + " want " + e);
  passed++; console.log("ok -", name);
}
function reset() {
  playedToggles.length = 0;
  detailPlayedSync = null;
  list = null;
  playedVersion = null;
  detailEpisodesCtx = null;
  detailPlayedRefreshSeq = 0;
  currentPage = "detail";
  renderSeq = 0;
}

// Toggle lands after the detail rows already rendered (the
// mark was issued from the home poster, the user opened the
// detail page while it was in flight): rows sync on landing.
reset();
list = makeList("S1", [1, 2, 3], false);
notePlayedToggle("S1", true, true);
eq(playedOf(list), ["1", "1", "1"],
   "series toggle landing after render syncs all rows");

// The same toggle must not touch another series' list.
reset();
list = makeList("S2", [1, 2, 3], false);
notePlayedToggle("S1", true, true);
eq(playedOf(list), ["", "", ""],
   "series toggle leaves other series rows alone");

// An episode toggle syncs only its own row.
reset();
list = makeList("S1", [1, 2, 3], false);
notePlayedToggle(2, false, true);
eq(playedOf(list), ["", "1", ""],
   "episode toggle syncs only its row");

// Replay onto a fetch that started before the toggle
// landed; a fetch started after it replays none.
reset();
const markBefore = playedToggleSeq;
notePlayedToggle("S1", true, true);
list = makeList("S1", [1, 2], false);
applyPlayedToggles(list.rows, "S1", markBefore);
eq(playedOf(list), ["1", "1"],
   "fetch started before toggle replays it");
list = makeList("S1", [1, 2], false);
applyPlayedToggles(list.rows, "S1", playedToggleSeq);
eq(playedOf(list), ["", ""],
   "fetch started after toggle replays none");

// Replay order: a later episode unmark wins over an
// earlier series mark, even in the same millisecond (the
// ordering key is the sequence number, not a timestamp).
reset();
const mark2 = playedToggleSeq;
notePlayedToggle("S1", true, true);
notePlayedToggle(2, false, false);
list = makeList("S1", [1, 2, 3], false);
applyPlayedToggles(list.rows, "S1", mark2);
eq(playedOf(list), ["1", "", "1"],
   "later episode unmark wins in replay order");

// Detail button sync: exact item match applies both ways.
reset();
let applied = [];
detailPlayedSync = {id: "E9", series: false,
                    apply: p => applied.push(p)};
list = makeList("S1", [9], false);
notePlayedToggle("E9", false, true);
notePlayedToggle("E9", false, false);
eq(applied, [true, false],
   "detail button syncs on exact item toggle");

// Series detail: unmarking one of its episodes unmarks the
// series button; marking one does not mark it.
reset();
applied = [];
detailPlayedSync = {id: "S1", series: true,
                    apply: p => applied.push(p)};
list = makeList("S1", [1, 2], true);
notePlayedToggle(1, false, true);
eq(applied, [], "episode mark does not mark series button");
notePlayedToggle(1, false, false);
eq(applied, [false], "episode unmark unmarks series button");

// An episode unmark in another series' list does not touch
// this series' button.
reset();
applied = [];
detailPlayedSync = {id: "S1", series: true,
                    apply: p => applied.push(p)};
list = makeList("S2", [1], true);
notePlayedToggle(1, false, false);
eq(applied, [], "other series episode unmark ignored");

// A series toggle landing on one of its episodes' detail
// pages syncs that episode's button both ways; another
// series' toggle does not.
reset();
applied = [];
detailPlayedSync = {id: "E9", series: false, seriesId: "S1",
                    apply: p => applied.push(p)};
list = makeList("S1", [9], false);
notePlayedToggle("S1", true, true);
notePlayedToggle("S1", true, false);
notePlayedToggle("S2", true, true);
eq(applied, [true, false],
   "series toggle syncs its episode detail button");

// Series button unmark via the toggle's own seriesId, even
// when the episode is not among the rendered rows (another
// season, or marked from a continue-watching card).
reset();
applied = [];
detailPlayedSync = {id: "S1", series: true, seriesId: "S1",
                    apply: p => applied.push(p)};
list = makeList("S1", [1, 2], true);
notePlayedToggle(99, false, true, "S1");
eq(applied, [], "off-season episode mark does not mark series");
notePlayedToggle(99, false, false, "S1");
eq(applied, [false],
   "off-season episode unmark unmarks series button");
notePlayedToggle(98, false, false, "S2");
eq(applied, [false], "other series episode unmark ignored");

// Detail item fetch race: a toggle landing while the item
// request is in flight has no detailPlayedSync to receive
// it, and the response may predate it. Registration replays
// toggles newer than the mark captured before the fetch.
reset();
list = null;
const fetchMark = playedToggleSeq;
notePlayedToggle("S1", true, true);
applied = [];
detailPlayedSync = {id: "S1", series: true, seriesId: "S1",
                    apply: p => applied.push(p)};
replayDetailPlayedToggles(fetchMark);
eq(applied, [true], "toggle during item fetch replays on render");
applied = [];
replayDetailPlayedToggles(playedToggleSeq);
eq(applied, [], "toggle before fetch start does not replay");

// Same race onto an episode detail via its series toggle,
// and an off-season episode unmark onto the series detail.
reset();
list = null;
const fetchMark2 = playedToggleSeq;
notePlayedToggle("S1", true, false);
applied = [];
detailPlayedSync = {id: "E9", series: false, seriesId: "S1",
                    apply: p => applied.push(p)};
replayDetailPlayedToggles(fetchMark2);
eq(applied, [false],
   "series toggle during fetch replays on episode detail");
reset();
list = null;
const fetchMark3 = playedToggleSeq;
notePlayedToggle(99, false, true, "S1");
notePlayedToggle(99, false, false, "S1");
applied = [];
detailPlayedSync = {id: "S1", series: true, seriesId: "S1",
                    apply: p => applied.push(p)};
replayDetailPlayedToggles(fetchMark3);
eq(applied, [false],
   "episode unmark during fetch replays, mark stays indefinite");

// Fallback belonging needs rendered rows: an episode
// toggle without seriesId landing during the item fetch
// cannot match at renderDetail time (no list yet), but the
// second replay after the episode list renders catches it.
reset();
list = null;
const fetchMark4 = playedToggleSeq;
notePlayedToggle(2, false, false);
applied = [];
detailPlayedSync = {id: "S1", series: true, seriesId: "S1",
                    apply: p => applied.push(p)};
replayDetailPlayedToggles(fetchMark4);
eq(applied, [], "fallback cannot match before rows render");
list = makeList("S1", [1, 2], true);
replayDetailPlayedToggles(fetchMark4);
eq(applied, [false], "fallback matches once rows render");
replayDetailPlayedToggles(fetchMark4);
eq(applied, [false, false], "replay range is idempotent");

// Server scoping: item ids are only unique per server, so
// a toggle issued on server A must not sync server B's
// same-id detail button or rows, live or on replay.
reset();
list = makeList("S1", [1, 2], false);
list.dataset.server = "B";
applied = [];
detailPlayedSync = {id: "S1", series: true, seriesId: "S1",
                    server: "B", apply: p => applied.push(p)};
notePlayedToggle("S1", true, true, null, "A");
eq(playedOf(list), ["", ""],
   "other server toggle leaves rows alone");
eq(applied, [], "other server toggle leaves button alone");
notePlayedToggle("S1", true, true, null, "B");
eq(playedOf(list), ["1", "1"], "same server toggle syncs rows");
eq(applied, [true], "same server toggle syncs button");
reset();
list = makeList("S1", [1, 2], false);
const serverMark = playedToggleSeq;
notePlayedToggle("S1", true, true, null, "A");
applyPlayedToggles(list.rows, "S1", serverMark, "B");
eq(playedOf(list), ["", ""],
   "replay skips other server toggles");
applyPlayedToggles(list.rows, "S1", serverMark, "A");
eq(playedOf(list), ["1", "1"], "replay applies same server toggles");
reset();
list = makeList("S1", [1, 2], false);
list.dataset.server = "B";
const detailServerMark = playedToggleSeq;
notePlayedToggle("S1", true, true, null, "A");
applied = [];
detailPlayedSync = {id: "S1", series: true, seriesId: "S1",
                    server: "B", apply: p => applied.push(p)};
replayDetailPlayedToggles(detailServerMark);
eq(applied, [], "detail replay skips other server toggles");
notePlayedToggle("S1", true, false, null, "B");
applied = [];
replayDetailPlayedToggles(detailServerMark);
eq(applied, [false], "detail replay applies same server toggles");

// imgUrl always binds the confirmed server (item._server
// first, then fallback parameter), even if it matches the
// tab's state.server, so cross-tab switches never redirect
// images to another active server.
eq(imgUrl({Id: "x1", ImageTags: {Primary: "t1"}}, "Primary", "A"),
   "/local/img?item=x1&type=Primary&tag=t1&server=A",
   "imgUrl binds fallback server");
eq(imgUrl({Id: "x1", _server: "B", ImageTags: {Primary: "t1"}}, "Primary", "A"),
   "/local/img?item=x1&type=Primary&tag=t1&server=B",
   "imgUrl prefers item._server");
eq(imgUrl({Id: "x1", ImageTags: {Primary: "t1"}}, "Primary", null),
   "/local/img?item=x1&type=Primary&tag=t1",
   "imgUrl omits server when unknown");

// Capture timing in the context-menu handler cannot be
// driven by the extracted pure functions, so pin it at the
// source level: the series id must come from the captured
// card before any await, never from whichever episode list
// is showing when the response lands (that list may belong
// to another series by then), and episode rows must carry
// data-series like poster cards.
const ctxStart = html.indexOf('$("ctxPlayed").addEventListener');
const ctxEnd = html.indexOf('$("ctxFav").addEventListener', ctxStart);
if (ctxStart < 0 || ctxEnd < 0) throw new Error("ctx extract failed");
const ctxSrc = html.slice(ctxStart, ctxEnd);
eq(ctxSrc.includes('document.getElementById("episodeList")'),
   false, "ctxPlayed never reads the current episode list");
eq(ctxSrc.indexOf("const seriesId") >= 0 &&
   ctxSrc.indexOf("const seriesId") <
     ctxSrc.indexOf("await ensureServer"),
   true, "ctxPlayed captures seriesId before awaiting");
eq(html.includes('data-series="${esc(seriesId)}"'), true,
   "episode rows carry data-series");
eq(html.includes('!card.classList.contains("episode") &&'),
   true, "episode rows skip the favorite label fetch");
eq(ctxSrc.indexOf("const played") >= 0 &&
   ctxSrc.indexOf("const played") <
     ctxSrc.indexOf("await ensureServer"),
   true, "ctxPlayed captures direction before awaiting");
const openSrc = html.slice(html.indexOf("async function openItem"),
                           html.indexOf("function versionLabel"));
eq(openSrc.indexOf("const toggleMark = playedToggleSeq") >= 0 &&
   openSrc.indexOf("const toggleMark = playedToggleSeq") <
     openSrc.indexOf('api("item?id="'),
   true, "openItem marks toggle seq before the item fetch");
const seasonsSrc = html.slice(
  html.indexOf("async function renderSeasons"),
  html.indexOf("// Two extra poster rows"));
eq(seasonsSrc.indexOf("applyPlayedToggles(rows") >= 0 &&
   seasonsSrc.indexOf("applyPlayedToggles(rows") <
     seasonsSrc.indexOf(
       "replayDetailPlayedToggles(detailToggleMark)"),
   true, "episode render replays detail toggles after rows");
// Wiring: success callbacks must actually record the toggle
// with the captured card/series/server, not the reassigned
// global or nothing at all.
eq(ctxSrc.includes("notePlayedToggle(card.dataset.id"), true,
   "ctxPlayed records toggle for the captured card");
eq(ctxSrc.includes("notePlayedToggle(ctxCard"), false,
   "ctxPlayed never records toggle for the global card");
eq(ctxSrc.includes("seriesId, server)"), true,
   "ctxPlayed passes captured seriesId and server");
const detailSrc = html.slice(html.indexOf("function renderDetail"),
                             html.indexOf("async function renderSeasons"));
eq(detailSrc.includes("notePlayedToggle(item.Id, isSeries, target"),
   true, "detail button records its toggle");
eq(detailSrc.indexOf("detailPlayedSync = {") >= 0 &&
   detailSrc.indexOf("detailPlayedSync = {") <
     detailSrc.indexOf("replayDetailPlayedToggles(toggleMark)"),
   true, "renderDetail registers sync before replaying");
// Leaving the detail page clears the sync registration at
// every currentDetailId reset site: each reset line must be
// immediately followed by the clear, so a future exit path
// that resets one without the other fails here.
const pageLines = html.split("\n").map(l => l.trim());
const resetSites = pageLines
  .map((l, i) => l === "currentDetailId = null;" ? i : -1)
  .filter(i => i >= 0);
eq(resetSites.length >= 6 &&
   resetSites.every(i =>
     pageLines[i + 1] === "detailPlayedSync = null;"),
   true, "every detail exit clears detailPlayedSync");
// The named server must reach the backend, not just the
// toggle tag, or a racing switch can misdirect the write.
eq(ctxSrc.includes("item_id: card.dataset.id, played, server"),
   true, "ctxPlayed sends its server to the backend");
const ctxFavStart = html.indexOf('$("ctxFav").addEventListener');
const ctxFavEnd = html.indexOf('$("ctxHide").addEventListener', ctxFavStart);
if (ctxFavStart < 0 || ctxFavEnd < 0) throw new Error("ctxFav extract failed");
const ctxFavSrc = html.slice(ctxFavStart, ctxFavEnd);
eq(ctxFavSrc.indexOf("const card = ctxCard") >= 0 &&
   ctxFavSrc.indexOf("const favorite") >= 0 &&
   ctxFavSrc.indexOf("const server") >= 0 &&
   ctxFavSrc.indexOf("const server") < ctxFavSrc.indexOf("await ensureServer") &&
   ctxFavSrc.includes("item_id: targetId, favorite, server") &&
   ctxFavSrc.includes("hideUnfavoritedCard(card)") &&
   !ctxFavSrc.includes("hideUnfavoritedCard(ctxCard)"),
   true, "ctxFav captures target/direction/server before awaiting");
eq((detailSrc.match(/server: detailServer\}\}/g) || []).length, 2,
   "both detail buttons send the detail server to the backend");
// Detail reads bind the same identity: openItem names the
// server and adopts the response's server field, and the
// seasons/episodes chain carries detailServer through.
eq(openSrc.includes("serverQuery(fetchServer)"), true,
   "openItem binds the item fetch to its server");
eq(openSrc.includes("data.server || fetchServer"), true,
   "openItem adopts the response server identity");
eq((seasonsSrc.match(/serverQuery\(seasonsServer\)/g) || []).length, 2,
   "seasons and episodes both bind the detail server");
eq(seasonsSrc.includes('data-server="${esc(seasonsServer || "")}"') &&
   (seasonsSrc.match(/data-server=/g) || []).length === 2,
   true, "episode list and rows both carry data-server");
eq(seasonsSrc.includes(
     'openItem(el.dataset.id, "Episode", "replace",'),
   true, "episode rows replace detail entry on row server");
eq(seasonsSrc.includes("el.dataset.server || seasonsServer"),
   true, "episode row click prefers its own data-server");
eq(detailSrc.includes('imgUrl(item, "Primary", detailServer)'), true,
   "detail poster binds detailServer");
eq(seasonsSrc.includes('imgUrl(ep, "Primary", seasonsServer)') &&
   seasonsSrc.includes('imgUrl(ep, "Thumb", seasonsServer)'), true,
   "episode thumbnails bind seasonsServer");
// Plain lists bind the tab server and stamp posters with
// the response identity, so dataset.server and imgUrl are
// never empty for want of a per-item _server.
const cardSrc = html.slice(html.indexOf("function cardHtml"),
                           html.indexOf("function bindCards"));
eq(cardSrc.includes("const imgServer = item._server || server || null") &&
   cardSrc.includes('data-server="${esc(imgServer || "")}"') &&
   cardSrc.includes('imgUrl(item, "Primary", imgServer)'),
   true, "cardHtml binds both data-server and imgUrl");
eq(html.includes('params.set("server", state.server)'), true,
   "list params bind the tab server");
const favSrc = html.slice(html.indexOf("async function renderFavorites"),
                          html.indexOf("async function renderAggregateFavorites"));
const listSrc = html.slice(html.indexOf("async function renderList"),
                           html.indexOf("async function showView"));
eq(favSrc.includes("cardHtml(item, undefined, false, data.server)"),
   true, "favorites posters carry response server");
eq(listSrc.includes("cardHtml(item, undefined, false, data.server)"),
   true, "list posters carry response server");
eq(favSrc.includes("serverQuery(state && state.server, true)"),
   true, "favorites binds the tab server");
const tabsSrc = html.slice(html.indexOf("async function refreshTabs"),
                           html.indexOf("let lastActiveServer"));
eq(tabsSrc.includes("serverQuery(reqServer, true)") &&
   tabsSrc.includes("seq !== tabsSeq") &&
   tabsSrc.includes("resServer !== state.server"),
   true, "refreshTabs binds the tab server and drops stale responses");

// The toggle log is capped.
reset();
for (let i = 0; i < 30; i++) notePlayedToggle(i, false, true);
eq(playedToggles.length, 20, "toggle log capped at 20");

// ── played_version poll refresh (detail page left open) ──
function makePlayedRows(ids) {
  return ids.map(id => {
    const sub = {innerHTML: "old"};
    return {dataset: {id: String(id), played: ""}, sub,
            querySelector: sel => sel === ".sub" ? sub : null};
  });
}
(async () => {
  // Baseline: first sight adopts without triggering, a
  // later bump triggers once, missing field never does.
  reset();
  eq(notePlayedVersion(100), false, "played baseline adopts silently");
  eq(notePlayedVersion(100), false, "same played version no trigger");
  eq(notePlayedVersion(101), true, "played bump triggers");
  eq(notePlayedVersion(101), false, "played bump triggers once");
  eq(notePlayedVersion(null), false, "missing played version ignored");

  // Row update: matching rows tick and rebuild .sub,
  // absent rows keep their state untouched.
  reset();
  const rows = makePlayedRows(["ep7", "ep8", "ep9", "ep10"]);
  applyEpisodePlayedRows(rows, [
    {Id: "ep7", sub: "S1E7",
     UserData: {Played: true, PlaybackPositionTicks: 0}},
    {Id: "ep8", sub: "S1E8",
     UserData: {Played: true, PlaybackPositionTicks: 0}},
    {Id: "ep9", sub: "S1E9",
     UserData: {Played: false, PlaybackPositionTicks: 7200000000}},
  ]);
  eq(rows.map(r => r.dataset.played), ["1", "1", "", ""],
     "poll refresh ticks watched rows only");
  eq(rows[0].sub.innerHTML.includes("watched-label") &&
     !rows[0].sub.innerHTML.includes("看到"), true,
     "ticked row sub drops resume text, keeps watched label");
  eq(rows[2].sub.innerHTML.includes("看到 12 分钟"), true,
     "in-progress row sub shows resume minutes");
  eq(rows[3].sub.innerHTML, "old",
     "row absent from list untouched");

  // Full refresh: refetches the ctx list bound to its
  // server, ticks rows, syncs the episode header button.
  reset();
  list = {dataset: {seriesId: "S1", server: "srv"},
          rows: makePlayedRows(["ep7", "ep9"]),
          querySelectorAll: () => list.rows};
  detailEpisodesCtx = {seriesId: "S1", seasonId: "season1",
                       server: "srv", seq: 0};
  let header = null, apiPath = null;
  detailPlayedSync = {id: "ep7", series: false, seriesId: "S1",
                      server: "srv", apply: v => { header = v; }};
  apiImpl = async path => {
    apiPath = path;
    return {items: [
      {Id: "ep7", sub: "S1E7",
       UserData: {Played: true, PlaybackPositionTicks: 0}},
      {Id: "ep9", sub: "S1E9",
       UserData: {Played: false, PlaybackPositionTicks: 0}},
    ]};
  };
  await refreshDetailPlayed();
  eq(apiPath,
     "episodes?series_id=S1&season_id=season1&server=srv",
     "poll refresh refetches ctx list on its server");
  eq(playedOf(list), ["1", ""], "poll refresh ticks open detail rows");
  eq(header, true, "poll refresh syncs episode header button");

  // Season switch during the refetch drops the result.
  reset();
  list = {dataset: {seriesId: "S1", server: "srv"},
          rows: makePlayedRows(["ep7"]),
          querySelectorAll: () => list.rows};
  detailEpisodesCtx = {seriesId: "S1", seasonId: "season1",
                       server: "srv", seq: 0};
  let resolveFetch;
  apiImpl = () => new Promise(r => { resolveFetch = r; });
  const pending = refreshDetailPlayed();
  detailEpisodesCtx = {seriesId: "S1", seasonId: "season2",
                       server: "srv", seq: 0};
  resolveFetch({items: [
    {Id: "ep7", sub: "S1E7",
     UserData: {Played: true, PlaybackPositionTicks: 0}}]});
  await pending;
  eq(playedOf(list), [""], "stale poll refresh dropped after switch");

  // Not on a detail page: no refetch at all.
  reset();
  currentPage = "home";
  detailEpisodesCtx = {seriesId: "S1", seasonId: "season1",
                       server: "srv", seq: 0};
  let calls = 0;
  apiImpl = async () => { calls++; return {items: []}; };
  await refreshDetailPlayed();
  eq(calls, 0, "poll refresh skipped off detail page");

  // episodeSubHtml must escape server-controlled sub text:
  // it is assigned via innerHTML on the poll refresh path.
  reset();
  const evilRows = makePlayedRows(["ep7"]);
  applyEpisodePlayedRows(evilRows, [
    {Id: "ep7", sub: '<img src=x onerror="pwn">&\'',
     UserData: {Played: true, PlaybackPositionTicks: 0}},
  ]);
  eq(evilRows[0].sub.innerHTML.includes("<img"), false,
     "poll refresh sub escapes raw html");
  eq(evilRows[0].sub.innerHTML.includes(
       "&lt;img src=x onerror=&quot;pwn&quot;&gt;&amp;&#39;"),
     true, "poll refresh sub carries escaped text");

  // Manual unmark during the re-read wins over the payload
  // on both the row and the header button: the payload was
  // read from cache state predating the unmark.
  reset();
  list = {dataset: {seriesId: "S1", server: "srv"},
          rows: makePlayedRows(["ep7"]),
          querySelectorAll: () => list.rows};
  list.rows[0].dataset.played = "1";
  detailEpisodesCtx = {seriesId: "S1", seasonId: "season1",
                       server: "srv", seq: 0};
  let header2 = true, resolveFetch2;
  detailPlayedSync = {id: "ep7", series: false, seriesId: "S1",
                      server: "srv", apply: v => { header2 = v; }};
  apiImpl = () => new Promise(r => { resolveFetch2 = r; });
  const pending2 = refreshDetailPlayed();
  notePlayedToggle("ep7", false, false, "S1", "srv");
  eq(playedOf(list), [""], "manual unmark syncs row live");
  eq(header2, false, "manual unmark syncs header live");
  resolveFetch2({items: [
    {Id: "ep7", sub: "S1E7",
     UserData: {Played: true, PlaybackPositionTicks: 0}}]});
  await pending2;
  eq(playedOf(list), [""],
     "stale payload does not re-tick row after manual unmark");
  eq(header2, false,
     "stale payload does not re-tick header after manual unmark");

  // Two refreshes racing: the later one lands first with
  // played state, the earlier slow one must not flip the
  // row back to unplayed when it finally resolves.
  reset();
  list = {dataset: {seriesId: "S1", server: "srv"},
          rows: makePlayedRows(["ep7"]),
          querySelectorAll: () => list.rows};
  detailEpisodesCtx = {seriesId: "S1", seasonId: "season1",
                       server: "srv", seq: 0};
  const resolvers = [];
  apiImpl = () => new Promise(r => { resolvers.push(r); });
  const first = refreshDetailPlayed();
  const second = refreshDetailPlayed();
  resolvers[1]({items: [
    {Id: "ep7", sub: "S1E7",
     UserData: {Played: true, PlaybackPositionTicks: 0}}]});
  await second;
  eq(playedOf(list), ["1"], "latest refresh ticks row");
  resolvers[0]({items: [
    {Id: "ep7", sub: "S1E7",
     UserData: {Played: false, PlaybackPositionTicks: 5}}]});
  await first;
  eq(playedOf(list), ["1"],
     "earlier slow refresh dropped, row stays played");

  // Failed re-read is not retried: in the cache-absent
  // state the read is a real server request, so poll ticks
  // at the same version must not re-request episodes; the
  // bump is consumed and only the next playback bump (or
  // reopening the detail page) re-reads and ticks.
  reset();
  list = {dataset: {seriesId: "S1", server: "srv"},
          rows: makePlayedRows(["ep7"]),
          querySelectorAll: () => list.rows};
  detailEpisodesCtx = {seriesId: "S1", seasonId: "season1",
                       server: "srv", seq: 0};
  playedVersion = 100;
  let attempts = 0;
  apiImpl = async () => {
    attempts++;
    if (attempts === 1) throw new Error("server down");
    return {items: [
      {Id: "ep7", sub: "S1E7",
       UserData: {Played: true, PlaybackPositionTicks: 0}}]};
  };
  eq(notePlayedVersion(101), true, "bump before failed refresh");
  eq(await refreshDetailPlayed(), false,
     "failed refresh reports failure");
  eq(attempts, 1, "failed refresh read exactly once");
  eq(playedOf(list), [""], "failed refresh leaves rows unticked");
  // Idle poll ticks at the consumed version: the poll only
  // refreshes on a bump, and there is no pending retry.
  eq([notePlayedVersion(101), notePlayedVersion(101)],
     [false, false], "consumed bump does not retrigger");
  eq(attempts, 1, "idle poll ticks send no episodes request");
  eq(html.includes("detailPlayedPending"), false,
     "no pending-retry state in shipped page");
  eq(html.includes("retryPendingDetailPlayed"), false,
     "no pending-retry hook in shipped page");
  // Pin the poll wiring itself (the harness slice above does
  // not include the poll): refresh must sit inside the
  // played_version bump branch with no else-refresh, or an
  // idle tick would re-read episodes every 3s -- a real
  // server request whenever the cache is absent.
  const pollStart =
    html.indexOf("notePlayedVersion(fresh.played_version)");
  const pollEnd =
    html.indexOf("if (resumeVersion === null)", pollStart);
  eq(pollStart >= 0 && pollEnd > pollStart, true,
     "poll played_version check present");
  const pollFrag = html.slice(pollStart, pollEnd)
    .replace(/\s+/g, " ").trim();
  eq(/^notePlayedVersion\(fresh\.played_version\)\) \{? ?await refreshDetailPlayed\(\); ?\}?$/
       .test(pollFrag), true,
     "poll refreshes only on played_version bump, no else");
  eq(html.split("refreshDetailPlayed();").length - 1, 2,
     "exactly two refreshDetailPlayed call sites in page");
  // The next playback bump re-reads and ticks then.
  eq(notePlayedVersion(102), true, "next bump triggers");
  eq(await refreshDetailPlayed(), true,
     "next bump refresh succeeds");
  eq(attempts, 2, "next bump re-reads exactly once");
  eq(playedOf(list), ["1"], "next bump ticks the row");

  console.log("passed " + passed);
})().catch(e => { console.error(e); process.exit(1); });
