//! The Work tab's frame, without a window (the Work tab design, "The frame, top to bottom"): the
//! session's staging branches with their state as the repository tells it, what is slated to land on
//! each in landing order, what is pending on each, the offer for work with no target, and the history
//! fold of merged and gone branches. Then the page's source draws each derived term with its hover.
//
// Bundled with esbuild, as in session-page.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-staging-frame-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const renderer = path.join(here, "..", "src", "renderer", "src");
const w = await load(path.join(renderer, "sessions", "work.ts"));
const ex = await load(path.join(renderer, "explain.ts"));

const PHASES = ["design", "design_review", "implement", "review", "landable", "landed"];
const strategy = {
  name: "design-reviewed",
  pinned: true,
  describe: "d",
  graph: "design-gate",
  phases: PHASES,
  toggles: [
    { name: "approves_design", label: "approves designs", roles: ["operator"] },
    { name: "lands", label: "lands", roles: ["operator"] },
  ],
  repeated_rounds: 2,
  repeated_scope: "file",
  from: "default",
  from_session: null,
};
const hold = (uid, over = {}) => ({
  uid,
  title: `Task ${uid}`,
  status: "in_progress",
  phase: "implement",
  claimed: true,
  claimed_at_ms: 1,
  bound_agents: [],
  strategy,
  unreadable: null,
  branch: null,
  onto: null,
  lead: null,
  pr: null,
  waits_on: [],
  review_rounds: 0,
  group: "",
  group_agents: [],
  ...over,
});
const done = (uid, onto, over = {}) => hold(uid, { status: "done", phase: "landed", claimed: false, onto, ...over });
const MAIN = { agent_id: null, agent_type: null, role: "coordinator", role_from: "credential", assumed: false, grant: null, task: null, task_title: null, live: false, last_event_ms: null };
const implementer = (id, task) => ({ ...MAIN, agent_id: id, agent_type: "jkb-implementer", role: "implementer", task });

const SHA = (c) => c.repeat(40);
/** One branch's facts as `jkb code branches` answers them. */
const facts = (name, over = {}) => ({
  name,
  local: SHA("a"),
  remote: SHA("a"),
  exists: "both",
  ahead: 0,
  unpushed: 0,
  merged: { evidence: "none", commit: null, pr: null, reason: null },
  pr: null,
  ...over,
});
const mergedBy = (pr) => ({ evidence: "merge_commit", commit: SHA("d"), pr, reason: null });
const read = (...f) => ({ ok: true, facts: f, trunk: "main" });
const names = (bs) => bs.map((b) => b.name);

/**
 * The card the operator looked at on 2026-12-18: four landing targets, all merged by pull requests and
 * holding only finished tasks; three tasks in flight with no target recorded; the checkout on one of
 * the merged branches; and the freshly cut staging branch, which one task in design already targets.
 */
function december18() {
  const merged = [
    ["fleet/sessions-feedback", 84],
    ["fleet/sessions-feedback-2", 87],
    ["fleet/sessions-workspace", 83],
    ["fleet/ended-session-and-titles", 88],
  ];
  const holds = [
    ...merged.flatMap(([b], i) => [done(`d${i}a`, b, { branch: `swarm/${i}` }), done(`d${i}b`, b, { branch: `swarm/${i}` })]),
    hold("open1", { branch: "swarm/x" }),
    hold("open2", { branch: "swarm/y", phase: "review" }),
    hold("open3", { branch: "swarm/z", phase: "design_review" }),
    hold("next1", { phase: "design", onto: "fleet/work-manager-and-landing" }),
  ];
  const card = { holds, agents: [MAIN], branch: "fleet/ended-session-and-titles" };
  const answer = read(
    ...merged.map(([b, pr]) => facts(b, { merged: mergedBy(pr), unpushed: b === "fleet/sessions-feedback" ? 1 : 0 })),
    facts("fleet/work-manager-and-landing", { merged: { evidence: "at_trunk", commit: null, pr: null, reason: null } }),
  );
  return { card, answer };
}

