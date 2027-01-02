//! The Work tab shows what is true now (the Work tab design, "the Work tab shows live state, order and
//! dependencies, not history"): a row names its one actor by the phase-role rule from the work state,
//! a group's line names its current holders only, a record a step behind its status draws the status's
//! step with a mark, each row says how long it has been where it is and what it holds up, ready work is
//! numbered in landing order with why each waits, an adopted checkout reads as one, and a group's branch
//! already in trunk says so. Pure rules first, then the page rendered without a window.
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
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-work-live-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const renderer = path.join(here, "..", "src", "renderer", "src");
const w = await load(path.join(renderer, "sessions", "work.ts"));
const ws = await load(path.join(renderer, "sessions", "workspace.ts"));
const ex = await load(path.join(renderer, "explain.ts"));

const H = 3_600_000;
const NOW = 1_800_000_000_000;
const PHASES = ["design", "design_review", "implement", "review", "landable", "landed"];
const strategy = {
  name: "design-reviewed",
  pinned: true,
  describe: "d",
  graph: "design-gate",
  phases: PHASES,
  toggles: [
    { name: "approves_design", label: "approves designs", roles: ["operator"] },
    { name: "lands", label: "lands", roles: ["coordinator"] },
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
  claimed_at_ms: NOW - 5 * H,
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
  touched_ms: null,
  blocks: [],
  phase_since_ms: null,
  lag: null,
  waits_since_ms: null,
  earlier: false,
  work: null,
  grant: null,
  ...over,
});
const MAIN = { agent_id: null, agent_type: null, role: "coordinator", role_from: "credential", assumed: false, grant: null, task: null, task_title: null, live: false, last_event_ms: null, started_ms: null, last_active_ms: null, ended_ms: null };
const sub = (id, role, over = {}) => ({ ...MAIN, agent_id: id, agent_type: `jkb-${role}`, role, ...over });
const worker = (id, role, over = {}) => ({ session: "s1", session_name: "s1", agent_id: id, role, agent_type: `jkb-${role}`, since_ms: NOW - H, in_tool_call: false, ...over });
const active = (...who) => ({ state: "active", who });

// ---- a row's one actor ------------------------------------------------------------------------------

test("a row names the actor whose role is its step's: the implementer on an implement-phase task, not a designer", () => {
  const agents = [MAIN, sub("d", "designer", { last_active_ms: NOW }), sub("i", "implementer", { last_active_ms: NOW - H })];
  const row = w.taskRow(hold("t", { work: active(worker("d", "designer"), worker("i", "implementer")) }), agents, false, NOW);
  assert.deepEqual(row.right, { kind: "agent", name: "jkb-implementer", live: false }, "the designer is newer, but the step is building");
  // In review, the reviewer; with no role matching, the one in a tool call, else the newest.
  const review = w.taskRow(hold("t", { phase: "review", work: active(worker("i", "implementer"), worker("r", "reviewer")) }), agents, false, NOW);
  assert.equal(review.right.name, "jkb-reviewer");
  const busy = w.taskRow(hold("t", { phase: "landable", work: active(worker("d", "designer"), worker("i", "implementer", { in_tool_call: true })) }), agents, false, NOW);
  assert.deepEqual(busy.right, { kind: "agent", name: "jkb-implementer", live: true });
  const newest = w.taskRow(hold("t", { phase: "landable", work: active(worker("i", "implementer"), worker("d", "designer")) }), agents, false, NOW);
  assert.equal(newest.right.name, "jkb-designer", "the most recently active, from the session's own agents");
  // An older daemon, with no work state: the bindings, with the same preference.
  const bound = [MAIN, sub("d", "designer", { task: "t", live: true }), sub("i", "implementer", { task: "t" })];
  assert.equal(w.agentOn(hold("t"), bound).agent_id, "i", "the implementer, though the designer is in a tool call");
});

// ---- a group's line: the current holders only ---------------------------------------------------------

