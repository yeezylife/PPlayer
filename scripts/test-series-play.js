// Regression test for the local selector's series play
// logic in page.html. Run by the lint.sh web suite (which
// already requires node); the Rust CI has no node, so also
// run by hand after touching playSeries:
//
//   node scripts/test-series-play.js
//
// Series play is NextUp resume everywhere (Emby/Tsukimi
// semantics): poster, context menu, detail page and
// 继续播放 all resolve Shows/NextUp and play that episode
// with no start_ticks. It extracts the functions from
// page.html and drives them with stubbed api/play/toast/
// state, so it tests the shipped code, not a copy. A mock
// NextUp proves dispatch given that response, not what a
// real server returns. (No "use strict": eval must leak the
// extracted function declarations into this scope.)
const fs = require("fs");
const path = require("path");

const html = fs.readFileSync(path.join(__dirname, "..",
  "crates/etlp-server/src/routes/page.html"), "utf8");
// Syntax-check every inline script block.
for (const m of html.matchAll(/<script>([\s\S]*?)<\/script>/g))
  new Function(m[1]);
const start = html.indexOf("function itemIndex");
const end = html.indexOf("let ctxCard");
if (start < 0 || end < 0) throw new Error("extract failed");
const src = html.slice(start, end);

let calls, plays, toasts, routes, state, playIntent, opened;
let currentDetailId = null;
let ensureServer = async () => true;
function reset(r) {
  calls = []; plays = []; toasts = []; routes = r; opened = [];
  state = {server: "https://a"}; playIntent = 0;
  currentDetailId = null;
  ensureServer = async () => true;
}
function openItem(id, type) { opened.push([id, type]); }
async function api(p) {
  calls.push(p);
  const v = routes[p];
  if (v instanceof Error) throw v;
  if (v === undefined) throw new Error("unexpected api " + p);
  if (typeof v === "function") return v();
  return JSON.parse(JSON.stringify(v));
}
// Mirrors page play(): any direct play bumps the intent.
async function play(id, srcId, ticks) {
  ++playIntent;
  plays.push([id, srcId, ticks]);
}
function toast(m) { toasts.push(m); }
eval(src);

let passed = 0;
function eq(actual, expected, name) {
  const a = JSON.stringify(actual), e = JSON.stringify(expected);
  if (a !== e) throw new Error(name + ": got " + a + " want " + e);
  passed++; console.log("ok -", name);
}
const nextup = id => "nextup?series_id=" + id + "&force=1";

