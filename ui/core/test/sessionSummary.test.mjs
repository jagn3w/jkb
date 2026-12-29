//! The Sessions workspace's reads as `@jkb/core` decodes them: `session.summary` (the name rung Rust
//! chose, each hold's phase and strategy, each agent's role) and `exec.describe` (what a request's
//! argv names), and the requests that ask for them. Runs against `dist/`.

import assert from "node:assert/strict";
import test from "node:test";

import {
  decodeExecDescription,
  decodeSessionGate,
  decodeSessionStrategy,
  decodeSessionSummaries,
  groupOf,
  decodeStrategies,
  execOps,
  ROLE_FROM_CONTAINER_DEFAULT,
  sessionLabel,
  sessionGateOp,
  sessionRenameOp,
  sessionStrategyOp,
  sessionSummaryOp,
  taskLandTargetOp,
  decodeLandTargetSet,
} from "../dist/index.js";

const ok = (value) => ({ ok: true, value });
const S1 = "11111111-aaaa-4bbb-8ccc-000000000001";

const summary = {
  session: S1,
  state: "live",
  cwd: "/home/vscode/repos/jkb",
  started_at_ms: 1_800_000_000_000,
  ended_at_ms: null,
  claims: 1,
  last_event_ms: 1_800_000_060_000,
  stalled: false,
  stalled_for_ms: null,
};

const strategy = {
  name: "design-reviewed",
  pinned: false,
  describe: "The operator approves each design and lands each task.",
  graph: "design-gate",
  phases: ["design", "design_review", "implement", "review", "landable", "landed"],
  toggles: [
    { name: "approves_design", label: "approves designs", roles: ["operator"] },
    { name: "lands", label: "lands", roles: ["operator"] },
  ],
  repeated_rounds: 2,
  repeated_scope: "file",
};

const card = {
  summary,
  name: { rung: "task", uid: "task:a", title: "Write the parser", more: 1 },
  branch: "feat/a",
  repo: "jkb",
  prompt: null,
  holds: [
    { uid: "task:a", title: "Write the parser", status: "in_progress", phase: "implement", claimed: true, claimed_at_ms: 1, bound_agents: [], strategy, unreadable: null },
    { uid: "task:b", title: "Bound only", status: "open", phase: null, claimed: false, claimed_at_ms: null, bound_agents: ["ag1"], strategy: null, unreadable: "a newer spec" },
  ],
  agents: [
    { agent_id: null, agent_type: null, role: "coordinator", role_from: "credential", grant: 3, task: null, task_title: null, live: false, last_event_ms: null },
    { agent_id: "ag1", agent_type: "implementer", role: "implementer", role_from: "agent_type", grant: null, task: "task:b", task_title: "Bound only", live: true, last_event_ms: 5, from_the_future: 1 },
  ],
};

test("session.summary is asked for the sessions named, or every live one", () => {
  assert.deepEqual(sessionSummaryOp([]), { op: "session.summary" });
  assert.deepEqual(sessionSummaryOp([{ session: S1, branch: "feat/a" }]), { op: "session.summary", sessions: [{ session: S1, branch: "feat/a" }] });
});

test("session.summary decodes holds, strategies and agents, ignoring a field it does not know", () => {
  const d = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [card] }));
  assert.ok(d.ok, JSON.stringify(d));
  const c = d.value[0];
  assert.deepEqual(c.name, { rung: "task", uid: "task:a", title: "Write the parser", more: 1 });
  assert.equal(c.holds[0].strategy.toggles[1].name, "lands");
  assert.equal(c.holds[1].strategy, null);
  assert.equal(c.holds[1].unreadable, "a newer spec");
  assert.equal(c.agents[1].role, "implementer");
  assert.equal(c.agents[1].live, true);
  assert.equal("from_the_future" in c.agents[1], false);
  assert.equal(c.agents[0].assumed, false, "a live ticket's minter is observed");
  assert.equal(c.agents[1].assumed, false);
  assert.equal(c.agents[1].ended_ms, null, "an older jkb sends no end: running");
  const ended = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, agents: [card.agents[0], { ...card.agents[1], ended_ms: 9 }] }] }));
  assert.ok(ended.ok, JSON.stringify(ended));
  assert.equal(ended.value[0].agents[1].ended_ms, 9, "a recorded end is kept");
  const bad = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, agents: [{ ...card.agents[1], ended_ms: "soon" }] }] }));
  assert.ok(!bad.ok || bad.value[0].agents.length === 0, "an end that is not a number is not read as one");

  // An older daemon carries no landing facts: each reads as none.
  assert.deepEqual(
    [c.holds[0].branch, c.holds[0].onto, c.holds[0].lead, c.holds[0].pr, c.holds[0].waits_on, c.holds[0].review_rounds],
    [null, null, null, null, [], 0],
  );
  const landing = { branch: "swarm-task/a", onto: "fleet/x", lead: "task:lead", pr: 83, waits_on: [{ uid: "task:d", title: "Dep" }], review_rounds: 2 };
  const withLanding = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, holds: [{ ...card.holds[0], ...landing }] }] }));
  assert.ok(withLanding.ok);
  assert.deepEqual(
    Object.fromEntries(Object.keys(landing).map((k) => [k, withLanding.value[0].holds[0][k]])),
    landing,
  );
  assert.equal(
    decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, holds: [{ ...card.holds[0], waits_on: [{ uid: 1 }] }] }] })).ok,
    false,
    "a malformed dependency is refused",
  );
  assert.equal(decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, holds: [{ uid: 1 }] }] })).ok, false);
  assert.equal(decodeSessionSummaries(ok({ result: "timeline_sessions", sessions: [] })).ok, false);
  const failedOutcome = { ok: false, error: { code: "invalid", message: "m" } };
  assert.deepEqual(decodeSessionSummaries(failedOutcome), failedOutcome);
});

