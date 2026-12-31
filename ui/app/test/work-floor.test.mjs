//! The Work floor drawn (floor/WorkFloor.tsx, floor/Lane.tsx, floor/floor.ts): a trunk strip and a
//! lane per staging branch, a column per stage that holds work, each agent's verdict in words,
//! finished work as a count that never draws a row until opened, the two loose sections, and the
//! session's Work sub-tab showing the floor with "Everything as a list" beside it.
//
// Bundled with esbuild, as in work-live-state.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as path from "node:path";
import test from "node:test";

import * as esbuild from "esbuild";

import { bundleDir } from "./bundle-dir.mjs";

const here = import.meta.dirname;
const { dir: work, guard } = bundleDir("jkb-app-work-floor-");
const require = createRequire(import.meta.url);
const renderer = path.join(here, "..", "src", "renderer", "src");

const load = guard(async (entry) => {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
});
const bundle = guard(async (name, contents) => {
  const outfile = path.join(work, `${name}.cjs`);
  await esbuild.build({ stdin: { contents, resolveDir: renderer, loader: "tsx" }, bundle: true, format: "cjs", platform: "node", jsx: "automatic", outfile, logLevel: "silent" });
  return require(outfile);
});

const fl = await load(path.join(renderer, "floor", "floor.ts"));
const sp = await load(path.join(renderer, "floor", "sprites.ts"));
const { renderFloor } = await bundle(
  "floor-view",
  `import { renderToString } from "react-dom/server";
   import { FloorView } from "./floor/WorkFloor";
   export const renderFloor = (floor, reads) => renderToString(<FloorView floor={floor} reads={reads} onOpen={() => {}} emptyText="EMPTY" />);`,
);
const tr = await load(path.join(renderer, "floor", "trunk.ts"));
const { renderPage } = await bundle(
  "work-page-floor",
  `import { renderToString } from "react-dom/server";
   import { WorkPage } from "./sessions/WorkPage";
   export const renderPage = (card, floor) => renderToString(<WorkPage card={card} floor={floor} selected={undefined} onSelect={() => {}} onDesign={() => {}} onTimeline={() => {}} />);`,
);

const NOW = 1_800_000_000_000;
const M = 60_000;
const worker = (verdict, over = {}) => ({ session: "s", session_name: "Coordinator", agent_id: "a1", agent_type: "implementer", role: "implementer", verdict, basis: "transcript", since_ms: NOW - 3 * M, ...over });
const card = (uid, stage, workers = [], over = {}) => ({ uid, title: `Task ${uid}`, stage, stage_since_ms: NOW - 20 * M, why_here: null, group: "g", branch: null, status: "open", workers, ...over });
const stages = (over = {}) => ({ design: [], waiting: [], building: [], review: [], ready: [], landing: [], ...over });
const lane = (repo, branch, over = {}) => ({ repo, branch, onto_lane: null, stages: stages(), landed_24h: 0, cancelled_24h: 0, landed_recent: [], sessions: [], newest_ms: NOW, ci: null, ...over });
const floor = () => ({
  seq: "c1.p1.t0.b1",
  now_ms: NOW,
  repos: [
    {
      repo: "repo-a",
      lanes: [
        lane("repo-a", "fleet/deps", {
          stages: stages({ building: [card("t1", "building", [worker("working")])], review: [card("t2", "review", [worker("stuck", { role: "reviewer", basis: "steps" })])] }),
          landed_24h: 3,
          cancelled_24h: 1,
          landed_recent: [{ uid: "t9", title: "Shipped thing" }],
        }),
        lane("repo-a", "fleet/next", { onto_lane: { repo: "repo-a", branch: "fleet/deps" }, stages: stages({ design: [card("t3", "design")] }), newest_ms: NOW - 60 * M }),
      ],
      retired: [],
      landed_onto: [{ onto: "main", count: 2, recent: [{ uid: "t10", title: "Straight to trunk" }, { uid: "t11", title: "Another" }] }],
      unbranched: [card("t4", "waiting")],
      released: [card("t5", "building", [worker("abandoned", { basis: "claim", agent_id: null, role: null, agent_type: null })])],
    },
    { repo: "repo-b", lanes: [lane("repo-b", "fleet/deps", { stages: stages({ ready: [card("t6", "ready")] }) })], retired: [], landed_onto: [], unbranched: [], released: [] },
  ],
});
const text = (html) => html.replaceAll("<!-- -->", "").replace(/<span id="[^"]+" class="explain-text" hidden="">[^<]*<\/span>/g, "");

