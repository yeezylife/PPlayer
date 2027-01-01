// Regression test for the selector page auto-scale in
// page.html. Run by the lint.sh web suite (which already
// requires node); the Rust CI has no node, so also run by
// hand after touching applyPageZoom:
//
//   node scripts/test-page-zoom.js
//
// The zoom is .9 at the 1920x1080 design size and grows by
// the smaller viewport ratio above it, so larger screens
// keep the 1080p column count with bigger posters instead
// of more, smaller cards. It extracts the shipped
// applyPageZoom from page.html, so it tests the shipped
// formula, not a copy. First-paint ordering and the resize
// wiring are pinned by the Rust page test.
const fs = require("fs");
const path = require("path");
const assert = require("assert");

const html = fs.readFileSync(path.join(__dirname, "..",
  "crates/etlp-server/src/routes/page.html"), "utf8");
// Syntax-check every inline script block, including ones
// whose tag carries attributes (nonce, defer, ...).
// External (src=) and non-JS (type=) blocks are skipped:
// they hold no inline code to check.
for (const m of html.matchAll(
    /<script\b([^>]*)>([\s\S]*?)<\/script>/g)) {
  if (/\bsrc\s*=/.test(m[1])) continue;
  const type = /\btype\s*=\s*["']([^"']*)["']/.exec(m[1]);
  if (type && !/^(?:module|text\/javascript|application\/javascript)$/
      .test(type[1])) continue;
  new Function(m[2]);
}
const start = html.indexOf("let appliedPageZoom");
const end = html.indexOf("applyPageZoom();", start);
if (start < 0 || end < 0 || end <= start)
  throw new Error("extract failed");

// Stubs the formula closes over: viewport size in, the
// --page-zoom custom property out. Both the bare globals
// and window.* are stubbed, so the shipped code may read
// either form.
let innerWidth = 0, innerHeight = 0, applied = null, writes = 0;
const window = {innerWidth: 0, innerHeight: 0};
const document = {documentElement: {style: {
  setProperty: (name, value) => {
    assert.strictEqual(name, "--page-zoom");
    applied = value; writes++;
  }}}};
eval(html.slice(start, end));

function zoomAt(w, h) {
  innerWidth = window.innerWidth = w;
  innerHeight = window.innerHeight = h;
  const zoom = applyPageZoom();
  assert.strictEqual(applied, zoom);
  return zoom;
}
const near = (got, want) =>
  assert.ok(Math.abs(got - want) < 1e-9, `${got} != ${want}`);

// Design size and below: the plain .9, never smaller.
near(zoomAt(1920, 1080), .9);
near(zoomAt(1280, 720), .9);
near(zoomAt(800, 600), .9);
// 1440p: 4/3 scale, layout width back to 1920/.9.
near(zoomAt(2560, 1440), 1.2);
near(2560 / zoomAt(2560, 1440), 1920 / .9);
// 4K: 2x scale, the cap.
near(zoomAt(3840, 2160), 1.8);
// Past 4K the cap holds; extra space adds columns.
near(zoomAt(7680, 4320), 1.8);
// Ultrawide scales by height; extra width adds columns.
near(zoomAt(3440, 1440), 1.2);
// Wide but short / tall but narrow: no enlargement, the
// smaller ratio is at or below the baseline.
near(zoomAt(2560, 1080), .9);
near(zoomAt(1920, 1440), .9);
// Half of a 1440p screen: below baseline, plain .9.
near(zoomAt(1280, 1440), .9);
// Just above baseline scales proportionally, quantized
// to the nearest 1% step (.945 -> .95).
near(zoomAt(2016, 1134), .95);

// 1% quantization: a 1px drag at 1440p stays in the
// same bucket and writes nothing; crossing the next
// step writes exactly once.
zoomAt(2560, 1440);
const quantizedWrites = writes;
near(zoomAt(2561, 1441), 1.2);
assert.strictEqual(writes, quantizedWrites);
near(zoomAt(2580, 1460), 1.21);
assert.strictEqual(writes, quantizedWrites + 1);

// Same-value re-application (resize drag at or below the
// design size) must not rewrite --page-zoom; a changed
// value writes exactly once.
zoomAt(1920, 1080);
const settledWrites = writes;
zoomAt(1600, 900);
zoomAt(1920, 1080);
assert.strictEqual(writes, settledWrites);
zoomAt(2560, 1440);
assert.strictEqual(writes, settledWrites + 1);

console.log("page zoom ok");
