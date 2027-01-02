//! The link morph's decisions, without a window (the Code Factory design, "Link jumps morph the
//! shared element"): which landing a jump arrives at (new or moved since the click, visible, not
//! clipped away; the first key wins, a later one only as the fallback), the flight's keyframes (one
//! text when the words are the same, overlapping fades when not, some text readable at every
//! frame), and what the Motion setting comes to. Then source checks that the engine is installed
//! once and that the pairs the design names are declared where they are drawn.
//
// Bundled with esbuild, as in navigation.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as path from "node:path";
import test from "node:test";

import * as esbuild from "esbuild";

import { bundleDir } from "./bundle-dir.mjs";

const here = import.meta.dirname;
const { dir: work, guard } = bundleDir("jkb-app-morph-");
const require = createRequire(import.meta.url);

const load = guard(async (entry) => {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
});

const renderer = path.join(here, "..", "src", "renderer", "src");
const plan = await load(path.join(renderer, "morph", "plan.ts"));
const read = (...p) => fs.readFileSync(path.join(renderer, ...p), "utf8");

const VIEW = { left: 0, top: 0, width: 1440, height: 900 };
const box = (left, top, width = 120, height = 18) => ({ left, top, width, height });
const land = (key, ref, rect, clips = []) => ({ key, ref, rect, clips });

// ---- pickLanding ---------------------------------------------------------------------------------

test("a landing visible and unmoved since the click is refused: a click that did not navigate does not fly", () => {
  const title = land("task:a", "h2", box(300, 60));
  assert.equal(plan.pickLanding(["task:a"], [title], [title], VIEW), undefined);
  // Moved by less than a pixel is layout noise, not a move.
  assert.equal(plan.pickLanding(["task:a"], [title], [land("task:a", "h2", box(300.6, 60))], VIEW), undefined);
});

test("a newly visible landing is taken, and so is one that moved since the click", () => {
  const fresh = land("task:a", "h2", box(300, 60));
  assert.equal(plan.pickLanding(["task:a"], [], [fresh], VIEW), fresh);
  const was = land("task:a", "row", box(40, 400));
  const now = land("task:a", "row", box(40, 120));
  assert.equal(plan.pickLanding(["task:a"], [was], [now], VIEW), now);
  // Same element under another key before (the pane's title showed task:b): new for task:a.
  assert.equal(plan.pickLanding(["task:a"], [land("task:b", "h2", box(300, 60))], [fresh], VIEW), fresh);
});

test("a landing with no box, off the viewport, or clipped away by an overflow ancestor is refused", () => {
  assert.equal(plan.pickLanding(["task:a"], [], [land("task:a", 1, box(10, 10, 0, 0))], VIEW), undefined, "a hidden tab's: no box");
  assert.equal(plan.pickLanding(["task:a"], [], [land("task:a", 1, box(10, 950))], VIEW), undefined, "below the window");
  const list = box(0, 100, 400, 300);
  assert.equal(plan.pickLanding(["task:a"], [], [land("task:a", 1, box(10, 500), [list])], VIEW), undefined, "scrolled out of its list");
  const inside = land("task:a", 1, box(10, 390), [list]);
  assert.equal(plan.pickLanding(["task:a"], [], [inside], VIEW), inside, "partly inside its list: seen");
  // Clipped by an inner ancestor even though the outer one would show it.
  assert.equal(plan.pickLanding(["task:a"], [], [land("task:a", 1, box(10, 390), [box(0, 0, 400, 50), list])], VIEW), undefined);
});

test("the first key with a landing wins; a later key only as the fallback (span: absent, so design:)", () => {
  const title = land("design:d", "title", box(280, 60));
  const mark = land("span:s", "mark", box(400, 300));
  assert.equal(plan.pickLanding(["span:s", "design:d"], [], [title, mark], VIEW), mark, "the span's mark over the title");
  assert.equal(plan.pickLanding(["span:s", "design:d"], [], [title], VIEW, false), undefined, "before the fallback, the first key is waited for");
  assert.equal(plan.pickLanding(["span:s", "design:d"], [], [title], VIEW, true), title, "then the design's title");
  assert.equal(plan.pickLanding(["span:s", "design:d"], [], [], VIEW, true), undefined, "no shared element: nothing flies");
});