test("a lane per repository and staging branch, its columns only the stages that hold work", () => {
  const html = text(renderFloor(floor()));
  assert.match(html, /aria-label="Repository repo-a"/);
  assert.match(html, /aria-label="Repository repo-b"/);
  assert.match(html, /aria-label="Lane repo-a · fleet\/deps"/);
  assert.match(html, /aria-label="Lane repo-b · fleet\/deps"/, "one fleet/deps lane in each repository, each naming its repository");
  const deps = html.slice(html.indexOf('aria-label="Lane repo-a · fleet/deps"'), html.indexOf('aria-label="Lane repo-a · fleet/next"'));
  assert.match(deps, /aria-label="Building"/);
  assert.match(deps, /aria-label="Review"/);
  assert.doesNotMatch(deps, /aria-label="Design"|aria-label="Landing"/, "an empty stage draws no column");
  assert.match(html, /fleet\/next<\/code>[\s\S]*?→ [\s\S]*?fleet\/deps/, "a lane that lands on another says which");
  assert.match(html, /fleet\/deps<\/code>[\s\S]*?→ trunk/);
});

test("each agent's verdict is in words, and finished work is a count, its titles only when opened", () => {
  const html = text(renderFloor(floor()));
  assert.match(html, /implementer · working 3m/);
  assert.match(html, /reviewer · stuck\? 3m/);
  assert.match(html, /session · abandoned/);
  assert.match(html, /<details class="floor-landed"><summary>[\s\S]*?3 landed in 24 h · 1 cancelled/);
  assert.doesNotMatch(html, /<details class="floor-landed" open/, "folded: the count first");
  assert.doesNotMatch(html, /data-task="t9"/, "a landed task is never a card");
});

test("the loose sections: not on a branch yet, and released without finishing", () => {
  const html = text(renderFloor(floor()));
  assert.match(html, /aria-label="Not on a branch yet"[\s\S]*?data-task="t4"/);
  assert.match(html, /aria-label="Released without finishing"[\s\S]*?data-task="t5"/);
});

test("a branch that shares no history with trunk is retired: folded, named with its open work, never a lane", () => {
  const f = floor();
  f.repos[0].retired = [{ branch: "fleet/overnight", read_at_ms: NOW - 5 * M, open: [{ uid: "t7", title: "Old build" }, { uid: "t8", title: "Old review" }] }];
  const html = text(renderFloor(f));
  assert.doesNotMatch(html, /aria-label="Lane repo-a · fleet\/overnight"/, "never drawn as a lane");
  assert.doesNotMatch(html, /data-task="t7"|data-task="t8"/, "its open work is never a card");
  assert.match(html, /<details class="floor-loose floor-retired" aria-label="Retired branches"><summary[^>]*>[\s\S]*?Retired branches[\s\S]*?1</);
  assert.doesNotMatch(html, /<details class="floor-loose floor-retired"[^>]* open/, "folded: the count first");
  assert.match(html, /fleet\/overnight<\/span>[\s\S]*?2 open tasks still land on it/);
  // A floor whose only work is on retired branches is not empty: it says what is stranded there.
  const only = { seq: "x", now_ms: NOW, repos: [{ repo: "repo-a", lanes: [], retired: f.repos[0].retired, unbranched: [], released: [] }] };
  assert.doesNotMatch(renderFloor(only), /EMPTY/);
});

const facts = (name, over = {}) => ({
  name,
  local: name,
  remote: `origin/${name}`,
  exists: "both",
  ahead: 3,
  history: "shared",
  unpushed: 0,
  merged: { evidence: "none", commit: null, pr: null, reason: null },
  pr: null,
  ...over,
});
const reads = () =>
  new Map([
    [
      "repo-a",
      {
        kind: "read",
        trunk: "main",
        facts: new Map([
          ["fleet/deps", facts("fleet/deps", { unpushed: 2, pr: { number: 41, state: "open", reason: null } })],
          ["fleet/next", facts("fleet/next", { ahead: 0, pr: { number: 39, state: "merged", reason: null } })],
        ]),
      },
    ],
    ["repo-b", { kind: "unread", why: "repo-b is not a checkout in the repos folder" }],
  ]);