test("the 2026-12-18 card: merged branches are history with their pull requests, and the new branch is offered", () => {
  const { card, answer } = december18();
  assert.deepEqual(w.frameBranches(card), [
    "fleet/sessions-feedback",
    "fleet/sessions-feedback-2",
    "fleet/sessions-workspace",
    "fleet/ended-session-and-titles",
    "fleet/work-manager-and-landing",
  ]);
  const f = w.stagingFrame(card, answer, []);
  assert.deepEqual(names(f.open), ["fleet/work-manager-and-landing"], "no merged branch reads as current work");
  assert.equal(f.open[0].state, "new");
  assert.deepEqual(
    f.history.map((b) => [b.name, b.state, b.pr?.number, b.landed]),
    [
      ["fleet/sessions-feedback", "merged", 84, 2],
      ["fleet/sessions-feedback-2", "merged", 87, 2],
      ["fleet/sessions-workspace", "merged", 83, 2],
      ["fleet/ended-session-and-titles", "merged", 88, 2],
    ],
  );
  assert.equal(f.history.find((b) => b.checkout)?.name, "fleet/ended-session-and-titles", "the checkout's merged branch says so in history");
  assert.equal(f.untargeted.groups.length, 3);
  assert.deepEqual(f.untargeted.offer, { onto: "fleet/work-manager-and-landing", others: [] }, "not the checkout's merged branch");
  assert.equal(f.stranded.length, 0);
});

/** The operator's report: tasks still under staging branches already merged to main. */
test("open work whose target is already merged is not drawn under it as current work; it is offered an open branch", () => {
  const card = {
    agents: [MAIN],
    branch: null,
    holds: [done("a", "fleet/old"), hold("b", { onto: "fleet/old", branch: "w/b" }), hold("c", { onto: "fleet/next", branch: "w/c", phase: "review" })],
  };
  const f = w.stagingFrame(card, read(facts("fleet/old", { merged: mergedBy(90) }), facts("fleet/next", { ahead: 2 })), []);
  assert.deepEqual(names(f.open), ["fleet/next"]);
  assert.deepEqual(names(f.history), ["fleet/old"]);
  assert.equal(f.stranded.length, 1);
  assert.equal(f.stranded[0].branch.name, "fleet/old");
  assert.deepEqual(f.stranded[0].groups.flatMap((g) => g.rows.map((r) => r.uid)), ["b"]);
  assert.deepEqual(f.stranded[0].offer, { onto: "fleet/next", others: [] });
  // A target that no longer exists is flagged the same way.
  const gone = w.stagingFrame(card, read(facts("fleet/old", { exists: "none", local: null, remote: null }), facts("fleet/next", { ahead: 2 })), []);
  assert.equal(gone.stranded[0].branch.state, "gone");
});

test("the offer records a target for a group's unfinished tasks only: a landed or cancelled member is never sent", async () => {
  // A stranded swarm group: its lead landed on the merged branch, one member was cancelled, two are open.
  const g = { lead: "lead", group: "lead:lead", branch: "swarm/g", onto: "fleet/old" };
  const card = {
    summary: { session: "s1" },
    agents: [MAIN],
    branch: null,
    holds: [
      done("lead", "fleet/old", g),
      hold("gone", { ...g, status: "cancelled", phase: "cancelled", claimed: false }),
      hold("open1", g),
      hold("open2", { ...g, phase: "review" }),
      hold("n", { onto: "fleet/next" }),
    ],
  };
  const f = w.stagingFrame(card, read(facts("fleet/old", { merged: mergedBy(90) }), facts("fleet/next", { ahead: 1 })), []);
  assert.equal(f.stranded.length, 1);
  assert.equal(f.stranded[0].groups[0].rows.length, 4, "the group is drawn whole");
  assert.deepEqual([...w.offerTasks(f.stranded[0].groups)].sort(), ["open1", "open2"]);
  // Rendered, the button counts what it sends (the same `offerTasks` list its press sends).
  const outfile = path.join(work, "offer-render.cjs");
  await esbuild.build({
    stdin: {
      contents: `import { renderToString } from "react-dom/server";
        import { WorkPage } from "./sessions/WorkPage";
        export const render = (card, read) => renderToString(
          <WorkPage card={card} read={read} selected={undefined} onSelect={() => {}} onDesign={() => {}} onTimeline={() => {}} />);`,
      resolveDir: renderer,
      loader: "tsx",
    },
    bundle: true,
    format: "cjs",
    platform: "node",
    jsx: "automatic",
    outfile,
    logLevel: "silent",
  });
  const html = require(outfile).render(card, read(facts("fleet/old", { merged: mergedBy(90) }), facts("fleet/next", { ahead: 1 })));
  assert.match(html, /Set to land on[^]*?Set for 2 tasks/);
  assert.doesNotMatch(html, /Set for 4 tasks|Set for 3 tasks/);
});