test("parseKeys and morphKeys: in order, blanks and repeats dropped", () => {
  assert.deepEqual(plan.parseKeys("span:x  design:y span:x"), ["span:x", "design:y"]);
  assert.deepEqual(plan.parseKeys(""), []);
  assert.deepEqual(plan.parseKeys(null), []);
  assert.equal(plan.morphKeys("task:a", undefined, null, "design:d"), "task:a design:d");
});

// ---- the flight ----------------------------------------------------------------------------------

test("ghostRect pads the text 6px either side and 4px above and below", () => {
  assert.deepEqual(plan.ghostRect(box(100, 50, 80, 20)), { left: 94, top: 46, width: 92, height: 28 });
});

test("the same words: that one text flies, with no cross-fade", () => {
  const f = plan.flightFrames(box(10, 10), box(300, 60, 200, 26), true, 1.6);
  for (let t = 0; t <= 1.0001; t += 0.05) {
    assert.equal(plan.sampleAt(f.from, "opacity", t), 0, `the source's copy never shows (t=${t.toFixed(2)})`);
    assert.equal(plan.sampleAt(f.to, "opacity", t), 1, `the one text shows throughout (t=${t.toFixed(2)})`);
  }
  assert.equal(f.to[0].transform, `scale(${1 / 1.6})`, "it starts at the source's size");
  assert.equal(f.to.at(-1).transform, "scale(1)", "and lands at the landing's");
});

test("different words: overlapping fades, and some text above 0.4 opacity at every 5% of the flight", () => {
  const f = plan.flightFrames(box(10, 10), box(300, 60, 200, 26), false, 1.6);
  assert.equal(plan.sampleAt(f.from, "opacity", 0), 1);
  assert.equal(plan.sampleAt(f.from, "opacity", 0.5), 0, "the source's text is gone by half way");
  assert.equal(plan.sampleAt(f.to, "opacity", 0.3), 0, "the landing's starts at 30%");
  assert.equal(plan.sampleAt(f.to, "opacity", 0.8), 1, "and is whole by 80%");
  for (let i = 0; i <= 20; i++) {
    const t = i / 20;
    const most = Math.max(plan.sampleAt(f.from, "opacity", t), plan.sampleAt(f.to, "opacity", t));
    assert.ok(most > 0.4, `at ${t.toFixed(2)} the box is readable: ${most}`);
  }
});

test("the box flies the padded rects, its shadow lifting to 6px and settling to none", () => {
  const f = plan.flightFrames(box(10, 10, 80, 18), box(300, 60, 200, 26), false, 1);
  assert.equal(f.ghost[0].left, "4px");
  assert.equal(f.ghost.at(-1).width, "212px");
  assert.match(f.ghost[1].boxShadow, /^6px 6px 0 0 /);
  assert.equal(f.ghost[1].offset, 0.35);
  assert.match(f.ghost.at(-1).boxShadow, /^0 0 0 0 /);
  assert.equal(plan.sampleAt(f.echo, "opacity", 0), 0.45, "the afterimage starts at 45%");
  assert.equal(plan.sampleAt(f.echo, "opacity", 1), 0, "and is gone at landing");
});

test("resolveMotion: System follows the OS's reduce-motion setting; the rest are what they say", () => {
  assert.equal(plan.resolveMotion("system", false), "on");
  assert.equal(plan.resolveMotion("system", true), "reduced");
  for (const os of [false, true]) {
    assert.equal(plan.resolveMotion("on", os), "on");
    assert.equal(plan.resolveMotion("reduced", os), "reduced");
    assert.equal(plan.resolveMotion("off", os), "off");
  }
});

test("durationMs reads the tokens' values, and falls back on anything else", () => {
  assert.equal(plan.durationMs("220ms", 1), 220);
  assert.equal(plan.durationMs(" 0.4s", 1), 400);
  assert.equal(plan.durationMs("", 80), 80);
  assert.equal(plan.durationMs("fast", 80), 80);
});

// ---- where it is declared ------------------------------------------------------------------------

