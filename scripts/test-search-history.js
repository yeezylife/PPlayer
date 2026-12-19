// Regression test for the local selector's shared recent
// searches in page.html. Run by the lint.sh web suite
// (which already requires node); the Rust CI has no node,
// so also run by hand after touching the history code:
//
//   node scripts/test-search-history.js
//
// It extracts the shipped history code from page.html and
// drives it with a fake DOM and a controllable api stub,
// so it tests the shipped state flow (normalise, adopt /
// revision gate, serialised saves, pick/clear dispatch),
// not a copy. Real layout, focus and pointer behaviour
// still need a browser.
const fs = require("fs");
const path = require("path");

const html = fs.readFileSync(path.join(__dirname, "..",
  "crates/etlp-server/src/routes/page.html"), "utf8");
for (const m of html.matchAll(/<script>([\s\S]*?)<\/script>/g))
  new Function(m[1]);
function slice(from, to) {
  const a = html.indexOf(from), b = html.indexOf(to, a);
  if (a < 0 || b < 0) throw new Error("extract failed: " + from);
  return html.slice(a, b);
}
const globals = slice("const SEARCH_HISTORY_LIMIT",
  "function listParams");
const funcs = slice("const HISTORY_ICON",
    "async function doAggregateSearch") +
  slice('window.addEventListener("blur"',
    'attachSearchHistory($("aggregateInput")');

class FakeEl {
  constructor(id, classes = []) {
    this.id = id;
    this.value = "";
    this.dataset = {};
    this.attrs = {};
    this.listeners = {};
    this.children = [];
    this.parentElement = null;
    const set = new Set(classes);
    this.classList = {
      add: c => set.add(c),
      remove: c => set.delete(c),
      contains: c => set.has(c),
      toggle: (c, on) => on ? set.add(c) : set.delete(c),
    };
    this._classes = set;
  }
  setAttribute(k, v) { this.attrs[k] = String(v); }
  getAttribute(k) { return this.attrs[k] ?? null; }
  removeAttribute(k) { delete this.attrs[k]; }
  addEventListener(type, fn) {
    (this.listeners[type] ||= []).push(fn);
  }
  dispatch(type, event = {}) {
    event.preventDefault ||= () => { event.defaultPrevented = true; };
    event.target ||= this;
    for (const fn of this.listeners[type] || []) fn(event);
    return event;
  }
  contains(el) {
    return el === this ||
      this.children.some(c => c.contains(el));
  }
  focus() { this.focused = true; }
  closest(sel) {
    for (let el = this; el; el = el.parentElement)
      if (el._classes.has(sel.slice(1))) return el;
    return null;
  }
  querySelectorAll(sel) {
    const out = [];
    for (const c of this.children) {
      if (c._classes.has(sel.slice(1))) out.push(c);
      out.push(...c.querySelectorAll(sel));
    }
    return out;
  }
  set innerHTML(markup) {
    // Rows are the only markup the history code builds.
    this.children = [...markup.matchAll(
      /data-index="(\d+)"/g)].map(m => {
        const row = new FakeEl("", ["search-history-item"]);
        row.dataset.index = m[1];
        row.parentElement = this;
        return row;
      });
  }
  get innerHTML() { return ""; }
}

