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
const { renderWith } = await bundle(
  "floor-view-with",
  `import { renderToString } from "react-dom/server";
   import { FloorView } from "./floor/WorkFloor";
   export const renderWith = (floor, reads, props = {}) => renderToString(<FloorView floor={floor} reads={reads} onOpen={() => {}} emptyText="EMPTY" {...props} />);`,
);
const { renderPage } = await bundle(
  "work-page-floor",
  `import { renderToString } from "react-dom/server";
   import { WorkPage } from "./sessions/WorkPage";
   export const renderPage = (card, floor) => renderToString(<WorkPage card={card} floor={floor} selected={undefined} onSelect={() => {}} onDesign={() => {}} onTimeline={() => {}} />);`,
);

const NOW = 1_800_000_000_000;
const M = 60_000;
const worker = (verdict, over = {}) => ({ session: "s", session_name: "Coordinator", agent_id: "a1", agent_type: "implementer", role: "implementer", verdict, basis: "transcript", since_ms: NOW - 3 * M, ...over });
const card = (uid, stage, workers = [], over = {}) => ({ uid, title: `Task ${uid}`, stage, stage_since_ms: NOW - 20 * M, why_here: null, group: "g", branch: null, status: "open", claimant: null, workers, ...over });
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
  assert.match(next, /everything here is in main[\s\S]*?PR #39 merged/);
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
  assert.deepEqual(tr.branchesToRead({ lanes: [lane("r", "b"), lane("r", "a")], retired: [{ branch: "a" }] }), ["a", "b"]);
  assert.equal(tr.repoDir("/r/", "repo-a"), "/r/repo-a");
  assert.equal(tr.repoDir("/r", ""), undefined);
  assert.equal(tr.repoDir("/r", "../x"), undefined);
  assert.deepEqual(
    tr.laneState({ branch: "fleet/old", ci: null }, { kind: "read", trunk: "main", facts: new Map([["fleet/old", facts("fleet/old", { history: "unrelated", ahead: null })]]) }).map((p) => p.kind),
    ["unrelated", "no_pr"],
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

// ---- current work first (the Work tab "show current work first" design) ----------------------------

const H = 60 * M;
const D = 24 * H;

/**
 * A coordinator session's floor shaped like the operator's screenshots of 2026-12-31: 22 designer
 * tasks released 6 to 14 days ago, two implementers working on jkb fleet/next, jkb fleet/overnight cut
 * on a history main no longer has, client-site fleet/deps with every card held and idle for 4 days, a
 * 12-agent card, and recent "no repository" work.
 */
const shots = () => {
  const designer = (i) => card(`d${i}`, "design", [worker("stopped", { agent_id: `des${i}`, role: null, agent_type: "jkb-designer", basis: "steps", since_ms: NOW - (6 + (i % 9)) * D })], { stage_since_ms: NOW - (6 + (i % 9)) * D - H });
  const reviewers = Array.from({ length: 11 }, (_, i) => worker("stopped", { agent_id: `rev${i}`, role: "reviewer", agent_type: "jkb-reviewer", basis: "steps", since_ms: NOW - (4 + i) * D }));
  const held = (uid, stage) => card(uid, stage, [worker("held_idle", { agent_id: null, role: null, agent_type: null, basis: "claim", since_ms: NOW - 4 * D })], { stage_since_ms: NOW - 4 * D, claimant: "claude-session:coord" });
  return {
    seq: "shots",
    now_ms: NOW,
    repos: [
      {
        repo: "",
        lanes: [],
        retired: [],
        landed_onto: [],
        unbranched: [card("loose", "waiting", [], { stage_since_ms: NOW - M })],
        released: [],
      },
      {
        repo: "client-site",
        lanes: [lane("client-site", "fleet/deps", { stages: stages({ building: [held("a1", "building")], review: [held("a2", "review")] }), newest_ms: NOW - 4 * D })],
        retired: [],
        landed_onto: [],
        unbranched: [],
        released: [],
      },
      {
        repo: "jkb",
        lanes: [
          lane("jkb", "fleet/next", {
            stages: stages({
              building: [card("i1", "building", [worker("working", { agent_id: "imp1", since_ms: NOW - M })], { stage_since_ms: NOW - 9 * D })],
              review: [card("i2", "review", [worker("working", { agent_id: "imp2", since_ms: NOW - 3 * M }), ...reviewers], { branch: "swarm-task/i2" })],
            }),
            newest_ms: NOW - M,
          }),
          lane("jkb", "fleet/overnight", { stages: stages({ review: [card("o1", "review", [worker("stopped", { since_ms: NOW - 2 * H })])] }), newest_ms: NOW - 2 * H }),
        ],
        retired: [],
        landed_onto: [],
        unbranched: [],
        released: Array.from({ length: 22 }, (_, i) => designer(i)),
      },
    ],
  };
};
const shotReads = () =>
  new Map([
    [
      "jkb",
      {
        kind: "read",
        trunk: "main",
        facts: new Map([
          ["fleet/next", facts("fleet/next", { ahead: 0, pr: null })],
          ["fleet/overnight", facts("fleet/overnight", { ahead: null, history: "unrelated" })],
          ["swarm-task/i2", facts("swarm-task/i2", { ahead: 0, merged: { evidence: "content", commit: "abc", pr: 3, reason: null } })],
        ]),
      },
    ],
  ]);
const repoOf = (f, name) => f.repos.find((r) => r.repo === name);

test("(a) the Now strip holds the agents moving a task and the requests waiting on you, never a stopped or held one", () => {
  const f = shots();
  assert.deepEqual(
    fl.nowItems(f).map((i) => `${i.card.uid}:${i.worker.verdict}`),
    ["i1:working", "i2:working"],
    "the two working implementers, newest first, and nothing else",
  );
  const request = { id: "exec-7", state: "pending", argv: ["git", "push", "origin", "fleet/next"], session: "coord", topic: "t", target: "host", dir: "/r", dir_side: "host", reason: "", role: "", timeout_ms: 1, created_at: 1, expires_at: 2 };
  const done = { ...request, id: "exec-8", state: "done" };
  const items = fl.nowItems(f, [request, done]);
  assert.deepEqual(
    items.map((i) => (i.kind === "request" ? i.request.id : i.card.uid)),
    ["i1", "i2", "exec-7"],
    "a pending request joins it; a finished one does not",
  );
  for (const v of ["stopped", "held_idle", "abandoned"]) {
    const g = { seq: "x", now_ms: NOW, repos: [{ repo: "r", lanes: [], retired: [], landed_onto: [], unbranched: [card("x", "building", [worker(v)])], released: [] }] };
    assert.deepEqual(fl.nowItems(g), [], `${v} never reaches the strip`);
  }
  const html = text(renderWith(f, undefined, { requests: [request] }));
  assert.ok(html.indexOf('aria-label="Now"') < html.indexOf('aria-label="Repository'), "the Now strip comes first");
  const strip = html.slice(html.indexOf('aria-label="Now"'), html.indexOf('aria-label="Repository'));
  assert.match(strip, /implementer · working 3m<\/span> — [\s\S]*?Task i2[\s\S]*?jkb · fleet\/next/);
  assert.match(strip, /waiting on you<\/span>: Push fleet\/next/);
  const empty = { seq: "x", now_ms: NOW, repos: [{ repo: "r", lanes: [], retired: [], landed_onto: [], unbranched: [card("x", "waiting")], released: [] }] };
  assert.match(text(renderWith(empty)), /Nothing is running right now\./);
});

test("(b) what nobody moved in three days folds under Older; a card with a live agent is live however old its stage", () => {
  const f = shots();
  const jkb = fl.splitOlder(repoOf(f, "jkb"), NOW);
  assert.deepEqual(
    jkb.live.lanes.map((l) => l.branch),
    ["fleet/next", "fleet/overnight"],
  );
  assert.equal(jkb.older.released.length, 22, "every designer released 6 to 14 days ago is older");
  assert.equal(jkb.live.released.length, 0);
  const air = fl.splitOlder(repoOf(f, "client-site"), NOW);
  assert.deepEqual(
    air.older.lanes.map((l) => l.branch),
    ["fleet/deps"],
    "held idle for 4 days: older",
  );
  assert.equal(fl.cardOld(repoOf(f, "jkb").lanes[0].stages.building[0], NOW), false, "i1 sat 9 days at its stage, but an agent works on it now");
  assert.equal(fl.cardOld(card("u", "waiting", [], { stage_since_ms: null }), NOW), true, "nothing known is old");
  // A lane with something finished in 24 h, or a request waiting on it, is not old.
  const quiet = lane("r", "fleet/q", { stages: stages({ ready: [card("q", "ready", [], { stage_since_ms: NOW - 5 * D })] }) });
  assert.equal(fl.laneOld(quiet, NOW), true);
  assert.equal(fl.laneOld({ ...quiet, landed_24h: 1 }, NOW), false);
  assert.equal(fl.laneOld(quiet, NOW, new Set(["fleet/q"])), false);
  assert.equal(fl.olderWords({ lanes: [quiet, quiet], unbranched: [], released: Array(18).fill(card("r", "design")) }), "2 branches · 20 tasks");
  const html = text(renderWith(f));
  assert.match(html, /<details class="floor-loose floor-fold floor-older" aria-label="Older than 3 days"><summary[^>]*>[\s\S]*?Older than 3 days[\s\S]*?22 tasks/);
  assert.doesNotMatch(html, /<details[^>]*aria-label="(Older than 3 days|Released without finishing)"[^>]* open/, "both folds closed");
  // A fold follows the selection into it, and never closes behind it.
  const closed = { open: false, revealed: false };
  assert.equal(fl.foldFollows(closed, false), closed, "nothing changed: the same state");
  assert.deepEqual(fl.foldFollows(closed, true), { open: true, revealed: true }, "the selection moved in: opened");
  assert.deepEqual(fl.foldFollows({ open: true, revealed: true }, false), { open: true, revealed: false }, "the selection left: still open");
  assert.deepEqual(fl.foldFollows({ open: true, revealed: false }, false), { open: true, revealed: false }, "opened by hand: kept open");
  assert.deepEqual(fl.foldFollows({ open: false, revealed: true }, false), { open: false, revealed: false }, "closed by hand: kept closed");
  // A jump to a card inside a closed fold opens it.
  assert.match(text(renderWith(f, undefined, { selected: "d3" })), /<details class="floor-loose floor-fold floor-older" aria-label="Older than 3 days" open/);
  const recent = { seq: "x", now_ms: NOW, repos: [{ repo: "r", lanes: [], retired: [], landed_onto: [], unbranched: [], released: [card("rel", "design", [worker("stopped")])] }] };
  assert.match(text(renderWith(recent)), /<details class="floor-loose floor-fold" aria-label="Released without finishing"><summary/, "released work is folded even when recent");
});

test("(c) repositories order by live activity, then newest, and no repository last even when it is newest", () => {
  assert.deepEqual(
    fl.reposInOrder(shots()).map((r) => r.repo),
    ["jkb", "client-site", ""],
  );
  const html = text(renderWith(shots()));
  assert.ok(html.indexOf('aria-label="Repository jkb"') < html.indexOf('aria-label="Repository client-site"'));
  assert.ok(html.indexOf('aria-label="Repository client-site"') < html.indexOf('aria-label="Repository "'));
  // A stopped worker never makes a lane recent: the lane with a live card first.
  const repo = {
    lanes: [lane("r", "dead", { stages: stages({ review: [card("x", "review", [worker("stopped", { since_ms: NOW })], { stage_since_ms: NOW - 5 * D })] }) }), lane("r", "alive", { stages: stages({ building: [card("y", "building", [worker("quiet", { since_ms: NOW - H })], { stage_since_ms: NOW - 2 * D })] }) })],
  };
  assert.deepEqual(
    fl.lanesInOrder(repo).map((l) => l.branch),
    ["alive", "dead"],
  );
});

test("(d) a card shows one agent, the one on it now or else the claim or the last one, with the rest behind +N earlier", () => {
  const i2 = repoOf(shots(), "jkb").lanes[0].stages.review[0];
  const { shown, earlier } = fl.shownWorkers(i2);
  assert.equal(shown.agent_id, "imp2");
  assert.equal(earlier.length, 11);
  assert.deepEqual(
    earlier.slice(0, 2).map((w) => w.agent_id),
    ["rev0", "rev1"],
    "newest first",
  );
  const claimed = card("c", "building", [worker("stopped", { since_ms: NOW }), worker("held_idle", { basis: "claim", agent_id: null, since_ms: NOW - D })]);
  assert.equal(fl.shownWorkers(claimed).shown.verdict, "held_idle", "no live agent: the claim's chip");
  const gone = card("g", "building", [worker("stopped", { agent_id: "old", since_ms: NOW - D }), worker("stopped", { agent_id: "new", since_ms: NOW - H })]);
  assert.equal(fl.shownWorkers(gone).shown.agent_id, "new", "else the newest stopped");
  assert.equal(fl.drawnChips(i2, false, false).length, 1);
  assert.equal(fl.drawnChips(i2, true, false).length, 12, "+N earlier opens them all inline");
  assert.equal(fl.drawnChips(i2, true, true).length, 1, "compact draws one chip");
  const html = text(renderWith(shots()));
  const at = html.indexOf('data-task="i2"');
  const c = html.slice(at, html.indexOf("</li></ul></li>", at));
  assert.equal([...c.matchAll(/class="floor-worker"/g)].length, 1);
  assert.match(c, /aria-expanded="false"[^>]*>\+11 earlier</);
  assert.doesNotMatch(text(renderWith(shots(), undefined, { compact: true })), /\+11 earlier/, "compact has no +N");
});

test("a card title cut to two lines, or one in Compact, has the whole title in its hover card", () => {
  const long = "Work tab shows current work first and folds away the stale history nobody has moved in days";
  const f = floor();
  f.repos[0].lanes[0].stages.building[0].title = long;
  for (const compact of [false, true]) {
    const html = renderWith(f, undefined, { compact });
    const at = html.indexOf('data-task="t1"');
    const c = html.slice(at, html.indexOf("</button>", at));
    // The link stays the one control that takes the focus; the title's text inside it is the
    // explained element (the clamp's box), out of the tab order, described by the whole title.
    assert.match(
      c,
      new RegExp(`<button type="button" class="link floor-card-title"[^>]*><span class="explained floor-card-name" aria-describedby="([^"]+)">${long}<span id="\\1" class="explain-text" hidden="">The full name: ${long}\\.</span></span>$`),
      compact ? "in Compact" : "in the normal card",
    );
    assert.doesNotMatch(c, /floor-card-name"[^>]*tabindex/, "the link takes the focus, not its text");
  }
  const sheet = fs.readFileSync(path.join(renderer, "styles", "floor.css"), "utf8");
  assert.match(sheet, /\.floor-card-name \{[^}]*-webkit-line-clamp: 2;/, "the explained text is what is cut");
  assert.match(sheet, /\.floor-card\[data-compact\] \.floor-card-name \{[^}]*-webkit-line-clamp: 1;/, "to one line in Compact");
  assert.doesNotMatch(sheet, /\.floor-card-title \{[^}]*line-clamp/, "the link itself is never the cut");
});

test("(e) a branch with nothing to bring into trunk says only that, and an unrelated one is retired", () => {
  const read = shotReads().get("jkb");
  const ci = { landings: 96, verified_through: null, red: null };
  assert.deepEqual(
    tr.laneState({ branch: "fleet/next", ci }, read).map((p) => p.words),
    ["everything here is in main"],
    "no 'no pull request yet', no 'CI has verified none'",
  );
  const merged = { kind: "read", trunk: "main", facts: new Map([["b", facts("b", { ahead: 0, unpushed: 1, pr: { number: 3, state: "merged", reason: null } })]]) };
  assert.deepEqual(
    tr.laneState({ branch: "b", ci: { landings: 2, verified_through: 1, red: ["CI/test"] } }, merged).map((p) => p.words),
    ["everything here is in main", "PR #3 merged", "CI red: CI/test"],
    "a known PR and red CI are still said",
  );
  const moved = tr.retiredByRead(repoOf(shots(), "jkb"), read, NOW);
  assert.deepEqual(
    moved.lanes.map((l) => l.branch),
    ["fleet/next"],
  );
  assert.deepEqual(moved.retired, [{ branch: "fleet/overnight", read_at_ms: NOW, open: [{ uid: "o1", title: "Task o1" }] }]);
  assert.equal(tr.retiredByRead(repoOf(shots(), "jkb"), undefined, NOW).lanes.length, 2, "with no read, nothing moves");
  // An unrelated lane an agent works on, or a request waits on, stays drawn, saying it shares no history.
  const busy = repoOf(shots(), "jkb");
  busy.lanes[1].stages.review[0].workers = [worker("working")];
  assert.deepEqual(
    tr.retiredByRead(busy, read, NOW).lanes.map((l) => l.branch),
    ["fleet/next", "fleet/overnight"],
  );
  assert.deepEqual(
    tr.retiredByRead(repoOf(shots(), "jkb"), read, NOW, new Set(["fleet/overnight"])).lanes.map((l) => l.branch),
    ["fleet/next", "fleet/overnight"],
  );
  assert.deepEqual(
    tr.laneState({ branch: "fleet/overnight", ci: null }, read).map((p) => p.words),
    ["shares no history with main", "no pull request yet"],
  );
  const busyFloor = shots();
  repoOf(busyFloor, "jkb").lanes[1].stages.review[0].workers = [worker("working")];
  assert.match(text(renderWith(busyFloor, shotReads())), /aria-label="Lane jkb · fleet\/overnight"[\s\S]*?shares no history with main/);
  const html = text(renderWith(shots(), shotReads()));
  assert.doesNotMatch(html, /aria-label="Lane jkb · fleet\/overnight"/);
  assert.match(html, /aria-label="Retired branches"[\s\S]*?fleet\/overnight<\/span>[\s\S]*?1 open task still lands on it/);
});

test("(f) drifted bookkeeping is flagged: a claim idle over 24 h, and built work already in trunk", () => {
  const held = (age, workers = []) => card("h", "building", [worker("held_idle", { basis: "claim", agent_id: null, since_ms: NOW - age }), ...workers], { claimant: "claude-session:coord", stage_since_ms: NOW - age });
  assert.deepEqual(fl.cardFlags(held(25 * H), NOW, undefined), [{ kind: "stale_claim", words: "idle 25h", owner: "claude-session:coord" }]);
  assert.deepEqual(fl.cardFlags(held(23 * H), NOW, undefined), []);
  // Idleness, not the claim's age: a claim held 5 days whose agent stopped 10 minutes ago is not stale.
  const recent = held(5 * D, [worker("stopped", { since_ms: NOW - 10 * M })]);
  assert.equal(fl.shownWorkers(recent).shown.verdict, "held_idle", "the claim's chip is the one shown");
  assert.deepEqual(fl.cardFlags(recent, NOW, undefined), [], "nothing is stale ten minutes after an agent stopped");
  assert.deepEqual(fl.cardFlags({ ...recent, stage_since_ms: NOW - 2 * H, workers: [recent.workers[0]] }, NOW, undefined), [], "nor two hours after its stage moved");
  // What Let it go says once task.release answered.
  assert.equal(fl.releaseWords({ ok: true, value: { result: "released", released: true } }), undefined);
  assert.match(fl.releaseWords({ ok: true, value: { result: "released", released: false } }), /^The claim had already moved/);
  assert.equal(fl.releaseWords({ ok: false, error: { message: "forbidden" } }), "forbidden");
  const live = card("l", "building", [worker("working"), worker("held_idle", { basis: "claim", agent_id: null, since_ms: NOW - 5 * D })]);
  assert.deepEqual(fl.cardFlags(live, NOW, undefined), [], "an agent on it now: no flag");
  const inTrunk = facts("b", { merged: { evidence: "merge_commit", commit: "c0ffee", pr: 12, reason: null } });
  const built = (stage) => card("m", stage, [], { branch: "b" });
  for (const stage of ["review", "ready", "landing"]) assert.deepEqual(fl.cardFlags(built(stage), NOW, inTrunk, "main"), [{ kind: "merged", words: "its work is already in main", pr: 12, commit: "c0ffee" }], stage);
  const working = card("w", "review", [worker("working")], { branch: "b" });
  assert.deepEqual(fl.cardFlags(working, NOW, inTrunk), [], "never while an agent is on it");
  for (const stage of ["design", "waiting", "building"]) assert.deepEqual(fl.cardFlags(built(stage), NOW, inTrunk), [], `${stage} is not built`);
  for (const evidence of ["at_trunk", "none", "unknown"]) assert.deepEqual(fl.cardFlags(built("review"), NOW, facts("b", { merged: { evidence, commit: null, pr: null, reason: null } })), [], evidence);
  // Drawn: the stale claim with "Let it go" only when the owner is known, and Record as landed.
  const html = text(renderWith(shots(), shotReads()));
  const a1 = html.slice(html.indexOf('data-task="a1"'));
  assert.match(a1, /data-flag="stale_claim"[\s\S]*?idle 4d[\s\S]*?Let it go/);
  const i2 = html.slice(html.indexOf('data-task="i2"'));
  assert.doesNotMatch(i2.slice(0, i2.indexOf("data-task=", 10)), /data-flag="merged"/, "an agent works on it: no Record as landed");
  const idle = shots();
  const card2 = repoOf(idle, "jkb").lanes[0].stages.review[0];
  card2.workers = card2.workers.filter((w) => w.verdict === "stopped");
  const idleHtml = text(renderWith(idle, shotReads()));
  const i2b = idleHtml.slice(idleHtml.indexOf('data-task="i2"'));
  assert.match(i2b.slice(0, i2b.indexOf("data-task=", 10)), /data-flag="merged"[\s\S]*?its work is already in main[\s\S]*?Record as landed/);
  const anon = shots();
  repoOf(anon, "client-site").lanes[0].stages.building[0].claimant = null;
  const b = text(renderWith(anon));
  const a1b = b.slice(b.indexOf('data-task="a1"'), b.indexOf('data-task="a2"'));
  assert.match(a1b, /idle 4d/);
  assert.equal([...a1b.matchAll(/held, nobody on it/g)].length, 1, "the chip says it once; the flag does not repeat it");
  assert.doesNotMatch(a1b, /Let it go/, "an older daemon names no owner: no button");
});

test("(g) the read names every lane branch before any card branch, within its bound", () => {
  const cards = Array.from({ length: 80 }, (_, i) => card(`c${i}`, "review", [], { branch: `swarm-task/${String(i).padStart(2, "0")}` }));
  const lanes = Array.from({ length: 10 }, (_, i) => lane("r", `fleet/${i}`));
  lanes[0] = { ...lanes[0], stages: stages({ review: cards }) };
  const names = tr.branchesToRead({ lanes, retired: [{ branch: "fleet/old" }], unbranched: [card("u", "ready", [], { branch: "fleet/0" })], released: [] });
  assert.equal(names.length, tr.MAX_READ_BRANCHES);
  for (const l of lanes) assert.ok(names.includes(l.branch), l.branch);
  assert.ok(names.includes("fleet/old"));
  assert.equal(new Set(names).size, names.length, "each once");
  assert.ok(!names.includes("swarm-task/79"), "the overflow costs card branches");
  assert.deepEqual(
    tr.branchesToRead({ lanes: [lane("r", "a", { stages: stages({ building: [card("x", "building", [], { branch: "w" })] }) })], retired: [] }),
    ["a"],
    "a card not yet built is not read",
  );
});