test("the tokens hold the timings, and the reduced-motion rule follows the Motion setting", () => {
  const tokens = read("styles", "tokens.css");
  assert.match(tokens, /--morph-flight:\s*220ms;/);
  assert.match(tokens, /--morph-land:\s*80ms;/);
  assert.match(tokens, /--morph-wait:\s*400ms;/);
  assert.match(tokens, /:root\[data-motion="reduced"\],\s*:root\[data-motion="off"\]\s*\{\s*--motion:\s*0ms;/);
  assert.doesNotMatch(tokens, /@media \(prefers-reduced-motion/, "the OS setting is resolved into data-motion, not read by the sheet");
});

test("the engine is installed once, from main.tsx, and no surface calls it", () => {
  const files = fs.readdirSync(renderer, { recursive: true }).filter((f) => /\.tsx?$/.test(f));
  const callers = files.filter((f) => /\binstallMorph\(/.test(read(f)) && !f.startsWith(`morph${path.sep}`));
  assert.deepEqual(callers, ["main.tsx"]);
});

test("each pair the design names is declared: its source and its landing", () => {
  const declares = (file, pattern, what) => assert.match(read(...file.split("/")), pattern, `${file}: ${what}`);
  declares("executions/RequestsPane.tsx", /className="request-card"[^>]*data-morph=\{jumpMorph\(summary\?\.jump\)\}/, "the run request card is a source");
  declares("executions/RequestsPane.tsx", /className="request-command">\s*<Explained as="code" [\s\S]{0,200}?data=\{\{ "data-morph-box": "" \}\}>/, "its command line is the box");
  declares("executions/RequestsPane.tsx", /onClick=\{onReview\} data-morph=""/, "Review & run, which goes nowhere, is no source");
  declares("design/TaskPane.tsx", /<h2 data-morph-land=\{task\.uid\}>/, "the task's title is a landing");
  declares("tabs/DesignTab.tsx", /<h2 data-morph-land=\{design\.uid\}>/, "the design's title is a landing");
  declares("design/editor.ts", /"data-morph-land": span/, "a span's mark is a landing");
  declares("sessions/TaskRows.tsx", /className="link task-title"[\s\S]{0,200}data-morph=\{row\.uid\}/, "a session's task row is a source");
  declares("sessions/TaskRows.tsx", /data-morph-land=\{land \? row\.uid : undefined\}/, "and, on the Work page, a landing");
  declares("sessions/WorkPage.tsx", /onOpen=\{onOpen\} land /, "the Work page's rows land");
  declares("design/PlansView.tsx", /data-morph=\{task\.uid\}/, "a Tasks view row is a source");
  declares("tabs/TasksTab.tsx", /className="link queue-title"[\s\S]{0,200}data-morph=/, "the Tasks tab's queue titles are sources");
  declares("queue/BoardView.tsx", /data-morph=\{c\.hold\.uid\}/, "a board card is a source");
  declares("executions/TimelinePane.tsx", /data-morph=\{linkMorph\(r\.link\)\}/, "the timeline's links are sources");
  declares("queue/Execute.tsx", /data-morph=\{`session:\$\{s\.session\}`\}/, "Open session is a source");
  declares("tabs/SessionsTab.tsx", /<h2 data-morph-land=\{`session:\$\{row\.session\}`\}>/, "the session's head is a landing");
  declares("tabs/SessionsTab.tsx", /"data-morph-land": `session:\$\{row\.session\}`/, "and its chip");
  declares("executions/RequestsPane.tsx", /className="link" onClick=\{open\} data-morph=\{t\.uid\}/, "the rail's task rows are sources");
  declares("sessions/WaitingForYou.tsx", /data-morph=\{d\.task\.uid\} aria-description=\{EXPLAIN\.sessions\.decideDesign\} onClick=\{open\}>/, "and so is a waiting design's Read & decide, on the rail and the Decisions page");
  declares("sessions/WorkPage.tsx", /onDecide\(hold\.uid, hold\.title\)\} data-morph=\{hold\.uid\}/, "the Work page's Read the design is a source");
  declares("sessions/DesignDecision.tsx", /className="design-decision-title" data-morph-land=\{uid\}/, "the design tab's title is a landing");
  // Back and the top tabs carry none: they jump at once.
  assert.doesNotMatch(read("App.tsx"), /data-morph/, "the top bar and the tabs are no sources");
});