test("a group's line names each role on it now once, in phase order, and none that worked on it before", () => {
  const agents = [MAIN, sub("d1", "designer", { task: "a" }), sub("d2", "designer", { task: "a" }), sub("i", "implementer"), sub("r", "reviewer")];
  const holds = [
    hold("a", { bound_agents: ["d1", "d2"], work: active(worker("r", "reviewer"), worker("i", "implementer")) }),
    hold("b", { phase: "review", review_rounds: 2, work: active(worker("i", "implementer", { in_tool_call: true })) }),
  ];
  assert.equal(w.groupState(holds, agents, NOW), "implementer working ← · reviewer on it · review round 2", "the implementer on both tasks is one entry; bound designers are history");
  assert.equal(w.groupState([hold("a", { work: active(worker("r1", "reviewer"), worker("r2", "reviewer")) })], agents, NOW), "2 reviewers on it");
  // Nobody on it: the step that waits, else that it is claimed, idle since.
  assert.equal(w.groupState([hold("a", { phase: "review", work: { state: "waiting" } })], agents, NOW), "no reviewer on it");
  const claimed = { state: "claimed", holder: { claimant: "s1", session: "s1", session_name: "s1", session_state: "live" }, idle_since_ms: NOW - 2 * H, holder_ended: false, sent: null };
  assert.equal(w.groupState([hold("a", { phase: "design", work: claimed })], agents, NOW), "claimed, nobody on it now, idle 2 h");
  assert.deepEqual(w.onWords([sub("r", "reviewer"), sub("x", "tester"), sub("d", "designer"), sub("i", "implementer")]), ["designer on it", "implementer on it", "reviewer on it", "tester on it"]);
});

// ---- a record a step behind ---------------------------------------------------------------------------

test("a row whose status was moved past its workflow record draws the status's step, marked", () => {
  // The measured ui-gate-corepack sequence: start, note, override to needs_review; the phase stayed design.
  const lagged = hold("t", { phase: "design", status: "needs_review", lag: { status: "needs_review", implied: "review" }, phase_since_ms: NOW - 2 * H, touched_ms: NOW - 2 * H });
  const row = w.taskRow(lagged, [MAIN], false, NOW);
  assert.equal(row.bar.current, PHASES.indexOf("review"), "the bar at review, not at design");
  assert.equal(row.phase, "in review");
  assert.deepEqual(row.lag, { status: "needs_review", implied: "review" });
  assert.equal(row.notStarted, false);
  assert.equal(w.rowTimeWords(row.time), "in review for 2 h", "its step started at the status move");
  assert.match(ex.EXPLAIN.work.lag("designing"), /moved by hand[^]*still says designing\.$/);
  const landed = w.taskRow(hold("u", { phase: "implement", status: "done", lag: { status: "done", implied: "landed" } }), [MAIN], false, NOW);
  assert.equal(landed.bar.done, landed.bar.steps.length);
  // A record that agrees is drawn as before.
  assert.equal(w.taskRow(hold("v", { phase: "review", status: "needs_review" }), [MAIN], false, NOW).lag, null);
});

// ---- time, and dependencies both ways -----------------------------------------------------------------

test("a row says how long it has been in its step, its later last activity, and what it has waited on first", () => {
  const t = (over) => w.rowTime(hold("t", over), NOW, false);
  assert.equal(w.rowTimeWords(t({ phase: "review", phase_since_ms: NOW - 2 * H, touched_ms: NOW - 2 * H })), "in review for 2 h", "the step's own move is its last activity: said once");
  assert.equal(
    w.rowTimeWords(t({ phase: "review", phase_since_ms: NOW - 5 * H, touched_ms: NOW - 3 * H })),
    "in review for 5 h · last activity 3 h ago",
    "something happened since the step began",
  );
  assert.equal(w.rowTimeWords(t({ touched_ms: NOW - 40 * 60_000 })), "last activity 40 min ago", "no step start recorded");
  assert.equal(t({}), null, "nothing recorded, nothing said");
  // Waiting on a dependency comes first, from the later of its step's start and the edge's.
  const waits = t({ phase: "implement", phase_since_ms: NOW - 3 * H, waits_on: [{ uid: "d", title: "The ui gate" }, { uid: "e", title: "E" }], waits_since_ms: NOW - 9 * H });
  assert.equal(w.rowTimeWords(waits), "waiting on The ui gate +1 for 3 h · being built for 3 h");
  assert.equal(w.spanWords(30_000), "under a minute");
  assert.equal(w.spanWords(50 * H), "2 days");
  // What it holds up.
  const blocks = (n) => ({ blocks: Array.from({ length: n }, (_, i) => ({ uid: `b${i}`, title: `B${i}` })) });
  assert.equal(w.blocksWords(blocks(1)), "holds up B0");
  assert.equal(w.blocksWords(blocks(3)), "holds up B0 +2");
  assert.equal(w.blocksWords(blocks(0)), undefined);
  assert.deepEqual(w.taskRow(hold("t", blocks(2)), [MAIN], false, NOW).blocks.length, 2);
});

