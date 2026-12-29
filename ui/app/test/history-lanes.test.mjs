//! A session's History, drawn as Lanes, without a window (the Sessions usability design, Point 5: the
//! range control sits in the controls row; titles are one line, cut, with the full title on hover).
//! A session with many tasks and a very long title: nothing positioned out of its box covers the
//! lanes' labels, the range picker is in the flow above the legend, every lane is labelled, and the
//! strip's task pills are cut to one line with their full line on hover. What it looks like in the
//! real renderer is history-lanes-smoke.test.mjs's.
//
// The renderer modules are bundled with esbuild and rendered with react-dom/server, as in
// shell.test.mjs: no Electron, no DOM. The markup React writes is well formed, so a tag stack reads it.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

import { HOUR, LANES_IN_DAY, LONG, lanesFixture } from "./fixtures/history-lanes.mjs";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-history-lanes-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry, contents) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({
    ...(contents === undefined ? { entryPoints: [entry] } : { stdin: { contents, resolveDir: path.dirname(entry), loader: "tsx" } }),
    bundle: true,
    format: "cjs",
    platform: "node",
    jsx: "automatic",
    outfile,
    logLevel: "silent",
  });
  return require(outfile);
}

const src = path.join(here, "..", "src", "renderer", "src");
const css = fs.readFileSync(path.join(src, "styles", "executions.css"), "utf8");

const { render, lanes, heldLine, cutAtWord } = await load(
  path.join(src, "history-lanes-entry.tsx"),
  `import { renderToString } from "react-dom/server";
   import { cutAtWord, journalRows, lanesOf, heldLine } from "@jkb/core";
   import { SessionHistory } from "./executions/TimelinePane";
   export { cutAtWord, heldLine };
   export const render = (f) =>
     renderToString(
       <SessionHistory timeline={f.timeline} naming={{ name: "Build the lanes", card: f.card }} nowMs={f.now} offsetMin={0} view="lanes"
         onView={() => {}} onRefresh={() => {}} onJump={() => {}} onMore={undefined} />,
     );
   // The lanes the view should draw, by the same rule it draws them with.
   export const lanes = (f) => {
     const titles = new Map(f.card.holds.map((h) => [h.uid, h.title]));
     return lanesOf(journalRows(f.timeline.events, titles), f.timeline.tasks, f.now, 0, { range: "24h", live: true, groups: f.card.holds, opened: new Set() });
   };`,
);

// ---- the fixture: 40 tasks over 3 days (fixtures/history-lanes.mjs) ----------------------------------

const fixture = lanesFixture(1_800_000_000_000);
assert.equal(LONG.length, 300);

// ---- reading the markup -----------------------------------------------------------------------------

/** The entities React escapes text with. */
const ENTITY = { "#x27": "'", quot: '"', lt: "<", gt: ">", amp: "&" };
const VOID = new Set(["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr"]);