test("each lane's head is its repository and branch, and its state line says ahead, not pushed, its PR and CI", () => {
  const f = floor();
  f.repos[0].lanes[0].ci = { landings: 4, verified_through: 3, red: null };
  const html = text(renderFloor(f, reads()));
  assert.match(html, /floor-lane-head[^>]*>[\s\S]*?repo-a<\/span> · <code>fleet\/deps<\/code>/);
  assert.match(html, /fleet\/deps<\/code>[\s\S]*?→ main/, "lands on the trunk the repository names");
  const deps = html.slice(html.indexOf('aria-label="Lane repo-a · fleet/deps"'), html.indexOf('aria-label="Lane repo-a · fleet/next"'));
  assert.match(deps, /3 commits not in main yet[\s\S]*?2 not pushed[\s\S]*?PR #41 open[\s\S]*?CI green through landing 3 of 4/);
  const next = html.slice(html.indexOf('aria-label="Lane repo-a · fleet/next"'));
  assert.match(next, /nothing to bring into main[\s\S]*?PR #39 merged/);
  assert.doesNotMatch(next.slice(0, next.indexOf("floor-stages")), /not pushed/, "nothing unpushed says nothing");
  // A repository its git could not read says so on each lane, never a guessed count.
  const b = html.slice(html.indexOf('aria-label="Repository repo-b"'));
  assert.match(b, /branch not read/);
  // A red lane names the failing jobs.
  f.repos[0].lanes[0].ci = { landings: 4, verified_through: 2, red: ["CI/test"] };
  assert.match(text(renderFloor(f, reads())), /data-ci="red"[\s\S]*?CI red: CI\/test/);
});

test("each repository's trunk strip names the pull requests into trunk and what landed straight on it in 24 h", () => {
  const html = text(renderFloor(floor(), reads()));
  const strip = html.slice(html.indexOf('aria-label="Trunk of repo-a"'));
  assert.match(strip, /repo-a<\/span> · <code>main<\/code>/);
  assert.match(strip, /Pull requests into main[\s\S]*?fleet\/deps<\/code> [\s\S]*?PR #41 open/);
  assert.doesNotMatch(strip, /PR #39/, "fleet/next lands on fleet/deps, so its pull request is not into main");
  assert.match(strip, /<details class="floor-trunk-line floor-trunk-reached"><summary>[\s\S]*?Landed straight on main in 24 h: 2/);
  assert.match(strip, /Straight to trunk/);
  assert.match(html.slice(html.indexOf('aria-label="Trunk of repo-b"')), /its branches could not be read/);
  // With no window to read through, no git facts are drawn at all: no strip, no state line.
  const bare = text(renderFloor(floor()));
  assert.doesNotMatch(bare, /Trunk of|floor-lane-state/);
});

test("the strip and state line are pure over the read", () => {
  const r = reads().get("repo-a");
  assert.deepEqual(tr.branchesToRead({ lanes: [{ branch: "b" }, { branch: "a" }], retired: [{ branch: "a" }] }), ["a", "b"]);
  assert.equal(tr.repoDir("/r/", "repo-a"), "/r/repo-a");
  assert.equal(tr.repoDir("/r", ""), undefined);
  assert.equal(tr.repoDir("/r", "../x"), undefined);
  assert.deepEqual(
    tr.laneState({ branch: "fleet/old", ci: null }, { kind: "read", trunk: "main", facts: new Map([["fleet/old", facts("fleet/old", { history: "unrelated", ahead: null })]]) }).map((p) => p.kind),
    ["no_pr"],
    "an unrelated branch's ahead count is never shown",
  );
  assert.deepEqual(tr.laneState({ branch: "x", ci: null }, undefined), []);
  assert.equal(tr.trunkStrip({ lanes: [], landed_onto: [] }, r).reached, null);
  // Only lanes onto trunk have a pull request into it, the open ones first.
  const many = {
    kind: "read",
    trunk: "main",
    facts: new Map([
      ["a", facts("a", { pr: { number: 7, state: "merged", reason: null } })],
      ["b", facts("b", { pr: { number: 8, state: "open", reason: null } })],
      ["c", facts("c", { pr: { number: 9, state: "open", reason: null } })],
    ]),
  };
  const lanes = [
    { branch: "a", onto_lane: null },
    { branch: "b", onto_lane: null },
    { branch: "c", onto_lane: { repo: "repo-a", branch: "a" } },
  ];
  assert.deepEqual(
    tr.trunkStrip({ lanes, landed_onto: [] }, many).prs.map((p) => p.number),
    [8, 7],
    "c's pull request is into a, not main",
  );
});

test("an empty floor says so", () => {
  assert.match(renderFloor({ seq: "x", now_ms: NOW, repos: [] }), /EMPTY/);
});

test("the words are the design's", () => {
  assert.deepEqual(Object.values(fl.STAGE_WORDS), ["Design", "Waiting", "Building", "Review", "Ready", "Landing"]);
  assert.equal(fl.VERDICT_WORDS.held_idle, "held, nobody on it");
  assert.equal(fl.finishedWords({ landed_24h: 0, cancelled_24h: 0 }), "");
  assert.deepEqual(
    fl.workersInOrder({ workers: [worker("working"), worker("waiting_on_you"), worker("stopped")] }).map((w) => w.verdict),
    ["waiting_on_you", "working", "stopped"],
    "the one most in need of a look first",
  );
});

test("the session's Work sub-tab shows its floor, with Everything as a list beside it", () => {
  const sessionCard = {
    summary: { session: "s" },
    holds: [],
    agents: [],
    branch: null,
    repo: "repo-a",
  };
  const html = text(renderPage(sessionCard, floor()));
  assert.match(html, /aria-pressed="true"[^>]*>Floor</);
  assert.match(html, /aria-pressed="false"[^>]*>Everything as a list</);
  assert.match(html, /aria-label="Lane repo-a · fleet\/deps"/);
});

// ---- the sprites ------------------------------------------------------------------------------------

test("every sprite frame is 12 by 12 of known pixels, and only a working agent's moves", () => {
  for (const [kind, sprite] of Object.entries(sp.SPRITES)) {
    for (const frame of sprite.frames) {
      assert.equal(frame.length, sp.SPRITE_SIZE, `${kind}: 12 rows`);
      for (const row of frame) {
        assert.equal(row.length, sp.SPRITE_SIZE, `${kind}: ${row} is 12 wide`);
        for (const c of row) assert.ok(c === "." || sp.PALETTE[c] !== undefined, `${kind}: ${c} is in the palette`);
      }
    }
    assert.equal(sprite.frames.length, kind === "working" ? 2 : 1, kind);
  }
  assert.equal(sp.verdictSprite("working"), "working");
  assert.equal(sp.verdictSprite("stopped"), "sitting");
});

test("a sprite is hidden from assistive technology, beside the words that say the same", () => {
  const html = renderFloor(floor());
  const sprites = [...html.matchAll(/<svg class="floor-sprite"[^>]*>/g)].map((m) => m[0]);
  assert.equal(sprites.length, 4, "one per worker (three), and the landed marker");
  for (const svg of sprites) assert.match(svg, /aria-hidden="true"/);
  assert.match(html, /data-sprite="working" data-animated="true"/);
  assert.doesNotMatch(html, /data-sprite="sitting" data-animated/);
  assert.match(text(html), /<\/svg><span class="explained"[^>]*>implementer · working 3m/, "the words beside the sprite");
  assert.match(renderFloor({ seq: "x", now_ms: NOW, repos: [] }), /data-sprite="empty"/);
});

test("the sprites step two frames a second, and hold still under the Motion setting and reduce-motion", () => {
  const css = fs.readFileSync(path.join(renderer, "styles", "floor.css"), "utf8");
  assert.match(css, /\.floor-sprite-sheet \{\s*animation: floor-sprite-frames 1s steps\(2\) infinite;/);
  assert.match(css, /:root\[data-motion="reduced"\] \.floor-sprite-sheet,\s*:root\[data-motion="off"\] \.floor-sprite-sheet \{\s*animation: none;/);
  assert.match(css, /@media \(prefers-reduced-motion: reduce\) \{\s*\.floor-sprite-sheet \{\s*animation: none;/);
});