// ---- branch names ---------------------------------------------------------------------------------------

test("an adopted Claude Code checkout reads as the agent's own checkout; a named branch is itself", () => {
  assert.deepEqual(w.branchLabel("worktree-agent-ac51ef3292f04cb2e"), { text: "the agent's own checkout", adopted: true });
  assert.deepEqual(w.branchLabel("swarm-task/x"), { text: "swarm-task/x", adopted: false });
  assert.deepEqual(w.branchLabel("fleet/x"), { text: "fleet/x", adopted: false });
  assert.match(ex.EXPLAIN.work.adopted("worktree-agent-ac51ef3292f04cb2e", "fleet/x"), /not on a named branch \("worktree-agent-ac51ef3292f04cb2e"\)\. It lands on fleet\/x like any other\./);
});

// ---- landing order, and a branch already in trunk -----------------------------------------------------------

const SHA = (c) => c.repeat(40);
const facts = (name, over = {}) => ({ name, local: SHA("a"), remote: SHA("a"), exists: "both", ahead: 1, unpushed: 0, merged: { evidence: "none", commit: null, pr: null, reason: null }, pr: null, ...over });
const read = (...f) => ({ ok: true, facts: f, trunk: "main" });
const landRow = (branch, state, over = {}) => ({
  id: `exec-${branch}`,
  topic: "",
  state,
  target: "container",
  dir: "/r",
  dir_side: "container",
  argv: [],
  reason: "",
  session: "other",
  role: "coordinator",
  timeout_ms: 1,
  created_at: NOW - H,
  expires_at: NOW + H,
  kind: "land",
  land: { repo: "jkb", branch, onto: "fleet/next" },
  ...over,
});

test("ready work is numbered oldest-landable first, each with why it waits; another branch's landing holds the slot", () => {
  const ready = (uid, since, over = {}) => hold(uid, { phase: "landable", status: "needs_review", onto: "fleet/next", branch: `swarm-task/${uid}`, phase_since_ms: since, review_rounds: 1, ...over });
  const card = { agents: [MAIN], branch: null, repo: "jkb", holds: [ready("late", NOW - H), ready("early", NOW - 4 * H), hold("building", { onto: "fleet/next" })] };
  const free = w.stagingFrame(card, read(facts("fleet/next")), [], [], NOW).open[0];
  assert.deepEqual(
    free.landables.map((l) => [l.position, l.group.rows[0].uid, l.reason.kind]),
    [
      [1, "early", "next"],
      [2, "late", "next"],
    ],
  );
  const busy = w.stagingFrame(card, read(facts("fleet/next")), [], [landRow("swarm-task/early", "running", { started_at: NOW - 600_000 }), landRow("x", "pending", { land: { repo: "other", branch: "x", onto: "y" } })], NOW).open[0];
  assert.deepEqual(busy.landables[0].reason, { kind: "landing_now", state: "running", since_ms: NOW - 600_000 });
  assert.deepEqual(busy.landables[1].reason, { kind: "slot_held", by_branch: "swarm-task/early", since_ms: NOW - 600_000 }, "another repository's landing holds no slot here");
  // Landing it is the operator's alone: waiting on you.
  const mine = { ...card, holds: card.holds.map((h) => ({ ...h, strategy: { ...strategy, toggles: [{ name: "lands", label: "lands", roles: ["operator"] }] } })) };
  assert.equal(w.stagingFrame(mine, read(facts("fleet/next")), [], [], NOW).open[0].landables[0].reason.kind, "you");
});