test("with Show finished off, a branch whose work has all finished and that asks nothing is left out", () => {
  const card = {
    agents: [MAIN],
    branch: "fleet/here",
    holds: [hold("o", { onto: "fleet/open" }), done("m", "fleet/spent"), done("p", "fleet/pr"), done("h", "fleet/here")],
  };
  // fleet/spent is known spent: open, its every commit already in trunk, its every task landed.
  const answer = read(
    facts("fleet/open", { ahead: 1 }),
    facts("fleet/spent", { ahead: 0 }),
    facts("fleet/pr", { ahead: 3, pr: { number: 5, state: "open", reason: null } }),
    // The checkout's, spent the same way: kept, as the checkout's branch.
    facts("fleet/here", { ahead: 0 }),
  );
  const known = w.stagingFrame(card, answer, []);
  const off = names(w.visibleBranches(known, false));
  assert.ok(!off.includes("fleet/spent"), "a known spent branch is left out");
  assert.ok(off.includes("fleet/here") && off.includes("fleet/open"), "the checkout's and one with open work are kept");
  assert.ok(off.includes("fleet/pr"), "all landed but open with its pull request: still current");
  assert.deepEqual(names(w.visibleBranches(known, true)), names(known.open), "on: every one");
  assert.ok(names(w.visibleBranches(known, false, "m")).includes("fleet/spent"), "a jump to its task draws it");
  // An unknown branch is drawn with its reason, never folded: a failed or unanswered read hides nothing.
  for (const unread of [undefined, { ok: false, why: "no jkb" }]) {
    const f = w.stagingFrame(card, unread, []);
    assert.deepEqual(names(w.visibleBranches(f, false)), names(f.open), JSON.stringify(unread));
  }
});

test("with Show finished off, the branch the offer names is drawn though its tasks are all finished", () => {
  // fleet/fresh: new, not the checkout's, its one task cancelled — and the only open target offered.
  const card = {
    agents: [MAIN],
    branch: null,
    holds: [hold("x", { onto: "fleet/fresh", status: "cancelled", phase: "cancelled", claimed: false }), hold("u")],
  };
  const f = w.stagingFrame(card, read(facts("fleet/fresh", { merged: { evidence: "at_trunk", commit: null, pr: null, reason: null } })), []);
  assert.equal(f.open[0].state, "new");
  assert.equal(f.untargeted.offer?.onto, "fleet/fresh");
  assert.deepEqual(names(w.visibleBranches(f, false)), ["fleet/fresh"], "the offered branch is on screen");
});

test("a failed or missing read says the pull request is not known, never that there is none", () => {
  const card = { agents: [MAIN], branch: null, holds: [hold("a", { onto: "fleet/a" })] };
  for (const answer of [undefined, { ok: false, why: "jkb code branches failed (exit 2)" }, read()]) {
    const b = w.stagingFrame(card, answer, []).open[0];
    assert.equal(b.pr, null);
    assert.ok(b.prReason !== null, `it says why: ${JSON.stringify(answer)}`);
  }
  // A read that answered and found no pull request is "none known".
  assert.equal(w.stagingFrame(card, read(facts("fleet/a", { ahead: 1 })), []).open[0].prReason, null);
});