test("a session's strategy and each strategy's origin are decoded; an older daemon's read as the app default", () => {
  const older = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [card] }));
  assert.ok(older.ok, JSON.stringify(older));
  assert.equal(older.value[0].strategy, null);
  assert.deepEqual([older.value[0].holds[0].strategy.from, older.value[0].holds[0].strategy.from_session], ["default", null]);
  const pinned = { ...strategy, pinned: true, from: "session", from_session: S1 };
  const d = decodeSessionSummaries(
    ok({ result: "session_summaries", sessions: [{ ...card, strategy: "autonomous", holds: [{ ...card.holds[0], strategy: pinned }] }] }),
  );
  assert.ok(d.ok, JSON.stringify(d));
  assert.equal(d.value[0].strategy, "autonomous");
  assert.deepEqual([d.value[0].holds[0].strategy.from, d.value[0].holds[0].strategy.from_session], ["session", S1]);
  assert.equal(decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, strategy: 3 }] })).ok, false);
});

test("session.strategy names its repositories with a strategy and none with the app default, and its answer names what widens", () => {
  assert.deepEqual(sessionStrategyOp(S1, "autonomous", ["jkb"], true), { op: "session.strategy", session: S1, strategy: "autonomous", repos: ["jkb"], preview: true });
  assert.deepEqual(sessionStrategyOp(S1, null, ["jkb"], false), { op: "session.strategy", session: S1, preview: false }, "the app default takes no repositories");
  const widen = { uid: "task:a", title: "A", phase: "design_review", now: "operator", after: "coordinator" };
  const d = decodeSessionStrategy(ok({ result: "session_strategy", strategy: "autonomous", repos: ["jkb"], set_at: "x", applied: true, widens: [widen], known: ["jkb", "other"] }));
  assert.ok(d.ok, JSON.stringify(d));
  assert.deepEqual(d.value, { strategy: "autonomous", repos: ["jkb"], applied: true, widens: [widen], known: ["jkb", "other"] });
  assert.equal(decodeSessionStrategy(ok({ result: "session_strategy", strategy: null, applied: false, widens: [{ uid: 1 }] })).ok, false);
  assert.equal(decodeSessionStrategy(ok({ result: "session_strategy", strategy: null, applied: false, widens: [], repos: [3] })).ok, false);
  assert.equal(decodeSessionStrategy(ok({ result: "applied" })).ok, false);
});

test("a card carries its session's grant and each hold whether it applies; an older daemon's carries neither", () => {
  const grant = { strategy: "agent-designs-agent-lands", source: "agent-designs-agent-lands@2", repos: ["jkb"], set_at: "x" };
  const applies = { applies: true, toggles: [{ name: "lands", label: "lands", roles: ["operator", "coordinator"] }] };
  const outside = { applies: false, why: "out_of_scope", describe: "it is in other, outside the scope" };
  const d = decodeSessionSummaries(
    ok({ result: "session_summaries", sessions: [{ ...card, strategy: "agent-designs-agent-lands", grant, holds: [{ ...card.holds[0], grant: applies }, { ...card.holds[0], uid: "task:b", grant: outside }] }] }),
  );
  assert.ok(d.ok, JSON.stringify(d));
  assert.deepEqual(d.value[0].grant, { ...grant, inert: null });
  assert.deepEqual(d.value[0].holds[0].grant, { applies: true, why: null, describe: null, toggles: [{ ...applies.toggles[0], phases: [] }] });
  assert.deepEqual(d.value[0].holds[1].grant, { ...outside, toggles: [] });
  const older = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [card] }));
  assert.ok(older.ok);
  assert.equal(older.value[0].grant, null);
  assert.equal(older.value[0].holds[0].grant, null);
  assert.equal(decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, grant: { strategy: 3 } }] })).ok, false);
  assert.equal(decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, holds: [{ ...card.holds[0], grant: { applies: "yes" } }] }] })).ok, false);
});

