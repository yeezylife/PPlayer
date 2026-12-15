// Regression test for the local selector's series
// play-from-first-episode logic in page.html. Run by the
// lint.sh web suite (which already requires node); the Rust
// CI has no node, so also run by hand after touching
// playSeriesFromStart:
//
//   node scripts/test-series-play.js
//
// It extracts the function from page.html and drives it with
// stubbed api/play/toast/state, so it tests the shipped code,
// not a copy. (No "use strict": eval must leak the extracted
// function declarations into this scope.)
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
let ensureServer = async () => true;
function reset(r) {
  calls = []; plays = []; toasts = []; routes = r; opened = [];
  state = {server: "https://a"}; playIntent = 0;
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

(async () => {
  // S0 specials + S1 with E0: play S1E0 from start, never
  // touch S0 episodes; the click toasts immediately.
  reset({
    "seasons?id=s": {items: [{Id: "s0", IndexNumber: 0},
      {Id: "s2", IndexNumber: 2}, {Id: "s1", IndexNumber: 1}]},
    "episodes?series_id=s&season_id=s1": {items: [
      {Id: "e1", IndexNumber: 1}, {Id: "e0", IndexNumber: 0},
      {Id: "e2", IndexNumber: 2}]},
  });
  await playSeriesFromStart("s");
  eq(plays, [["e0", null, 0]], "S1E0 wins over specials, start_ticks=0");
  eq(calls, ["seasons?id=s", "episodes?series_id=s&season_id=s1"],
    "only first-season episodes fetched");
  eq(toasts, ["正在启动 mpv…"], "immediate toast on click");

  // No E0: earliest numbered episode.
  reset({
    "seasons?id=s": {items: [{Id: "s1", IndexNumber: 1}]},
    "episodes?series_id=s&season_id=s1": {items: [
      {Id: "e3", IndexNumber: 3}, {Id: "e1", IndexNumber: 1}]},
  });
  await playSeriesFromStart("s");
  eq(plays, [["e1", null, 0]], "earliest episode when no E0");

  // Only specials season exists: play its earliest.
  reset({
    "seasons?id=s": {items: [{Id: "s0", IndexNumber: 0}]},
    "episodes?series_id=s&season_id=s0": {items: [
      {Id: "sp2", IndexNumber: 2}, {Id: "sp1", IndexNumber: 1}]},
  });
  await playSeriesFromStart("s");
  eq(plays, [["sp1", null, 0]], "specials-only series still plays");

  // Empty first season falls through to next.
  reset({
    "seasons?id=s": {items: [{Id: "s1", IndexNumber: 1},
      {Id: "s2", IndexNumber: 2}]},
    "episodes?series_id=s&season_id=s1": {items: []},
    "episodes?series_id=s&season_id=s2": {items: [
      {Id: "x", IndexNumber: 1}]},
  });
  await playSeriesFromStart("s");
  eq(plays, [["x", null, 0]], "empty first season falls through");

  // Unnumbered episodes sort after numbered ones.
  reset({
    "seasons?id=s": {items: [{Id: "sx"},
      {Id: "s1", IndexNumber: 1}]},
    "episodes?series_id=s&season_id=s1": {items: [
      {Id: "nonum"}, {Id: "e5", IndexNumber: 5}]},
  });
  await playSeriesFromStart("s");
  eq(plays, [["e5", null, 0]], "unnumbered episode last");

  // No episodes anywhere / no seasons: toast, no play.
  reset({
    "seasons?id=s": {items: [{Id: "s1", IndexNumber: 1}]},
    "episodes?series_id=s&season_id=s1": {items: []},
  });
  await playSeriesFromStart("s");
  eq([plays, toasts.at(-1)], [[], "这部剧还没有可播放的集"],
    "no episodes toast");
  reset({"seasons?id=s": {items: []}});
  await playSeriesFromStart("s");
  eq([plays, toasts.at(-1)], [[], "这部剧还没有可播放的集"],
    "no seasons toast");

  // API error surfaces; guard released for retry.
  reset({"seasons?id=s": new Error("服务器返回 HTTP 502")});
  await playSeriesFromStart("s");
  eq(toasts.at(-1), "服务器返回 HTTP 502", "api error toast");
  reset({
    "seasons?id=s": {items: [{Id: "s1", IndexNumber: 1}]},
    "episodes?series_id=s&season_id=s1": {items: [
      {Id: "e1", IndexNumber: 1}]},
  });
  await playSeriesFromStart("s");
  eq(plays, [["e1", null, 0]], "retry after error works");

  // Server switched while seasons resolve: abort before the
  // episodes query, never query this id on the wrong server.
  reset({
    "seasons?id=s": () => {
      state = {server: "https://b"};
      return {items: [{Id: "s1", IndexNumber: 1}]};
    },
  });
  await playSeriesFromStart("s");
  eq([calls, plays, toasts.at(-1)],
    [["seasons?id=s"], [], "服务器已切换，请重试"],
    "switch during seasons aborts");

  // Server switched while episodes resolve: abort before play.
  reset({
    "seasons?id=s": {items: [{Id: "s1", IndexNumber: 1}]},
    "episodes?series_id=s&season_id=s1": () => {
      state = {server: "https://b"};
      return {items: [{Id: "e1", IndexNumber: 1}]};
    },
  });
  await playSeriesFromStart("s");
  eq([plays, toasts.at(-1)], [[], "服务器已切换，请重试"],
    "switch during episodes aborts before play");

  // Cross-series race: A resolves slowly, B clicked after
  // wins; A must not launch when its fetches land.
  reset({
    "seasons?id=a": () => new Promise(r => setTimeout(() =>
      r({items: [{Id: "as1", IndexNumber: 1}]}), 40)),
    "episodes?series_id=a&season_id=as1": {items: [
      {Id: "ae1", IndexNumber: 1}]},
    "seasons?id=b": {items: [{Id: "bs1", IndexNumber: 1}]},
    "episodes?series_id=b&season_id=bs1": {items: [
      {Id: "be1", IndexNumber: 1}]},
  });
  await Promise.all([playSeriesFromStart("a"),
    playSeriesFromStart("b")]);
  eq(plays, [["be1", null, 0]], "later series click wins");

  // A resolving series superseded by a direct movie play.
  reset({
    "seasons?id=a": () => new Promise(r => setTimeout(() =>
      r({items: [{Id: "as1", IndexNumber: 1}]}), 40)),
    "episodes?series_id=a&season_id=as1": {items: [
      {Id: "ae1", IndexNumber: 1}]},
  });
  const pending = playSeriesFromStart("a");
  await play("movie1", null, undefined);
  await pending;
  eq(plays, [["movie1", null, undefined]],
    "direct play supersedes resolving series");

  // Superseded resolution failing late must not toast over
  // the newer intent.
  reset({
    "seasons?id=a": () => new Promise((_, rej) =>
      setTimeout(() => rej(new Error("服务器返回 HTTP 502")), 40)),
    "seasons?id=b": {items: [{Id: "bs1", IndexNumber: 1}]},
    "episodes?series_id=b&season_id=bs1": {items: [
      {Id: "be1", IndexNumber: 1}]},
  });
  await Promise.all([playSeriesFromStart("a"),
    playSeriesFromStart("b")]);
  eq([plays, toasts.includes("服务器返回 HTTP 502")],
    [[["be1", null, 0]], false], "stale failure stays silent");

  // Default season pick (detail tab) shares the play rank:
  // specials listed first still defaults to season 1.
  const seasons = [{Id: "s0", IndexNumber: 0},
    {Id: "s2", IndexNumber: 2}, {Id: "s1", IndexNumber: 1}];
  const best = seasons.reduce((b, s, i) =>
    compareSeasons(s, seasons[b]) < 0 ? i : b, 0);
  eq(seasons[best].Id, "s1", "default season is first regular");

  // Re-clicking a superseded series revives its chain:
  // A (slow) -> movie -> A again plays A last.
  reset({
    "seasons?id=a": () => new Promise(r => setTimeout(() =>
      r({items: [{Id: "as1", IndexNumber: 1}]}), 40)),
    "episodes?series_id=a&season_id=as1": {items: [
      {Id: "ae1", IndexNumber: 1}]},
  });
  const pendingA = playSeriesFromStart("a");
  await play("movie1", null, undefined);
  await playSeriesFromStart("a");
  await pendingA;
  eq(plays, [["movie1", null, undefined], ["ae1", null, 0]],
    "A -> movie -> A revives A");

  // A (slow) -> B (fast) -> A again plays A last.
  reset({
    "seasons?id=a": () => new Promise(r => setTimeout(() =>
      r({items: [{Id: "as1", IndexNumber: 1}]}), 40)),
    "episodes?series_id=a&season_id=as1": {items: [
      {Id: "ae1", IndexNumber: 1}]},
    "seasons?id=b": {items: [{Id: "bs1", IndexNumber: 1}]},
    "episodes?series_id=b&season_id=bs1": {items: [
      {Id: "be1", IndexNumber: 1}]},
  });
  const pendingA2 = playSeriesFromStart("a");
  await playSeriesFromStart("b");
  await playSeriesFromStart("a");
  await pendingA2;
  eq(plays, [["be1", null, 0], ["ae1", null, 0]],
    "A -> B -> A revives A");

  // Superseded chain finding no episodes stays silent too.
  reset({
    "seasons?id=a": () => new Promise(r => setTimeout(() =>
      r({items: []}), 40)),
    "seasons?id=b": {items: [{Id: "bs1", IndexNumber: 1}]},
    "episodes?series_id=b&season_id=bs1": {items: [
      {Id: "be1", IndexNumber: 1}]},
  });
  await Promise.all([playSeriesFromStart("a"),
    playSeriesFromStart("b")]);
  eq([plays, toasts.includes("这部剧还没有可播放的集")],
    [[["be1", null, 0]], false], "stale no-episodes stays silent");

  // Aggregate A (other server, slow switch) clicked first,
  // then B on the current server: A's late switch must not
  // abort B mid-resolution. ensureServer here mirrors the
  // page one: it really writes state when the switch lands,
  // and B's seasons are slower than A's switch, so without
  // serialization B would die on switched() with plays
  // empty and state left on A's server.
  reset({
    "seasons?id=a": {items: [{Id: "as1", IndexNumber: 1}]},
    "episodes?series_id=a&season_id=as1": {items: [
      {Id: "ae1", IndexNumber: 1}]},
    "seasons?id=b": () => new Promise(r => setTimeout(() =>
      r({items: [{Id: "bs1", IndexNumber: 1}]}), 60)),
    "episodes?series_id=b&season_id=bs1": {items: [
      {Id: "be1", IndexNumber: 1}]},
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
    [[["be1", null, 0]], "https://a",
     ["https://b", "https://a"]],
    "later click waits for late switch, server restored");

  // Same clicks in one tick: A is still queued when B
  // supersedes it, so A never switches at all.
  reset({
    "seasons?id=b": {items: [{Id: "bs1", IndexNumber: 1}]},
    "episodes?series_id=b&season_id=bs1": {items: [
      {Id: "be1", IndexNumber: 1}]},
  });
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
    [[["be1", null, 0]], "https://a", []],
    "queued click superseded before switching");

  // Same slow switch with nothing intervening still plays.
  reset({
    "seasons?id=a": {items: [{Id: "as1", IndexNumber: 1}]},
    "episodes?series_id=a&season_id=as1": {items: [
      {Id: "ae1", IndexNumber: 1}]},
  });
  ensureServer = () =>
    new Promise(r => setTimeout(() => r(true), 20));
  await playFromCard("a", "Series", "https://b");
  // playSeriesFromStart is fire-and-forget from playCard;
  // wait (bounded) for its fetches to land.
  for (let i = 0; i < 100 && !plays.length; i++)
    await new Promise(r => setImmediate(r));
  eq(plays, [["ae1", null, 0]], "slow switch alone still plays");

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
  let seasonCalls = 0;
  const realApi2 = api;
  api = async p => {
    if (p.startsWith("seasons")) {
      seasonCalls++;
      if (seasonCalls === 1) {
        await new Promise(r => setTimeout(r, 40));
        return {items: [{Id: "as1", IndexNumber: 1}]};
      }
      return {items: [{Id: "bs1", IndexNumber: 1}]};
    }
    return {items: [{Id: p.includes("bs1") ? "be1" : "ae1",
      IndexNumber: 1}]};
  };
  const firstClick = playSeriesFromStart("a");
  state = {server: "https://b"};
  await playSeriesFromStart("a");
  await firstClick;
  api = realApi2;
  eq([plays, seasonCalls,
      toasts.includes("服务器已切换，请重试")],
    [[["be1", null, 0]], 2, false],
    "re-click after switch resolves on new server");

  // Triple click while resolving: one resolution, one play.
  reset({});
  routes = null;
  let slowCalls = 0;
  const realApi = api;
  api = async p => {
    slowCalls++;
    await new Promise(r => setTimeout(r, 30));
    return p.startsWith("seasons")
      ? {items: [{Id: "s1", IndexNumber: 1}]}
      : {items: [{Id: "e1", IndexNumber: 1}]};
  };
  await Promise.all([playSeriesFromStart("s"),
    playSeriesFromStart("s"), playSeriesFromStart("s")]);
  api = realApi;
  eq([slowCalls, plays], [2, [["e1", null, 0]]],
    "triple click = one resolution, one play");

  // Continue-watching series poster: resume semantics, not
  // first-episode. NextUp picks the in-progress/next episode
  // and play() gets no start_ticks, so the backend resumes
  // at the saved position. No seasons/episodes fetch at all.
  reset({
    "nextup?series_id=s&force=1": {items: [{Id: "e7", IndexNumber: 7}]},
  });
  await playCard("s", "Series", true);
  eq([calls, plays],
    [["nextup?series_id=s&force=1"], [["e7", null, undefined]]],
    "resume series plays next-up at saved position");

  // The same series outside continue-watching still starts
  // from the first episode.
  reset({
    "seasons?id=s": {items: [{Id: "s1", IndexNumber: 1}]},
    "episodes?series_id=s&season_id=s1": {items: [
      {Id: "e1", IndexNumber: 1}]},
  });
  await playCard("s", "Series", false);
  eq(plays, [["e1", null, 0]],
    "library series still plays first episode");

  // Continue-watching episode/movie: direct play of that
  // item (backend resumes its position), zero api calls.
  reset({});
  await playCard("e7", "Episode", true);
  await playCard("m1", "Movie", true);
  eq([calls, plays],
    [[], [["e7", null, undefined], ["m1", null, undefined]]],
    "resume episode/movie play directly");

  // Resume series with no next-up: never fall back to the
  // first episode; open the detail page to pick manually.
  reset({"nextup?series_id=s&force=1": {items: []}});
  await playCard("s", "Series", true);
  eq([plays, opened, toasts.at(-1)],
    [[], [["s", "Series"]], "没有下一集，进详情页看看"],
    "resume series without next-up opens detail");

  // Resume resolution superseded by a direct play stays
  // silent; re-clicking the resume poster revives it.
  reset({
    "nextup?series_id=a&force=1": () => new Promise(r => setTimeout(() =>
      r({items: [{Id: "ae7"}]}), 40)),
  });
  const pendingResume = playCard("a", "Series", true);
  await play("movie1", null, undefined);
  await playCard("a", "Series", true);
  await pendingResume;
  eq(plays, [["movie1", null, undefined],
    ["ae7", null, undefined]],
    "resume A -> movie -> resume A revives A");

  // Server switched while next-up resolves: abort, never
  // play this id on the wrong server.
  reset({
    "nextup?series_id=s&force=1": () => {
      state = {server: "https://b"};
      return {items: [{Id: "e7"}]};
    },
  });
  await playCard("s", "Series", true);
  eq([plays, toasts.at(-1)],
    [[], "服务器已切换，请重试"],
    "switch during next-up aborts before play");

  // Cross-mode same series: resume click resolving, then
  // the library poster (first episode) clicked after wins;
  // the resume chain must not revive or play afterwards.
  reset({
    "nextup?series_id=a&force=1": () => new Promise(r => setTimeout(() =>
      r({items: [{Id: "ae7"}]}), 40)),
    "seasons?id=a": {items: [{Id: "as1", IndexNumber: 1}]},
    "episodes?series_id=a&season_id=as1": {items: [
      {Id: "ae1", IndexNumber: 1}]},
  });
  const pendingCross = playCard("a", "Series", true);
  await playCard("a", "Series", false);
  await pendingCross;
  eq(plays, [["ae1", null, 0]],
    "library click supersedes resolving resume click");

  // And the reverse: first-episode resolving, resume click
  // after wins with next-up.
  reset({
    "seasons?id=a": () => new Promise(r => setTimeout(() =>
      r({items: [{Id: "as1", IndexNumber: 1}]}), 40)),
    "episodes?series_id=a&season_id=as1": {items: [
      {Id: "ae1", IndexNumber: 1}]},
    "nextup?series_id=a&force=1": {items: [{Id: "ae7"}]},
  });
  const pendingCross2 = playCard("a", "Series", false);
  await playCard("a", "Series", true);
  await pendingCross2;
  eq(plays, [["ae7", null, undefined]],
    "resume click supersedes resolving library click");

  // Triple click on a resume poster: one next-up, one play.
  reset({});
  routes = null;
  let nextupCalls = 0;
  const realApi3 = api;
  api = async p => {
    nextupCalls++;
    await new Promise(r => setTimeout(r, 30));
    return {items: [{Id: "e7"}]};
  };
  await Promise.all([playCard("s", "Series", true),
    playCard("s", "Series", true), playCard("s", "Series", true)]);
  api = realApi3;
  eq([nextupCalls, plays],
    [1, [["e7", null, undefined]]],
    "resume triple click = one next-up, one play");

  // Aggregate resume poster on another server: switch first,
  // then next-up on that server.
  reset({
    "nextup?series_id=s&force=1": {items: [{Id: "e7"}]},
  });
  ensureServer = async server => {
    if (server) state = {server};
    return true;
  };
  await playFromCard("s", "Series", "https://b", true);
  for (let i = 0; i < 100 && !plays.length; i++)
    await new Promise(r => setImmediate(r));
  eq([state.server, calls, plays],
    ["https://b", ["nextup?series_id=s&force=1"],
     [["e7", null, undefined]]],
    "aggregate resume poster switches then resumes");

  console.log("passed", passed);
})().catch(e => { console.error(e); process.exit(1); });