// One fresh instance of the shipped code per scenario, so
// module-level state (list, revision, save chain) is clean.
function load(saveTimeoutMs = 5000, tab = null) {
  const els = {};
  for (const [box, list] of [["aggregateHistory",
      "aggregateHistoryList"], ["searchHistory",
      "searchHistoryList"]]) {
    els[box] = new FakeEl(box, ["search-history", "hidden"]);
    els[list] = new FakeEl(list);
    els[list].parentElement = els[box];
    const clear = new FakeEl("", ["search-history-clear"]);
    clear.parentElement = els[box];
    els[box].clearBtn = clear;
    els[box].children = [clear, els[list]];
  }
  const inputs = {};
  for (const [name, list] of [["aggregateInput",
      "aggregateHistoryList"], ["searchInput",
      "searchHistoryList"]]) {
    inputs[name] = new FakeEl(name);
    inputs[name].setAttribute("aria-controls", list);
  }
  const saves = [];   // {body, resolve, reject, signal}
  const toasts = [];
  const api = (p, options) => new Promise((resolve, reject) => {
    const save = {path: p, body: options.body,
      signal: options.signal, resolve, reject};
    if (options.signal)
      options.signal.addEventListener("abort",
        () => reject(new Error("aborted")));
    saves.push(save);
  });
  const esc = s => String(s).replace(/&/g, "&amp;")
    .replace(/</g, "&lt;").replace(/"/g, "&quot;");
  const body = (globals + funcs).replace(
    "SEARCH_HISTORY_SAVE_TIMEOUT_MS = 5000",
    `SEARCH_HISTORY_SAVE_TIMEOUT_MS = ${saveTimeoutMs}`);
  if (!body.includes(
      `SEARCH_HISTORY_SAVE_TIMEOUT_MS = ${saveTimeoutMs}`))
    throw new Error("timeout const not found");
  const src = body +
    `;return {normalizeSearchHistory, adoptSearchHistory,
      recordSearch, clearSearchHistory, attachSearchHistory,
      get history() { return searchHistory; },
      get rev() { return searchHistoryRev; },
      get pending() { return historySavesPending; }};`;
  const document = new FakeEl("document");
  document.activeElement = null;
  const window = new FakeEl("window");
  const performance = {getEntriesByType: () =>
    tab ? [{type: tab.navType}] : []};
  const page = new Function("$", "api", "esc", "toast",
    "document", "window", "sessionStorage", "performance",
    src)(id => els[id], api, esc,
    msg => toasts.push(msg), document, window,
    tab ? tab.storage : undefined, performance);
  return {page, els, inputs, saves, toasts, window};
}

let passed = 0;
function ok(cond, label) {
  if (!cond) throw new Error("FAIL: " + label);
  passed++;
  console.log("ok - " + label);
}
const tick = () => new Promise(r => setTimeout(r, 0));
const sleep = ms => new Promise(r => setTimeout(r, ms));

async function main() {
  // Normalisation mirrors the backend rule.
  {
    const {page} = load();
    ok(JSON.stringify(page.normalizeSearchHistory(
      [" JOJO ", "", 3, "jojo", "冰之城墙"]))
      === '["JOJO","冰之城墙"]', "normalise trims/dedups");
    const many = Array.from({length: 15}, (_, i) => "t" + i);
    ok(page.normalizeSearchHistory(many).length === 10,
      "normalise caps at 10");
    ok(page.normalizeSearchHistory(["长".repeat(201)])
      .length === 0, "normalise drops overlong");
  }

  // Revision gate: stale replies never revert the list.
  {
    const {page} = load();
    page.adoptSearchHistory(["a"], {rev: 5});
    page.adoptSearchHistory(["old"], {rev: 4});
    ok(page.history[0] === "a" && page.rev === 5,
      "older revision ignored");
    page.adoptSearchHistory(["b", "a"], {rev: 6});
    ok(page.history[0] === "b" && page.rev === 6,
      "newer revision adopted");
  }

  // Epoch change resets the revision gate (backend
  // restarted over a deleted/restored session file).
  {
    const {page} = load();
    page.adoptSearchHistory(["a"], {rev: 99, epoch: "100-e1"});
    page.adoptSearchHistory(["fresh"], {rev: 1, epoch: "200-e2"});
    ok(page.history[0] === "fresh" && page.rev === 1,
      "new epoch resets revision gate");
    // A delayed reply from the superseded epoch is stale,
    // not a second restart.
    page.adoptSearchHistory(["a"], {rev: 99, epoch: "100-e1"});
    ok(page.history[0] === "fresh" && page.rev === 1,
      "superseded epoch reply ignored");
    // An unseen epoch older than the current one (delayed
    // reply from a restart never processed) is stale too;
    // a genuinely newer restart still resets the gate.
    page.adoptSearchHistory(["mid"], {rev: 50, epoch: "150-e15"});
    ok(page.history[0] === "fresh",
      "older unseen epoch ignored");
    page.adoptSearchHistory(["newest"], {rev: 1, epoch: "300-e3"});
    ok(page.history[0] === "newest",
      "newer epoch still resets gate");
  }

  // Serialised saves, latest-only adopt, poll pause.
  {
    const {page, saves} = load();
    page.adoptSearchHistory([], {rev: 1});
    page.recordSearch("serA");
    page.recordSearch("serB");
    await tick();
    ok(saves.length === 1, "second save waits for first");
    // Poll reply during pending saves must not revert,
    // but its revision (another tab's newer save) counts.
    page.adoptSearchHistory(["other"], {rev: 7});
    ok(page.history[0] === "serB",
      "poll during pending save does not revert");
    saves[0].resolve({search_history: ["serA"],
      search_history_rev: 2});
    await tick(); await tick();
    ok(saves.length === 2, "second save dispatched after");
    ok(page.history[0] === "serB",
      "earlier save reply does not revert optimistic");
    ok(saves[1].body.seq > saves[0].body.seq &&
       saves[1].body.client === saves[0].body.client,
      "saves carry client id and rising sequence");
    ok(typeof saves[0].body.ts === "number" &&
       saves[1].body.ts >= saves[0].body.ts,
      "saves carry operation timestamp");
    saves[1].resolve({search_history: ["serB", "other", "serA"],
      search_history_rev: 8});
    await tick(); await tick();
    ok(page.rev === 8 && page.pending === 0,
      "latest save reply adopted, queue drained");
  }

  // Hung save times out, queue advances, toast shown.
  {
    const {page, saves, toasts} = load(30);
    page.recordSearch("hang");
    page.clearSearchHistory();
    // Poll for the queue to advance instead of sleeping a
    // fixed span: timer delivery on a loaded machine can
    // lag well past the nominal timeout.
    for (let i = 0; i < 200 && saves.length < 2; i++)
      await sleep(10);
    ok(saves.length === 2, "timeout advances the save queue");
    ok(toasts.length === 1 && page.pending === 1,
      "timeout toasts once, second save still pending");
    saves[1].resolve({search_history: [],
      search_history_rev: 9});
    await tick(); await tick();
    ok(page.pending === 0 && page.rev === 9,
      "queue recovers after timeout");
  }

  // Pick/clear dispatch: left click only, per-box search.
  {
    const {page, els, inputs, saves} = load();
    const searched = [];
    page.attachSearchHistory(inputs.searchInput,
      () => searched.push("single:" + inputs.searchInput.value));
    page.attachSearchHistory(inputs.aggregateInput,
      () => searched.push("agg:" + inputs.aggregateInput.value));
    page.adoptSearchHistory(["JOJO", "冰之城墙"], {rev: 1});
    inputs.searchInput.dispatch("focus");
    const box = els.searchHistory;
    const row0 = els.searchHistoryList.children[0];
    // Right/middle mousedown+click on row and clear: inert.
    for (const button of [2, 1]) {
      box.dispatch("mousedown", {button, target: row0});
      box.dispatch("click", {button, target: row0});
      box.dispatch("mousedown",
        {button, target: box.clearBtn});
      box.dispatch("click", {button, target: box.clearBtn});
    }
    ok(searched.length === 0 && page.history.length === 2,
      "right/middle click neither searches nor clears");
    // Left click picks in this box and moves term to front.
    box.dispatch("mousedown", {button: 0, target: row0});
    ok(searched.length === 0, "mousedown alone does not pick");
    box.dispatch("click", {button: 0, target: row0});
    ok(searched[0] === "single:JOJO", "left click picks row");
    // Aggregate box picks into aggregate search.
    inputs.aggregateInput.dispatch("focus");
    const aggRow = els.aggregateHistoryList.children[1];
    els.aggregateHistory.dispatch("click",
      {button: 0, target: aggRow});
    ok(searched[1] === "agg:冰之城墙",
      "aggregate pick runs aggregate search");
    // Clear empties the shared list.
    inputs.searchInput.dispatch("focus");
    box.dispatch("click", {button: 0, target: box.clearBtn});
    ok(page.history.length === 0, "clear empties shared list");
    await tick();
    ok(saves.length >= 1, "clear queued a save");
    // Settle every queued save so no abort timer keeps
    // Node alive after the run.
    for (let i = 0; i < saves.length; i++) {
      saves[i].resolve({search_history: [],
        search_history_rev: 10 + i});
      await tick(); await tick();
    }
  }

  // Keyboard: arrows + Enter pick, Esc closes.
  {
    const {page, els, inputs, window} = load();
    const searched = [];
    page.attachSearchHistory(inputs.searchInput,
      () => searched.push(inputs.searchInput.value));
    page.adoptSearchHistory(["a", "b", "c"], {rev: 1});
    inputs.searchInput.dispatch("focus");
    inputs.searchInput.dispatch("keydown", {key: "ArrowDown"});
    inputs.searchInput.dispatch("keydown", {key: "ArrowDown"});
    ok(inputs.searchInput.getAttribute("aria-activedescendant")
      === "searchHistory-item-1", "arrows move highlight");
    const rows = els.searchHistoryList.children;
    ok(rows[1].classList.contains("active") &&
       rows[1].getAttribute("aria-selected") === "true" &&
       !rows[0].classList.contains("active"),
      "highlight painted on the row itself");
    inputs.searchInput.dispatch("keydown", {key: "Enter"});
    ok(searched[0] === "b", "Enter picks highlighted row");
    inputs.searchInput.dispatch("focus");
    inputs.searchInput.dispatch("keydown", {key: "Escape"});
    ok(els.searchHistory.classList.contains("hidden"),
      "Esc closes dropdown");
    // IME-composing Enter is not a search.
    inputs.searchInput.dispatch("keydown",
      {key: "Enter", isComposing: true});
    ok(searched.length === 1, "IME Enter does not search");
    // Hover highlights through closest(): the event target
    // is the span inside the row, not the row itself.
    inputs.searchInput.dispatch("focus");
    const span = new FakeEl("");
    span.parentElement = els.searchHistoryList.children[2];
    els.searchHistory.dispatch("mousemove",
      {target: span, clientX: 10, clientY: 10});
    ok(els.searchHistoryList.children[2]
         .classList.contains("active"),
      "mousemove hover highlights row");
    // Press a row, release outside the box: list closes,
    // nothing searches.
    inputs.searchInput.dispatch("focus");
    const row = els.searchHistoryList.children[0];
    els.searchHistory.dispatch("mousedown",
      {button: 0, target: row});
    window.dispatch("mouseup", {target: new FakeEl("outside")});
    ok(els.searchHistory.classList.contains("hidden") &&
       searched.length === 1,
      "mouseup outside closes without picking");
    // Released outside the browser: window blur resets the
    // pointer flag and closes; hover works again after.
    inputs.searchInput.dispatch("focus");
    els.searchHistory.dispatch("mousedown",
      {button: 0, target: els.searchHistoryList.children[0]});
    window.dispatch("blur");
    ok(els.searchHistory.classList.contains("hidden"),
      "window blur closes dropdown");
    inputs.searchInput.dispatch("focus");
    els.searchHistory.dispatch("mousemove",
      {target: els.searchHistoryList.children[1],
       clientX: 20, clientY: 20, buttons: 0});
    ok(els.searchHistoryList.children[1]
         .classList.contains("active"),
      "hover works after blur reset");
  }

  // sessionStorage reuse is reload-only: a refresh keeps
  // client id and continues the sequence (late saves from
  // before it stay gated); a fresh navigation (including
  // a duplicated tab inheriting the storage) starts over.
  {
    const makeStorage = () => {
      const map = new Map([
        ["pplayer-history-client", "tab-client"],
        ["pplayer-history-seq", "41"],
      ]);
      return {map,
        getItem: k => map.get(k) ?? null,
        setItem: (k, v) => map.set(k, String(v))};
    };
    const reload = makeStorage();
    const a = load(5000, {storage: reload, navType: "reload"});
    a.page.recordSearch("after-refresh");
    await tick();
    ok(a.saves[0].body.client === "tab-client" &&
       a.saves[0].body.seq === 42,
      "reload reuses client, seq continues");
    ok(reload.map.get("pplayer-history-seq") === "42",
      "reload persists advanced seq");
    a.saves[0].resolve({search_history: ["after-refresh"],
      search_history_rev: 1});
    await tick(); await tick();

    const nav = makeStorage();
    const b = load(5000, {storage: nav, navType: "navigate"});
    b.page.recordSearch("duplicated-tab");
    await tick();
    ok(b.saves[0].body.client !== "tab-client" &&
       b.saves[0].body.seq === 1,
      "navigate gets fresh client, seq from 1");
    ok(nav.map.get("pplayer-history-client") ===
       b.saves[0].body.client,
      "navigate overwrites stored client");
    b.saves[0].resolve({search_history: ["duplicated-tab"],
      search_history_rev: 1});
    await tick(); await tick();
  }

  console.log(`passed ${passed}`);
}
main().catch(e => { console.error(e); process.exit(1); });