test("the strategies listing carries who approves designs and who lands; an older daemon's has none", () => {
  const s = { name: "autonomous", preset: true, describe: "d", spec: {} };
  const toggles = [{ name: "lands", label: "lands", roles: ["operator", "coordinator"] }];
  const d = decodeStrategies(ok({ result: "strategies", default: "design-reviewed", strategies: [s, { ...s, name: "x", toggles }] }));
  assert.ok(d.ok, JSON.stringify(d));
  assert.equal(d.value.strategies[0].toggles, undefined);
  assert.deepEqual(d.value.strategies[1].toggles, toggles);
  assert.equal(decodeStrategies(ok({ result: "strategies", default: "x", strategies: [{ ...s, toggles: [{ name: 1 }] }] })).ok, false);
});

test("an idle main agent's role is decoded as assumed, never as observed", () => {
  // jkb_core::timeline::ROLE_FROM_CONTAINER_DEFAULT: no live ticket names the minter.
  assert.equal(ROLE_FROM_CONTAINER_DEFAULT, "container_default");
  const idle = { ...card.agents[0], role_from: "container_default" };
  const d = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, agents: [idle] }] }));
  assert.ok(d.ok, JSON.stringify(d));
  assert.equal(d.value[0].agents[0].role, "coordinator");
  assert.equal(d.value[0].agents[0].role_from, "container_default");
  assert.equal(d.value[0].agents[0].assumed, true);
});

test("a Discuss prompt's quote is decoded and names the session; an older daemon's has none", () => {
  const prompt = { rung: "prompt", launch: "discuss", design: "d", design_title: "Sessions", title: "Sessions", subject: null };
  const quoted = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, name: { ...prompt, quote: "A session is named" } }] }));
  assert.ok(quoted.ok, JSON.stringify(quoted));
  assert.equal(quoted.value[0].name.quote, "A session is named");
  assert.equal(sessionLabel(quoted.value[0], () => ""), 'Discuss: Sessions — "A session is named"');
  const older = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, name: prompt }] }));
  assert.ok(older.ok, JSON.stringify(older));
  assert.equal(older.value[0].name.quote, null);
  assert.equal(sessionLabel(older.value[0], () => ""), "Discuss: Sessions");
  assert.equal(decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, name: { ...prompt, quote: 7 } }] })).ok, false);
});

test("a session's label spells the rung Rust chose, and a rung it does not know reads as the directory", () => {
  const label = (name) => sessionLabel({ name, summary }, () => "14:02");
  assert.equal(label({ rung: "task", uid: "t", title: "Write the parser", more: 2 }), "Write the parser +2");
  assert.equal(label({ rung: "task", uid: "t", title: "Write the parser", more: 0 }), "Write the parser");
  assert.equal(label({ rung: "prompt", launch: "discuss", design: "d", design_title: "Sessions", title: "Sessions", subject: null, quote: null }), "Discuss: Sessions");
  assert.equal(
    label({ rung: "prompt", launch: "discuss", design: "d", design_title: "Sessions", title: "Sessions", subject: null, quote: "A session is" }),
    'Discuss: Sessions — "A session is"',
  );
  assert.equal(label({ rung: "prompt", launch: "play", design: "d", design_title: "Sessions", title: "Read ops", subject: "plan:x", quote: null }), "Play: Read ops");
  assert.equal(label({ rung: "branch", branch: "feat/a" }), "feat/a");
  assert.equal(label({ rung: "started", repo: "jkb", started_at_ms: 1 }), "jkb session, started 14:02");
  assert.equal(label({ rung: "started", repo: null, started_at_ms: null }), "session");
  const decoded = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, name: { rung: "newer" } }] }));
  assert.ok(decoded.ok);
  assert.equal(sessionLabel(decoded.value[0], () => ""), summary.cwd);
});