/** The markup as a tree: each element's tag, attributes, classes, parent and text, in document order. */
function parse(html) {
  const root = { tag: "#root", attrs: {}, classes: [], parent: null, children: [], text: "" };
  const all = [];
  let at = root;
  const tag = /<(\/?)([a-zA-Z][a-zA-Z0-9-]*)((?:\s+[^\s=>/]+(?:="[^"]*")?)*)\s*(\/?)>|([^<]+)/g;
  for (const m of html.matchAll(tag)) {
    if (m[5] !== undefined) {
      const text = m[5].replace(/&(#x27|quot|lt|gt|amp);/g, (_, n) => ENTITY[n]);
      at.children.push({ text });
      for (let e = at; e !== null; e = e.parent) e.text += text;
      continue;
    }
    const [, close, name, rawAttrs, selfClose] = m;
    if (close === "/") {
      assert.equal(at.tag, name, `well-formed markup: </${name}> closes <${at.tag}>`);
      at = at.parent;
      continue;
    }
    const attrs = Object.fromEntries([...rawAttrs.matchAll(/([^\s=>/]+)(?:="([^"]*)")?/g)].map((a) => [a[1], a[2] ?? ""]));
    const el = { tag: name, attrs, classes: (attrs.class ?? "").split(/\s+/).filter((c) => c !== ""), parent: at, children: [], text: "" };
    at.children.push(el);
    all.push(el);
    if (selfClose !== "/" && !VOID.has(name)) at = el;
  }
  assert.equal(at, root, "every element is closed");
  return all;
}

const within = (el, pred) => {
  for (let e = el.parent; e !== null; e = e.parent) if (pred(e)) return true;
  return false;
};
const has = (c) => (e) => e.classes?.includes(c) === true;
/** An element's visible text: without the hidden explanation an `Explained` carries for its card. */
const visible = (el) => el.children.map((c) => (c.tag === undefined ? c.text : "hidden" in c.attrs ? "" : visible(c))).join("");
/** The hidden explanation an `Explained` element carries. */
const hiddenText = (el) => el.children.filter((c) => c.tag !== undefined && "hidden" in c.attrs).map((c) => c.text).join("");

/**
 * The rules of executions.css, each as its selectors and declarations. Comments are dropped; the file
 * has no at-rule nesting a selector would need.
 */
function rules(text) {
  const out = [];
  for (const m of text.replace(/\/\*[\s\S]*?\*\//g, "").matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    const decls = Object.fromEntries(
      m[2]
        .split(";")
        .map((d) => d.split(":"))
        .filter((d) => d.length >= 2)
        .map(([k, ...v]) => [k.trim(), v.join(":").trim()]),
    );
    out.push({ selectors: m[1].split(",").map((s) => s.trim()), decls });
  }
  return out;
}

/** The classes a rule styles itself: the last compound of each selector (`.a > .b` styles `.b`). */
const subjectClasses = (selector) => [...(selector.split(/[\s>+~]+/).pop() ?? "").matchAll(/\.([a-zA-Z0-9_-]+)/g)].map((m) => m[1]);

const html = render(fixture).replaceAll("<!-- -->", "");
const els = parse(html);
const expected = lanes(fixture);

test("nothing positioned out of the flow covers the pane: each such class sits in a track, the axis or the legend", () => {
  const positioned = new Set(
    rules(css)
      .filter((r) => /^(absolute|fixed)\b/.test(r.decls.position ?? ""))
      .flatMap((r) => r.selectors.flatMap(subjectClasses)),
  );
  assert.ok(positioned.has("lane-mark"), "the rules were read: a lane's mark is positioned");
  const boxes = [has("lanes-track"), has("lanes-axis"), has("lanes-legend")];
  const stray = els.filter((e) => e.classes.some((c) => positioned.has(c)) && !boxes.some((b) => within(e, b)));
  assert.deepEqual(
    stray.map((e) => `<${e.tag} class="${e.attrs.class}">`),
    [],
    "an element styled out of the flow outside the lanes' own boxes is drawn over the labels and the legend",
  );
});

test("the range picker is in the controls row, before the legend and the lanes, never inside the grid", () => {
  const index = (pred, what) => {
    const i = els.findIndex(pred);
    assert.notEqual(i, -1, `${what} is drawn`);
    return i;
  };
  const picker = index((e) => e.attrs.role === "radiogroup" && e.attrs["aria-label"] === "Range", "the range picker");
  const legend = index((e) => e.attrs["aria-label"] === "Legend", "the legend");
  const grid = index(has("lanes-grid"), "the lanes");
  assert.ok(picker < legend && legend < grid, "picker, then legend, then lanes");
  assert.equal(within(els[picker], has("lanes-grid")), false);
  assert.ok(els[picker].parent.classes.includes("journal-controls"), "laid out as a controls row");
  assert.equal(els[picker].parent.classes.includes("lanes-selected"), false, "not the drag-selection band");
});

test("every lane is labelled, one lane for each of lanesOf's", () => {
  // 10 open tasks in six groups, one folded lane for the finished group worked today; the group that
  // finished days ago has nothing in the last 24 hours, so its 15 tasks get no lane and are counted.
  assert.equal(expected.lanes.length, LANES_IN_DAY);
  assert.equal(expected.hidden, 15);
  const labels = els.filter((e) => e.tag === "button" && has("lanes-label")(e));
  assert.equal(labels.length, expected.lanes.length);
  for (const [i, l] of labels.entries()) {
    const text = visible(l).trim();
    assert.notEqual(text, "", `lane ${i} has a name`);
    assert.equal(text, expected.lanes[i].title);
  }
  assert.ok(labels.some((l) => visible(l).trim() === LONG), "the long title is a lane's name, cut by the label's CSS");
});

test("the fixture draws its lanes only at the clock it was drawn for: read a day later, its finished groups are out of range", () => {
  // The layout smoke drew its fixture at a fixed date while the app read the real clock, and drew 10
  // lanes once that date was a day old (CI, 2026-12-20): so the smokes draw it as of the run's start.
  const late = lanes({ ...fixture, now: fixture.now + 45 * HOUR });
  assert.equal(late.lanes.length, 10, "only the open tasks' lanes");
  assert.equal(late.hidden, 30, "both finished groups are out of range");
  const minuteLate = lanes({ ...fixture, now: fixture.now + 60_000 });
  assert.equal(minuteLate.lanes.length, LANES_IN_DAY, "a clock a minute past the fixture still draws every lane");
});

test("a held task's pill is one line, cut at a word, with its full line on hover", () => {
  const strip = els.find((e) => e.attrs["aria-label"] === "Its tasks");
  assert.ok(strip !== undefined && strip.classes.includes("journal-held"));
  const chips = strip.children.filter(has("journal-chip"));
  assert.equal(chips.length, 10, "one pill per claimed task");
  const line = heldLine(fixture.card.holds[0], 0);
  assert.ok(line.startsWith(LONG));
  // Cut at a word boundary with an ellipsis, never mid-word (operator screenshot 2026-12-20, point 19).
  const cut = cutAtWord(line, 60);
  assert.ok(cut.endsWith("…") && cut.length <= 60);
  assert.ok(line.startsWith(cut.slice(0, -1)) && [" ", undefined].includes(line[cut.length - 1]), "cut where a word ends");
  const long = chips.find((c) => visible(c).trim() === cut);
  assert.ok(long !== undefined, "the long task's pill shows its line, cut at a word");
  const explained = long.children.find(has("explained"));
  assert.ok(explained !== undefined, "the pill's text is explained");
  assert.match(hiddenText(explained), new RegExp(`^${line.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}\\. Click to show only this task's events\\.$`));
  const rule = rules(css).find((r) => r.selectors.includes(".journal-held .journal-chip"));
  assert.ok(rule !== undefined, "the strip's pills have a rule of their own");
  assert.equal(rule.decls["white-space"], "nowrap");
  assert.equal(rule.decls["text-overflow"], undefined, "the view cuts it at a word; the browser never cuts mid-word");
  assert.equal(rule.decls.overflow, "hidden");
});