test("a tip on trunk's line is merged once a landing onto it is recorded, and new before", () => {
  const atTrunk = { evidence: "at_trunk", commit: null, pr: null, reason: null };
  assert.equal(w.branchState(facts("b", { merged: atTrunk }), true).state, "merged");
  assert.equal(w.branchState(facts("b", { merged: atTrunk }), false).state, "new");
  const card = (landed) => ({ agents: [MAIN], branch: null, holds: [landed ? done("x", "fleet/ff") : hold("x", { onto: "fleet/ff" })] });
  assert.equal(w.stagingFrame(card(true), read(facts("fleet/ff", { merged: atTrunk })), []).history[0].state, "merged");
  assert.equal(w.stagingFrame(card(false), read(facts("fleet/ff", { merged: atTrunk })), []).open[0].state, "new");
});

test("an unknown branch is never folded into history and never offered", () => {
  const card = { agents: [MAIN], branch: null, holds: [done("a", "fleet/q"), hold("b")] };
  for (const answer of [
    undefined,
    { ok: false, why: "jkb code branches failed (exit 1): no jkb" },
    read(facts("fleet/q", { merged: { evidence: "unknown", commit: null, pr: null, reason: "trunk's tree could not be read" } })),
    read(facts("fleet/q", { exists: "unknown" })),
  ]) {
    const f = w.stagingFrame(card, answer, []);
    assert.deepEqual(names(f.open), ["fleet/q"], JSON.stringify(answer));
    assert.equal(f.open[0].state, "unknown");
    assert.ok(f.open[0].reason !== null, "it says why");
    assert.equal(f.history.length, 0);
    assert.equal(f.untargeted.offer, null, "an unknown branch is no target");
  }
});

test("a branch whose tasks all landed but whose pull request is open stays current, with its pull request", () => {
  const card = { agents: [MAIN], branch: null, holds: [done("a", "fleet/pr"), done("b", "fleet/pr")] };
  const f = w.stagingFrame(card, read(facts("fleet/pr", { ahead: 5, pr: { number: 101, state: "open", reason: null } })), []);
  assert.deepEqual(names(f.open), ["fleet/pr"]);
  assert.equal(f.open[0].state, "open");
  assert.deepEqual(f.open[0].pr, { number: 101, state: "open" });
  assert.equal(f.open[0].finished.length, 2);
  // Closed unmerged: drawn with the open ones, as needing a decision.
  const closed = w.stagingFrame(card, read(facts("fleet/pr", { ahead: 5, pr: { number: 101, state: "closed", reason: null } })), []);
  assert.equal(closed.open[0].state, "closed");
  assert.equal(closed.untargeted.offer, null, "a closed branch is not offered");
  // GitHub saying merged is evidence too.
  const merged = w.stagingFrame(card, read(facts("fleet/pr", { ahead: 5, pr: { number: 101, state: "merged", reason: null } })), []);
  assert.equal(merged.history[0].state, "merged");
});

test("slated work is in landing order, and a swarm group sits whole under its furthest task", () => {
  const onto = "fleet/next";
  const card = {
    branch: null,
    agents: [MAIN, implementer("impl-1", "g1")],
    holds: [
      hold("d1", { onto, phase: "design" }),
      hold("w1", { onto, claimed: true }),
      // A swarm's group: its lead is being built, its second task already in review.
      hold("g1", { onto, lead: "g1", group: "lead:g1", group_agents: ["impl-1"], branch: "swarm/g" }),
      hold("g2", { onto, lead: "g1", group: "lead:g1", group_agents: ["impl-1"], branch: "swarm/g", phase: "review" }),
      hold("l1", { onto, phase: "landable" }),
      hold("r1", { onto, phase: "systemic_review" }),
    ],
  };
  const b = w.stagingFrame(card, read(facts(onto, { ahead: 3 })), []).open[0];
  const uids = (bucket) => b.slated[bucket].map((g) => g.rows.map((r) => r.uid).sort());
  assert.deepEqual(uids("landable"), [["l1"]]);
  assert.deepEqual(uids("review"), [["g1", "g2"], ["r1"]], "the group is whole, in review, in the order first held");
  assert.equal(b.slated.building.length, 0, "no part of the group is left in building");
  assert.deepEqual(uids("waiting"), [["w1"]], "a claim alone is not someone building it");
  assert.deepEqual(uids("design"), [["d1"]]);
  assert.deepEqual(w.BUCKETS, ["landable", "review", "building", "waiting", "design"]);
});