test("exec.list by session and exec.describe are asked as the wire spells them", () => {
  assert.deepEqual(execOps.listBySession(S1), { op: "exec.list", session: S1 });
  assert.deepEqual(execOps.listBySession(S1, { state: "pending", after: 7, newestFirst: true }), {
    op: "exec.list",
    session: S1,
    state: "pending",
    after: 7,
    newest_first: true,
  });
  assert.deepEqual(execOps.describe("exec-4"), { op: "exec.describe", id: "exec-4" });
});

test("exec.describe decodes each reference, and refuses a malformed one", () => {
  const description = {
    id: "exec-4",
    argv: ["jkb", "design", "approve", "span:a", "--base=3.xyz"],
    spans: [
      {
        uid: "span:a",
        design: "design:d",
        design_title: "Sessions",
        reviewer: "operator",
        anchored: true,
        state: "PROPOSED",
        text: "Keep it very strict.",
        at: [{ version: "3.xyz", text: "Keep it strict." }, { version: "1.abc" }],
      },
    ],
    designs: [],
    tasks: [{ uid: "task:a", title: "Write the parser", status: "open" }],
  };
  const d = decodeExecDescription({ result: "exec_described", description });
  assert.ok(d.ok, JSON.stringify(d));
  assert.equal(d.value.spans[0].approved_by, null);
  assert.deepEqual(d.value.spans[0].at[1], { version: "1.abc", text: null });
  assert.deepEqual(d.value.tasks[0], { uid: "task:a", title: "Write the parser", status: "open", phase: null });
  assert.equal(decodeExecDescription({ result: "exec_described", description: { ...description, tasks: [{ uid: "task:a" }] } }).ok, false);
  assert.equal(decodeExecDescription({ result: "exec_described", description: { ...description, id: "4" } }).ok, false);
  assert.equal(decodeExecDescription({ result: "exec_request", request: {} }).ok, false);
});

// Where each name came from is said by the app's `explain.ts` (`nameSource`), tested in the app's
// explain.test.mjs against these same rungs.
test("the operator's name, Claude's title and the first message are rungs of their own", () => {
  const label = (name) => sessionLabel({ name, summary }, () => "");
  for (const [name, shown] of [
    [{ rung: "operator", name: "Parser work" }, "Parser work"],
    [{ rung: "claude_title", title: "Fix the lexer" }, "Fix the lexer"],
    [{ rung: "first_message", text: "please fix the lexer" }, "please fix the lexer"],
  ]) {
    const d = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, name }] }));
    assert.ok(d.ok, JSON.stringify(d));
    assert.deepEqual(d.value[0].name, name);
    assert.equal(label(d.value[0].name), shown);
  }
  assert.equal(decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, name: { rung: "operator" } }] })).ok, false);
  // A *New prompt*'s recorded title is never spelled "New: …" (Rust never chooses it now).
  assert.equal(label({ rung: "prompt", launch: "new", design: "d", design_title: "Sessions", title: "New", subject: null, quote: null }), "New");
});

test("task.land_target names the task and the branch; its answer carries the target before", () => {
  assert.deepEqual(taskLandTargetOp("task:a", "fleet/next"), { op: "task.land_target", uid: "task:a", onto: "fleet/next" });
  assert.deepEqual(decodeLandTargetSet(ok({ result: "land_target_set", uid: "task:a", onto: "fleet/next", previous: null })), {
    ok: true,
    value: { uid: "task:a", onto: "fleet/next", previous: null },
  });
  assert.equal(decodeLandTargetSet(ok({ result: "land_target_set", uid: "task:a", onto: "fleet/next", previous: "fleet/old" })).value.previous, "fleet/old");
  assert.equal(decodeLandTargetSet(ok({ result: "applied" })).ok, false);
  assert.equal(decodeLandTargetSet(ok({ result: "land_target_set", uid: "task:a", onto: 3 })).ok, false);
});

test("session.rename names the session; an empty name clears it", () => {
  assert.deepEqual(sessionRenameOp(S1, "Parser work"), { op: "session.rename", session: S1, name: "Parser work" });
  assert.deepEqual(sessionRenameOp(S1, ""), { op: "session.rename", session: S1, name: "" });
});

