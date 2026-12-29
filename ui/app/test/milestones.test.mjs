//! The Design tab's Milestones view without a window: a milestone's progress in words, each sprint's
//! size against the cap jkb sends (never a number the app holds), the triage sprint uncapped, and a
//! daemon too old to say drawing no size.
//
// Bundled with esbuild and rendered with react-dom/server, as in board.test.mjs.

import assert from "node:assert/strict";
import * as path from "node:path";
import { createRequire } from "node:module";
import test from "node:test";

import * as esbuild from "esbuild";

import { bundleDir } from "./bundle-dir.mjs";

const here = import.meta.dirname;
// Every module-level load goes before the first test(): bundle-dir.mjs says why.
const { dir: work, guard } = bundleDir("jkb-app-milestones-");
const require = createRequire(import.meta.url);

let built = 0;
const load = guard(async (entry, contents) => {
  const outfile = path.join(work, `${path.basename(entry)}-${built++}.cjs`);
  await esbuild.build({
    stdin: { contents, resolveDir: path.dirname(entry), loader: "tsx" },
    bundle: true,
    format: "cjs",
    platform: "node",
    jsx: "automatic",
    outfile,
    logLevel: "silent",
  });
  return require(outfile);
});

const design = path.join(here, "..", "src", "renderer", "src", "design");
const views = await load(
  path.join(design, "PlansView.tsx"),
  `import { renderToStaticMarkup } from "react-dom/server";
   import { PlansView } from "./PlansView";
   const none = () => {};
   const plansOf = (live) => ({ listing: { kind: "ok" }, live, archived: [], oneOff: [], tasks: [], open: 0,
     strategies: undefined, strategy: undefined, setStrategy: none, pick: undefined, busy: false,
     load: async () => {}, play: async () => {} });
   export const html = (live) => renderToStaticMarkup(<PlansView design="design:d" plans={plansOf(live)} onOpenTask={none} />);`,
);

const task = (uid, status = "open", depth = 0) => ({
  uid,
  title: uid,
  status,
  priority: null,
  depth,
  claimed_by: null,
  strategy: "default:design-reviewed",
  found_in: [],
});

const step = (uid, text, tasks, over = {}) => ({ uid, text, spans: [], tasks, finished: false, open: tasks.filter((t) => t.depth === 0 && t.status === "open").length, cap: 10, ...over });

const plan = (steps, over = {}) => ({ uid: "plan:m", title: "Ship it", design: "design:d", archived: false, steps, ...over });

/** The text of a rendered fragment, tags removed. */
const text = (html) => html.replace(/<[^>]+>/g, " ").replace(/\s+/g, " ");

test("a one-sprint milestone shows task progress, not a sprint count, and no ordinal", () => {
  const h = text(views.html([plan([step("step:a", "Build it", [task("t1", "done"), task("t2"), task("t2-sub", "open", 1)])])]));
  assert.match(h, /1 of 2 tasks done/, "its own tasks, the subtask not counted");
  assert.doesNotMatch(h, /of 1 sprints?/, "\"0 of 1\" says nothing");
  assert.doesNotMatch(h, /sprint 1\./, "a lone sprint has no ordinal");
  assert.match(h, /Build it/);
});

test("a multi-sprint milestone reads n of m sprints done, each sprint numbered", () => {
  const h = text(
    views.html([plan([step("step:a", "Scaffold", [task("t1", "done")], { finished: true, open: 0 }), step("step:b", "Deploy", [task("t2")])])]),
  );
  assert.match(h, /1 of 2 sprints done/);
  assert.match(h, /sprint 1\. Scaffold/);
  assert.match(h, /sprint 2\. Deploy/);
});

test("a milestone whose sprints hold no tasks reads no tasks yet", () => {
  assert.match(text(views.html([plan([step("step:a", "Scaffold", []), step("step:b", "Deploy", [])])])), /no tasks yet/);
});

test("a sprint row shows open against the cap jkb sent, and marks a full one", () => {
  const many = Array.from({ length: 10 }, (_, i) => task(`t${i}`));
  const raw = views.html([plan([step("step:a", "Full", many), step("step:b", "Roomy", [task("x")], { cap: 7 })])]);
  const h = text(raw);
  assert.match(h, /10 of 10 open/);
  assert.match(h, /1 of 7 open/, "the cap is jkb's, read from the answer, never the app's own");
  assert.equal(raw.match(/class="sprint-size" data-full="true"/g)?.length, 1, "only the full sprint is marked");
  assert.match(raw, /Full: 10 open tasks, and a sprint holds at most 10\..*jkb design milestone split/, "the full sprint's hover names split");
});

test("a triage sprint shows how many are open, with no cap", () => {
  const h = text(views.html([plan([step("step:inbox@jkb", "Inbox", [task("a"), task("b")], { cap: null })], { uid: "plan:open-work@jkb", title: "Open work" })]));
  assert.match(h, /2 open/);
  assert.doesNotMatch(h, /2 of \d+ open/);
});

test("an older daemon without open and cap shows no size", () => {
  const old = { uid: "step:a", text: "Build it", spans: [], tasks: [task("t1")] };
  const raw = views.html([plan([old])]);
  assert.doesNotMatch(raw, /sprint-size/);
  assert.match(text(raw), /0 of 1 tasks done/);
});

test("the view is named Milestones, and its hints name the milestone commands", () => {
  const h = text(views.html([]));
  assert.match(h, /Milestones/);
  assert.match(h, /jkb design milestone create design:d/);
  assert.doesNotMatch(h, /jkb design plan /);
});