test("an implementer on a task puts it in being built", () => {
  const card = { branch: null, agents: [MAIN, implementer("i", "t")], holds: [hold("t", { onto: "fleet/n" })] };
  assert.equal(w.stagingFrame(card, read(facts("fleet/n", { ahead: 1 })), []).open[0].slated.building.length, 1);
});

const request = (id, argv, over = {}) => ({
  id,
  topic: "",
  state: "pending",
  target: "host",
  dir: "/r",
  dir_side: "host",
  argv,
  reason: "",
  session: "s1",
  role: "coordinator",
  timeout_ms: 1,
  created_at: 1,
  expires_at: 2,
  ...over,
});

test("a pending landing and a waiting push appear under the branch they name, and nowhere else", () => {
  const card = { agents: [MAIN], branch: null, holds: [hold("a", { onto: "fleet/a" }), hold("b", { onto: "fleet/b" })] };
  const landing = request("exec-1", [], { kind: "land", land: { repo: "jkb", branch: "swarm/a", onto: "fleet/a" } });
  const push = request("exec-2", ["git", "push", "origin", "fleet/b"]);
  const queue = request("exec-3", ["./scripts/merge-queue.sh", "--gate", "fast", "swarm/x", "fleet/a", "/wt"]);
  const elsewhere = request("exec-4", ["git", "push", "origin", "fleet/zzz"]);
  const ran = request("exec-5", ["git", "push", "origin", "fleet/a"], { state: "done" });
  const f = w.stagingFrame(card, read(facts("fleet/a", { ahead: 1, unpushed: 2 }), facts("fleet/b", { ahead: 1, unpushed: 1 })), [landing, push, queue, elsewhere, ran]);
  const [a, b] = f.open;
  assert.equal(a.pending.landing?.id, "exec-1");
  assert.deepEqual(a.pending.requests.map((v) => v.id), ["exec-3"]);
  assert.equal(a.pending.pushDue, true, "unpushed commits and no push waiting");
  assert.equal(b.pending.landing, null);
  assert.deepEqual(b.pending.requests.map((v) => v.id), ["exec-2"]);
  assert.equal(b.pending.pushDue, false, "its push is waiting on you");
  assert.deepEqual(w.requestBranch(queue), { kind: "queue", branch: "fleet/a" });
  assert.deepEqual(w.requestBranch(push), { kind: "push", branch: "fleet/b" });
  assert.equal(w.requestBranch(request("x", ["git", "push", "--force", "origin", "fleet/b"])), undefined, "a push the grammar refuses names nothing");
});

test("several open branches offer the checkout's first, else the newest targeted, the others choosable; none offers nothing", () => {
  const holds = [hold("a", { onto: "fleet/first" }), hold("b", { onto: "fleet/second" }), hold("u")];
  const answer = read(facts("fleet/first", { ahead: 1 }), facts("fleet/second", { ahead: 1 }), facts("fleet/here", { ahead: 0, merged: { evidence: "at_trunk", commit: null, pr: null, reason: null } }));
  assert.deepEqual(w.stagingFrame({ agents: [MAIN], branch: null, holds }, answer, []).untargeted.offer, { onto: "fleet/second", others: ["fleet/first"] });
  const here = w.stagingFrame({ agents: [MAIN], branch: "fleet/here", holds }, answer, []);
  assert.equal(here.open[0].name, "fleet/here", "the checkout's branch first");
  assert.deepEqual(here.untargeted.offer, { onto: "fleet/here", others: ["fleet/second", "fleet/first"] });
  // A checkout on main, a session branch or a task's work branch is no staging branch.
  for (const branch of ["main", "Main", "task/x", "w/u"]) {
    const card = { agents: [MAIN], branch, holds: [hold("u", { branch: "w/u" })] };
    assert.deepEqual(w.frameBranches(card), [], branch);
    assert.equal(w.stagingFrame(card, read(), []).untargeted.offer, null);
  }
});