test("a strategy's phase-valued toggle and its self-approval are decoded; an older daemon's read as none and refuse", () => {
  const older = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [card] }));
  assert.ok(older.ok, JSON.stringify(older));
  const s = older.value[0].holds[0].strategy;
  assert.deepEqual(s.toggles.map((t) => t.phases), [[], []], "an older daemon sends no phases");
  assert.equal(s.self_approval, "refuse", "an older daemon enforced refuse");
  const newer = {
    ...strategy,
    toggles: [...strategy.toggles, { name: "edits_design", label: "edits designs", roles: ["operator", "coordinator"], phases: ["design_review"] }],
    self_approval: "mark",
  };
  const d = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, holds: [{ ...card.holds[0], strategy: newer }] }] }));
  assert.ok(d.ok, JSON.stringify(d));
  const t = d.value[0].holds[0].strategy;
  assert.deepEqual(t.toggles[2].phases, ["design_review"]);
  assert.equal(t.self_approval, "mark");
  const bad = { ...newer, toggles: [{ ...newer.toggles[2], phases: "design_review" }] };
  assert.equal(
    decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, holds: [{ ...card.holds[0], strategy: bad }] }] })).value?.[0]?.holds?.[0]?.strategy ?? "refused",
    "refused",
  );
});

test("a hold's group and its lead's agents decode, derived by Rust's rule from an older daemon", () => {
  const withGroup = decodeSessionSummaries(
    ok({ result: "session_summaries", sessions: [{ ...card, holds: [{ ...card.holds[0], lead: "task:lead", group: "lead:task:lead", group_agents: ["impl-1"] }] }] }),
  );
  assert.ok(withGroup.ok, JSON.stringify(withGroup));
  assert.deepEqual([withGroup.value[0].holds[0].group, withGroup.value[0].holds[0].group_agents], ["lead:task:lead", ["impl-1"]]);
  const older = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [card] }));
  assert.ok(older.ok);
  assert.deepEqual(older.value[0].holds.map((h) => [h.group, h.group_agents]), [["task:task:a", []], ["task:task:b", []]], "no group sent: the same rule, no agents");
  const leadOnly = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, holds: [{ ...card.holds[0], lead: "task:l", branch: "b" }] }] }));
  assert.equal(leadOnly.value[0].holds[0].group, "lead:task:l");
  assert.equal(groupOf({ uid: "u", lead: null, branch: "b" }), "branch:b");
  assert.equal(decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, holds: [{ ...card.holds[0], group_agents: "x" }] }] })).ok, false);
  // Earlier work, as Rust judged it, and the process start it was judged by; false and null from an older daemon.
  assert.deepEqual([older.value[0].holds[0].earlier, older.value[0].holds[0].touched_ms, older.value[0].process_started_ms], [false, null, null]);
  const judged = decodeSessionSummaries(
    ok({ result: "session_summaries", sessions: [{ ...card, process_started_ms: 7, holds: [{ ...card.holds[0], earlier: true, touched_ms: 3 }] }] }),
  );
  assert.ok(judged.ok);
  assert.deepEqual([judged.value[0].holds[0].earlier, judged.value[0].holds[0].touched_ms, judged.value[0].process_started_ms], [true, 3, 7]);
  assert.equal(decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, holds: [{ ...card.holds[0], earlier: "yes" }] }] })).ok, false);
});

test("the work rung decodes and is spelled as Rust spells it", () => {
  const work = { rung: "work", onto: "fleet/batch", pr: 87, plan: { uid: "plan:p", title: "Sessions feedback" }, groups: 5, open: 2 };
  const d = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, name: work }] }));
  assert.ok(d.ok, JSON.stringify(d));
  assert.deepEqual(d.value[0].name, work);
  const label = (name) => sessionLabel({ name, summary }, () => "");
  assert.equal(label(work), "fleet/batch (PR #87) · 2 of 5 groups open");
  assert.equal(label({ ...work, pr: null, open: 0 }), "fleet/batch · 5 groups");
  assert.equal(label({ ...work, onto: null, pr: null }), "Plan: Sessions feedback · 2 of 5 groups open");
  const bare = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, name: { rung: "work", onto: null, pr: null, plan: null, groups: 2, open: 2 } }] }));
  assert.ok(bare.ok);
  assert.equal(decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, name: { ...work, groups: "5" } }] })).ok, false);
});

test("a session's landing gate: the request and its answer", () => {
  assert.deepEqual(sessionGateOp(S1), { op: "session.gate.get", session: S1 });
  assert.deepEqual(sessionGateOp(S1, "ci"), { op: "session.gate.set", session: S1, gate: "ci" });
  assert.deepEqual(decodeSessionGate(ok({ result: "session_gate", session: S1, gate: "ci" })), { ok: true, value: "ci" });
  assert.deepEqual(decodeSessionGate(ok({ result: "session_gate", session: S1, gate: "local" })), { ok: true, value: "local" });
  assert.equal(decodeSessionGate(ok({ result: "session_gate", session: S1, gate: "fast" })).ok, false);
  assert.equal(decodeSessionGate(ok({ result: "applied" })).ok, false);
});