test("a group whose own branch is already in trunk says so, and its branch is read with the staging branches", () => {
  const card = {
    agents: [MAIN],
    branch: null,
    holds: [hold("m", { phase: "design", onto: "fleet/next", branch: "macos-build", pr: 91, review_rounds: 1 }), hold("o", { onto: "fleet/next", branch: "swarm-task/o" })],
  };
  assert.deepEqual(w.readBranches(card), ["fleet/next", "macos-build", "swarm-task/o"]);
  // A read naming more than main's bound is refused whole, staging branches and all: group branches
  // fill what is left, never past it.
  const many = { agents: [MAIN], branch: null, holds: Array.from({ length: 80 }, (_, i) => hold(`g${i}`, { onto: i < 3 ? `fleet/s${i}` : "fleet/s0", branch: `swarm-task/g${i}` })) };
  const names = w.readBranches(many);
  assert.equal(names.length, w.READ_BRANCHES_MAX);
  assert.deepEqual(names.slice(0, 3), ["fleet/s0", "fleet/s1", "fleet/s2"], "the staging branches first");
  assert.equal(fs.readFileSync(path.join(here, "..", "src", "main", "branchReads.ts"), "utf8").match(/MAX_BRANCHES = (\d+)/)[1], String(w.READ_BRANCHES_MAX), "the same bound as main's");
  const frame = w.stagingFrame(card, read(facts("fleet/next"), facts("macos-build", { merged: { evidence: "merge_commit", commit: SHA("d"), pr: 91, reason: null } }), facts("swarm-task/o")), [], [], NOW);
  const groups = w.BUCKETS.flatMap((k) => frame.open[0].slated[k]);
  const byBranch = Object.fromEntries(groups.map((g) => [g.branch, g.inTrunk]));
  assert.deepEqual(byBranch["macos-build"], { pr: 91, commit: SHA("d"), trunk: "main", tasks: ["m"] });
  assert.equal(byBranch["swarm-task/o"], null, "open work not in trunk");
  // The 2026-12-28 card: a branch cut from a staging branch that has since merged, nothing built on it
  // yet, carries the same merge-commit evidence, naming no pull request of its own. It holds no work, so
  // it is not offered as landed; once its work is built (in review), it is.
  const cut = (over) => ({ agents: [MAIN], branch: null, holds: [hold("w", { phase: "implement", onto: "fleet/next", branch: "swarm-task/w", ...over })] });
  const fresh = read(facts("fleet/next"), facts("swarm-task/w", { ahead: 0, merged: { evidence: "merge_commit", commit: SHA("c"), pr: null, reason: null } }));
  const groupOf = (f) => w.BUCKETS.flatMap((k) => f.open[0].slated[k])[0];
  assert.equal(groupOf(w.stagingFrame(cut({}), fresh, [], [], NOW)).inTrunk, null, "nothing of its own on it");
  assert.equal(groupOf(w.stagingFrame(cut({ phase: "design", status: "needs_review", lag: { status: "needs_review", implied: "review" } }), fresh, [], [], NOW)).inTrunk.commit, SHA("c"), "its work built: in review");
  assert.equal(groupOf(w.stagingFrame(cut({ review_rounds: 1 }), fresh, [], [], NOW)).inTrunk.trunk, "main");
  const forge = read(facts("fleet/next"), facts("swarm-task/w", { ahead: 0, merged: { evidence: "content", commit: null, pr: null, reason: null }, pr: { number: 7, state: "merged", reason: null } }));
  assert.equal(groupOf(w.stagingFrame(cut({ review_rounds: 1 }), forge, [], [], NOW)).inTrunk.pr, 7, "the forge says its own pull request merged");
  assert.equal(groupOf(w.stagingFrame(cut({}), forge, [], [], NOW)).inTrunk, null, "a merged pull request proves nothing of a task not yet built");
  // A mixed group on such a branch: its lead settled (done by hand, so its record lags to landed; or
  // landed) and a member not yet built. The settled lead says nothing of the member: no proof, and
  // nothing to close. With a built member too, only that one is offered.
  const mixed = (lead, ...more) => ({ agents: [MAIN], branch: null, holds: [lead, ...more].map((h) => ({ ...h, lead: "L", group: "lead:L", onto: "fleet/next", branch: "swarm-task/w" })) });
  const byHand = hold("L", { status: "done", phase: "implement", lag: { status: "done", implied: "landed" }, claimed: false });
  const landed = hold("L", { status: "done", phase: "landed", claimed: false });
  const unbuilt = hold("u", { phase: "design" });
  for (const lead of [byHand, landed]) {
    const g = w.BUCKETS.flatMap((k) => w.stagingFrame(mixed(lead, unbuilt), fresh, [], [], NOW).open[0].slated[k]).find((x) => x.rows.some((r) => r.uid === "u"));
    assert.equal(g.inTrunk, null, `${lead.phase}: an unbuilt member is never offered`);
  }
  const built = hold("b", { phase: "review", review_rounds: 1 });
  const g = w.BUCKETS.flatMap((k) => w.stagingFrame(mixed(byHand, unbuilt, built), fresh, [], [], NOW).open[0].slated[k]).find((x) => x.rows.some((r) => r.uid === "u"));
  assert.deepEqual(g.inTrunk.tasks, ["b"], "only the built member");
  assert.match(ex.EXPLAIN.work.inTrunk(91), /already in the default branch, through pull request #91, but jkb has not recorded/);
});

// ---- the header -------------------------------------------------------------------------------------------

/**
 * The 2026-12-21 card, as measured: 89 subagents with no end recorded, three of them really running;
 * a lagged hold; an adopted checkout as a group's branch.
 */
function december21() {
  const ghosts = Array.from({ length: 86 }, (_, i) =>
    sub(`g${i}`, i % 2 === 0 ? "designer" : "reviewer", { last_active_ms: NOW - (40 + i) * H, started_ms: NOW - (41 + i) * H, task: `t${i % 3}` }),
  );
  const live = [sub("i1", "implementer", { last_active_ms: NOW - 60_000, live: true }), sub("i2", "implementer", { last_active_ms: NOW - 120_000 }), sub("r1", "reviewer", { last_active_ms: NOW - 300_000 })];
  const agents = [MAIN, ...ghosts, ...live];
  const holds = [
    hold("t0", { branch: "worktree-agent-ac51ef3292f04cb2e", onto: "fleet/instrumentation-and-loop", touched_ms: NOW - 60_000, work: active(worker("g0", "designer"), worker("i1", "implementer", { in_tool_call: true })) }),
    hold("t1", { branch: "swarm-task/b", onto: "fleet/instrumentation-and-loop", touched_ms: NOW - 3 * H, work: active(worker("g2", "designer"), worker("i2", "implementer")) }),
    hold("t2", { phase: "design", status: "needs_review", lag: { status: "needs_review", implied: "review" }, onto: "fleet/instrumentation-and-loop", touched_ms: NOW - 5 * H, phase_since_ms: NOW - 5 * H }),
  ];
  return { agents, holds, branch: null };
}

test("the 2026-12-21 card: the header lists every running agent with its last activity, and no row names a designer on work being built", () => {
  const card = december21();
  const list = ws.runningList(card);
  assert.equal(list.length, 89, "every subagent with no end is listed, none judged finished by its age");
  assert.equal(list[0].name, "jkb-implementer", "the most recently active first");
  assert.ok(list.every((e) => e.last_active_ms !== null));
  const said = ex.EXPLAIN.sessions.running(list, NOW);
  assert.match(said, /^Running now, most recently active first: jkb-implementer, last active 1 min ago, in a tool call now;/);
  assert.match(said, /; 84 more, the quietest last active 5 days ago\./);
  assert.equal(ws.lastActivity(card), NOW - 60_000);
  for (const h of card.holds.filter((x) => x.phase === "implement")) {
    const row = w.taskRow(h, card.agents, false, NOW);
    assert.equal(row.right.kind, "agent");
    assert.doesNotMatch(row.right.name, /designer/, `${h.uid} names ${row.right.name}`);
  }
  const tree = w.workTree(card);
  const lagged = tree.flatMap((l) => l.groups).flatMap((g) => g.rows).find((r) => r.uid === "t2");
  assert.equal(lagged.phase, "in review");
});

// ---- the page, rendered -------------------------------------------------------------------------------------

test("the page numbers ready work with reasons, links what a row holds up, opens a group's history, and explains each new term", async () => {
  const outfile = path.join(work, "work-page-live.cjs");
  await esbuild.build({
    stdin: {
      contents: `import { renderToString } from "react-dom/server";
        import { WorkPage } from "./sessions/WorkPage";
        export const render = (card, read, requests, landings) => renderToString(
          <WorkPage card={card} read={read} requests={requests} landings={landings} selected={undefined} onSelect={() => {}} onDesign={() => {}} onTimeline={() => {}} />);`,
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
    repo: "jkb",
    holds: [
      hold("a", { phase: "landable", status: "needs_review", onto: "fleet/next", branch: "worktree-agent-ac51ef3292f04cb2e", phase_since_ms: Date.now() - 2 * H, blocks: [{ uid: "c", title: "Task c" }, { uid: "z", title: "Elsewhere" }] }),
      hold("b", { phase: "landable", status: "needs_review", onto: "fleet/next", branch: "swarm-task/b", phase_since_ms: Date.now() - H, waits_on: [{ uid: "z", title: "Elsewhere" }] }),
      hold("c", { phase: "design", status: "needs_review", lag: { status: "needs_review", implied: "review" }, onto: "fleet/next", branch: "macos-build", waits_on: [{ uid: "a", title: "Task a" }] }),
    ],
  };
  const html = render(card, read(facts("fleet/next"), facts("macos-build", { merged: { evidence: "content", commit: SHA("e"), pr: 91, reason: null } })), [], []);
  assert.match(html, /<ol class="work-landables"[^]*?>1\.<span[^]*?>next<span[^]*?the agent(?:&#x27;|')s own checkout[^]*?>2\.<span[^]*?>waits on<span[^]*?Elsewhere<\/button>/);
  assert.match(html, /holds up<span[^]*?<button type="button" class="link task-link"[^>]*>Task c<\/button> \+1/);
  assert.match(html, />history<\/button>/);
  assert.match(html, /its branch is already in main \(PR #91\), but jkb has not recorded it as landed[^]*?Record as landed<\/button>/);
  assert.match(html, /class="explained explained-mark task-lag"/, "the lagged row's mark");
  // Each new term is an explanation, never bare text.
  for (const k of ["position", "landingReason(", "holdsUp", "waitsLink", "time(", "lag(", "adopted(", "inTrunk(", "recordLanded", "historyLink"]) {
    const file = k === "recordLanded" ? ["floor", "RecordLanded.tsx"] : ["sessions", k === "position" || k === "landingReason(" || k === "adopted(" || k === "inTrunk(" || k === "historyLink" ? "WorkPage.tsx" : "TaskRows.tsx"];
    const src = fs.readFileSync(path.join(renderer, ...file), "utf8");
    assert.ok(src.includes(`EXPLAIN.work.${k}`), `EXPLAIN.work.${k} is drawn`);
  }
  const tab = fs.readFileSync(path.join(renderer, "tabs", "SessionsTab.tsx"), "utf8");
  assert.match(tab, /EXPLAIN\.sessions\.running\(running, now\)/);
  assert.match(tab, /EXPLAIN\.sessions\.lastActivity/);
  assert.match(fs.readFileSync(path.join(renderer, "DaemonStatus.tsx"), "utf8"), /EXPLAIN\.app\.schema/);
});