test("the page renders a frame: an open branch with a pending landing, untargeted work with its offer, and the history fold", async () => {
  const outfile = path.join(work, "work-page-render.cjs");
  await esbuild.build({
    stdin: {
      contents: `import { renderToString } from "react-dom/server";
        import { WorkPage } from "./sessions/WorkPage";
        export const render = (card, read, requests) => renderToString(
          <WorkPage card={card} read={read} requests={requests} selected={undefined} onSelect={() => {}} onDesign={() => {}} onTimeline={() => {}} onRequest={() => {}} />);`,
      resolveDir: renderer,
      loader: "tsx",
    },
    bundle: true,
    format: "cjs",
    platform: "node",
    jsx: "automatic",
    outfile,
    logLevel: "silent",
  });
  const { render } = require(outfile);
  const card = {
    summary: { session: "s1" },
    agents: [MAIN],
    branch: null,
    holds: [done("old1", "fleet/old"), hold("n1", { onto: "fleet/next", phase: "landable" }), hold("u1")],
  };
  const landing = request("exec-9", [], { kind: "land", state: "running", land: { repo: "jkb", branch: "swarm/n", onto: "fleet/next" } });
  const push = request("exec-10", ["git", "push", "origin", "fleet/next"]);
  const html = render(card, read(facts("fleet/old", { merged: mergedBy(84) }), facts("fleet/next", { ahead: 4, unpushed: 2 })), [landing, push]);
  assert.match(html, /aria-label="Staging branch fleet\/next" data-state="open"/);
  assert.match(html, />4 commits not in main yet<span/);
  assert.match(html, />2 not pushed<span/);
  assert.match(html, />landing now<span/);
  assert.match(html, /waiting on you<span[^]*?Push fleet\/next → origin/);
  assert.doesNotMatch(html, /a push is still to do/, "its push is already waiting");
  assert.match(html, /data-bucket="landable"[^]*?ready to land/);
  assert.match(html, /No branch to land on yet[^]*?Land these on<span[^]*?<code>fleet\/next<\/code>[^]*?Set for 1 task/);
  assert.match(html, /<details class="work-history">[^]*?1 finished staging branch[^]*?<code>fleet\/old<\/code>[^]*?merged into main[^]*?PR #84[^]*?1 landed/);
  assert.doesNotMatch(html, /aria-label="Staging branch fleet\/old"/, "a merged branch is not drawn as current work");
  // Every hover the frame draws is an explanation, not bare text.
  const explained = html.match(/class="explained"/g)?.length ?? 0;
  assert.ok(explained >= 10, `${explained} explained terms`);
});

test("each state and bucket explains itself, and the page draws every derived term with its hover", () => {
  for (const s of ["open", "new", "closed", "merged", "gone", "unknown"]) assert.ok(ex.EXPLAIN.work.state(s).length > 20, s);
  for (const b of w.BUCKETS) assert.ok(ex.EXPLAIN.work.bucket(b).length > 20, b);
  for (const k of ["staging", "ahead", "unpushed", "pushDue", "noPr", "pendingLanding", "pendingRequest", "slated", "untargeted", "offer", "noOffer", "history", "checkout"]) {
    assert.equal(typeof ex.EXPLAIN.work[k], "string", k);
  }
  const page = fs.readFileSync(path.join(renderer, "sessions", "WorkPage.tsx"), "utf8");
  for (const k of ["staging", "state(", "ahead", "unpushed", "pushDue", "prState(", "noPr", "prUnknown(", "pendingLanding", "pendingRequest", "bucket(", "slated", "untargeted", "offer", "noOffer", "history", "stranded("]) {
    assert.ok(page.includes(`EXPLAIN.work.${k}`), `WorkPage draws EXPLAIN.work.${k}`);
  }
  assert.match(w.stagingStateWords({ state: "open", ahead: 3, unpushed: 1 }, "main"), /^3 commits not in main yet, 1 not pushed$/);
  assert.equal(w.historyWords({ landed: 4, cancelled: 1 }), "4 landed, 1 cancelled");
});