(async () => {
  // Series poster: NextUp picks the in-progress/next
  // episode, play() gets no start_ticks so the backend
  // resumes at the saved position. No seasons/episodes
  // fetch, immediate toast.
  reset({[nextup("s")]: {items: [{Id: "e7", IndexNumber: 7}]}});
  await playCard("s", "Series");
  eq([calls, plays, toasts],
    [[nextup("s")], [["e7", null, undefined]], ["正在启动 mpv…"]],
    "series plays next-up at saved position");

  // Detail page entry point is the same chain.
  reset({[nextup("s")]: {items: [{Id: "e7"}]}});
  await playSeries("s");
  eq(plays, [["e7", null, undefined]],
    "detail series play uses next-up");

  // Episode/movie cards: direct play of that item (backend
  // resumes its position), zero api calls.
  reset({});
  await playCard("e7", "Episode");
  await playCard("m1", "Movie");
  eq([calls, plays],
    [[], [["e7", null, undefined], ["m1", null, undefined]]],
    "episode/movie play directly");

  // No next-up: never fall back to the first episode; open
  // the detail page to pick manually.
  reset({[nextup("s")]: {items: []}});
  await playCard("s", "Series");
  eq([plays, opened, toasts.at(-1)],
    [[], [["s", "Series"]], "没有下一集，进详情页看看"],
    "no next-up opens detail");

  // No next-up from the detail page itself: stay on the
  // page (no reload, no extra item fetch), just toast.
  reset({[nextup("42")]: {items: []}});
  currentDetailId = 42;
  await playSeries("42");
  eq([plays, opened, toasts.at(-1)],
    [[], [], "没有下一集，请选一集播放"],
    "no next-up on detail page stays put");

  // API error surfaces; guard released for retry.
  reset({[nextup("s")]: new Error("服务器返回 HTTP 502")});
  await playSeries("s");
  eq(toasts.at(-1), "服务器返回 HTTP 502", "api error toast");
  reset({[nextup("s")]: {items: [{Id: "e7"}]}});
  await playSeries("s");
  eq(plays, [["e7", null, undefined]], "retry after error works");

  // Server switched while next-up resolves: abort, never
  // play this id on the wrong server.
  reset({
    [nextup("s")]: () => {
      state = {server: "https://b"};
      return {items: [{Id: "e7"}]};
    },
  });
  await playSeries("s");
  eq([plays, toasts.at(-1)],
    [[], "服务器已切换，请重试"],
    "switch during next-up aborts before play");

  // Cross-series race: A resolves slowly, B clicked after
  // wins; A must not launch when its fetch lands.
  reset({
    [nextup("a")]: () => new Promise(r => setTimeout(() =>
      r({items: [{Id: "ae7"}]}), 40)),
    [nextup("b")]: {items: [{Id: "be3"}]},
  });
  await Promise.all([playSeries("a"), playSeries("b")]);
  eq(plays, [["be3", null, undefined]], "later series click wins");

  // A resolving series superseded by a direct movie play.
  reset({
    [nextup("a")]: () => new Promise(r => setTimeout(() =>
      r({items: [{Id: "ae7"}]}), 40)),
  });
  const pending = playSeries("a");
  await play("movie1", null, undefined);
  await pending;
  eq(plays, [["movie1", null, undefined]],
    "direct play supersedes resolving series");

  // Superseded resolution failing late must not toast over
  // the newer intent.
  reset({
    [nextup("a")]: () => new Promise((_, rej) =>
      setTimeout(() => rej(new Error("服务器返回 HTTP 502")), 40)),
    [nextup("b")]: {items: [{Id: "be3"}]},
  });
  await Promise.all([playSeries("a"), playSeries("b")]);
  eq([plays, toasts.includes("服务器返回 HTTP 502")],
    [[["be3", null, undefined]], false],
    "stale failure stays silent");

  // Superseded chain finding no next-up stays silent too
  // (no detail page yanked open under the newer intent).
  reset({
    [nextup("a")]: () => new Promise(r => setTimeout(() =>
      r({items: []}), 40)),
    [nextup("b")]: {items: [{Id: "be3"}]},
  });
  await Promise.all([playSeries("a"), playSeries("b")]);
  eq([plays, opened],
    [[["be3", null, undefined]], []],
    "stale no-next-up stays silent");

  // Default season pick (detail tab) ranks regular seasons
  // before specials.
  const seasons = [{Id: "s0", IndexNumber: 0},
    {Id: "s2", IndexNumber: 2}, {Id: "s1", IndexNumber: 1}];
  const best = seasons.reduce((b, s, i) =>
    compareSeasons(s, seasons[b]) < 0 ? i : b, 0);
  eq(seasons[best].Id, "s1", "default season is first regular");

  // Re-clicking a superseded series revives its chain:
  // A (slow) -> movie -> A again plays A last.
  reset({
    [nextup("a")]: () => new Promise(r => setTimeout(() =>
      r({items: [{Id: "ae7"}]}), 40)),
  });
  const pendingA = playSeries("a");
  await play("movie1", null, undefined);
  await playSeries("a");
  await pendingA;
  eq(plays, [["movie1", null, undefined],
    ["ae7", null, undefined]], "A -> movie -> A revives A");

  // A (slow) -> B (fast) -> A again plays A last.
  reset({
    [nextup("a")]: () => new Promise(r => setTimeout(() =>
      r({items: [{Id: "ae7"}]}), 40)),
    [nextup("b")]: {items: [{Id: "be3"}]},
  });
  const pendingA2 = playSeries("a");
  await playSeries("b");
  await playSeries("a");
  await pendingA2;
  eq(plays, [["be3", null, undefined],
    ["ae7", null, undefined]], "A -> B -> A revives A");

  // Aggregate A (other server, slow switch) clicked first,
  // then B on the current server: A's late switch must not
  // abort B mid-resolution. ensureServer here mirrors the
  // page one: it really writes state when the switch lands,
  // and B's next-up is slower than A's switch, so without
  // serialization B would die on switched() with plays
  // empty and state left on A's server.
  reset({
    [nextup("a")]: {items: [{Id: "ae7"}]},
    [nextup("b")]: () => new Promise(r => setTimeout(() =>
      r({items: [{Id: "be3"}]}), 60)),
  });
  const switches = [];
  ensureServer = async server => {
    if (!server || server === state.server) return true;
    switches.push(server);
    await new Promise(r => setTimeout(r, 40));
    state = {server};
    return true;
  };
  const clickA = playFromCard("a", "Series", "https://b");
  // Let A's queued run actually enter ensureServer (its
  // switch is in flight) before B is clicked; without this
  // tick A is skipped while queued and the wait/switch-back
  // path never runs.
  await new Promise(r => setTimeout(r, 0));
  const clickB = playFromCard("b", "Series", "https://a");
  await Promise.all([clickA, clickB]);
  for (let i = 0; i < 100 && !plays.length; i++)
    await new Promise(r => setTimeout(r, 5));
  eq([plays, state.server, switches],
    [[["be3", null, undefined]], "https://a",
     ["https://b", "https://a"]],
    "later click waits for late switch, server restored");

  // Same clicks in one tick: A is still queued when B
  // supersedes it, so A never switches at all.
  reset({[nextup("b")]: {items: [{Id: "be3"}]}});
  const switches2 = [];
  ensureServer = async server => {
    if (!server || server === state.server) return true;
    switches2.push(server);
    state = {server};
    return true;
  };
  await Promise.all([playFromCard("a", "Series", "https://b"),
    playFromCard("b", "Series", "https://a")]);
  for (let i = 0; i < 100 && !plays.length; i++)
    await new Promise(r => setTimeout(r, 5));
  eq([plays, state.server, switches2],
    [[["be3", null, undefined]], "https://a", []],
    "queued click superseded before switching");

  // Same slow switch with nothing intervening still plays.
  reset({[nextup("a")]: {items: [{Id: "ae7"}]}});
  ensureServer = () =>
    new Promise(r => setTimeout(() => r(true), 20));
  await playFromCard("a", "Series", "https://b");
  // playSeries is fire-and-forget from playCard; wait
  // (bounded) for its fetch to land.
  for (let i = 0; i < 100 && !plays.length; i++)
    await new Promise(r => setImmediate(r));
  eq(plays, [["ae7", null, undefined]],
    "slow switch alone still plays");

  // Failed server switch plays nothing.
  reset({});
  ensureServer = async () => false;
  await playFromCard("a", "Series", "https://b");
  eq(plays, [], "failed switch plays nothing");

  // Re-click after a server switch: the in-flight chain
  // belongs to the old server and will abort, so the
  // re-click must start a fresh resolution on the new
  // server instead of reviving the doomed chain.
  reset({});
  routes = null;
  let nextupCalls = 0;
  const realApi = api;
  api = async () => {
    nextupCalls++;
    if (nextupCalls === 1) {
      await new Promise(r => setTimeout(r, 40));
      return {items: [{Id: "ae7"}]};
    }
    return {items: [{Id: "be3"}]};
  };
  const firstClick = playSeries("a");
  state = {server: "https://b"};
  await playSeries("a");
  await firstClick;
  api = realApi;
  eq([plays, nextupCalls,
      toasts.includes("服务器已切换，请重试")],
    [[["be3", null, undefined]], 2, false],
    "re-click after switch resolves on new server");

  // Triple click while resolving: one next-up, one play.
  reset({});
  routes = null;
  let slowCalls = 0;
  const realApi2 = api;
  api = async () => {
    slowCalls++;
    await new Promise(r => setTimeout(r, 30));
    return {items: [{Id: "e7"}]};
  };
  await Promise.all([playSeries("s"),
    playSeries("s"), playSeries("s")]);
  api = realApi2;
  eq([slowCalls, plays], [1, [["e7", null, undefined]]],
    "triple click = one next-up, one play");

  // Aggregate poster on another server: switch first, then
  // next-up on that server.
  reset({[nextup("s")]: {items: [{Id: "e7"}]}});
  ensureServer = async server => {
    if (server) state = {server};
    return true;
  };
  await playFromCard("s", "Series", "https://b");
  for (let i = 0; i < 100 && !plays.length; i++)
    await new Promise(r => setImmediate(r));
  eq([state.server, calls, plays],
    ["https://b", [nextup("s")], [["e7", null, undefined]]],
    "aggregate poster switches then resumes");

  console.log("passed", passed);
})().catch(e => { console.error(e); process.exit(1); });
