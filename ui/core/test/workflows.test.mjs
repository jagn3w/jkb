//! The Workflows tab's data as `@jkb/core` reads it (D53.7): the answers' shapes, the requests, what
//! a save sends, and the two layouts. Runs against `dist/`.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import test from "node:test";

import {
  agentGraph,
  agentSetsOf,
  canContribute,
  decodeAgent,
  agentSetSentence,
  decodeAgents,
  decodeRoles,
  decodeWorkflowGraph,
  draftOf,
  editBetween,
  eventsFiredBy,
  isAgentName,
  layered,
  machineDrawing,
  bundleSources,
  isSpineRow,
  moveSide,
  placeholdersOf,
  rowKey,
  sameSelection,
  saveRequest,
  selectionIn,
  stateRows,
  takenByRow,
  templatesActingAs,
  toggleMarks,
  workflowOps,
} from "../dist/index.js";

const ok = (value) => ({ ok: true, value });

const agent = (over = {}) => ({
  name: "swarm-implementer",
  version: 1,
  source: "packaged",
  workflow: "task-swarm",
  role: "implementer",
  role_ops: ["read", "task_write"],
  fragment: false,
  describe: "Builds it.",
  template: "Build {{what}} in {{repo}}.",
  placeholders: ["repo", "what"],
  permissions: { isolation: "worktree", model: null, writes: "code" },
  hands_off_to: [],
  based_on: null,
  defined_at: null,
  packaged_version: 1,
  overrides_packaged: false,
  behind_packaged: false,
  packaged_base: 1,
  matches_packaged: false,
  ...over,
});

test("the requests are the ops jkb serve takes", () => {
  assert.deepEqual(workflowOps.agents(), { op: "workflow.agents" });
  assert.deepEqual(workflowOps.agent("x", true), { op: "workflow.agent", name: "x", packaged: true });
  assert.deepEqual(workflowOps.copy("x"), { op: "workflow.agent_copy", from: "x", packaged: false });
  assert.deepEqual(workflowOps.copy("x", { as: "y", packaged: true }), {
    op: "workflow.agent_copy",
    from: "x",
    packaged: true,
    as: "y",
  });
  assert.deepEqual(workflowOps.copy("x", { edit: { describe: "d" } }), {
    op: "workflow.agent_copy",
    from: "x",
    packaged: false,
    edit: { describe: "d" },
  });
  assert.deepEqual(workflowOps.set("x", { describe: "d" }), { op: "workflow.agent_set", name: "x", edit: { describe: "d" } });
  assert.deepEqual(workflowOps.graph(), { op: "workflow.graph" });
  assert.deepEqual(workflowOps.graph("coordinated"), { op: "workflow.graph", strategy: "coordinated" });
});

test("agents decode, and a malformed answer is a named failure", () => {
  const listed = decodeAgents(
    ok({
      result: "workflow_agents",
      agents: [agent({ packaged_version: undefined, based_on: undefined, packaged_base: undefined, matches_packaged: undefined })],
      roles: ["operator", "auditor"],
    }),
  );
  assert.equal(listed.ok, true);
  assert.equal(listed.value.agents[0].packaged_version, null);
  assert.equal(listed.value.agents[0].based_on, null);
  assert.equal(listed.value.agents[0].packaged_base, null);
  assert.equal(listed.value.agents[0].matches_packaged, false);
  // The roles are the server's, whatever they are: a role added there is offered here.
  assert.deepEqual(listed.value.roles, ["operator", "auditor"]);
  // An older daemon sends no agent sets: none, so the tab shows no sentence.
  assert.deepEqual(listed.value.agent_sets, []);
  assert.equal(agentSetSentence(listed.value.agent_sets, "task-swarm"), undefined);
  const sets = [
    { name: "task-swarm", describe: "A swarm." },
    { name: "code-review", describe: "A review." },
  ];
  const described = decodeAgents(ok({ result: "workflow_agents", agents: [agent()], roles: [], agent_sets: sets }));
  assert.deepEqual(described.value.agent_sets, sets);
  assert.equal(agentSetSentence(described.value.agent_sets, "code-review"), "A review.");
  assert.equal(agentSetSentence(described.value.agent_sets, "subagents"), undefined, "a set the daemon did not describe");
  assert.equal(agentSetSentence(described.value.agent_sets, undefined), undefined);
  for (const bad of [{ name: "x" }, [{ name: 1, describe: "d" }], [{ name: "x" }]]) {
    assert.equal(decodeAgents(ok({ result: "workflow_agents", agents: [agent()], roles: [], agent_sets: bad })).ok, false, JSON.stringify(bad));
  }
  assert.equal(decodeAgents(ok({ result: "workflow_agents", agents: [agent()] })).ok, false, "no roles");
  assert.equal(decodeAgents(ok({ result: "workflow_agents", agents: [{ name: "x" }], roles: [] })).ok, false);
  assert.equal(decodeAgents(ok({ result: "strategies" })).ok, false);
  const one = decodeAgent(ok({ result: "workflow_agent", agent: agent(), wrote: true }));
  assert.equal(one.ok && one.value.wrote, true);
  assert.equal(decodeAgent(ok({ result: "workflow_agent", agent: agent({ permissions: { isolation: "vm", writes: "code" } }) })).ok, false);
  const refused = { ok: false, error: { code: "forbidden", message: "no" } };
  assert.deepEqual(decodeAgent(refused), refused);
});

test("a save sends only what changed", () => {
  const a = agent();
  assert.deepEqual(editBetween(a, draftOf(a)), {});
  const draft = { ...draftOf(a), template: "Build it.", permissions: { ...a.permissions, model: "haiku" } };
  assert.deepEqual(editBetween(a, draft), { template: "Build it.", permissions: { isolation: "worktree", model: "haiku", writes: "code" } });
  assert.deepEqual(editBetween(a, { ...draftOf(a), hands_off_to: ["x"] }), { hands_off_to: ["x"] });
});

test("a save is one request: a packaged template's is a copy carrying the edit", () => {
  const p = agent();
  // Unchanged, it is a plain copy; edited, the edit rides in the same op, so a refused edit leaves no copy.
  assert.deepEqual(saveRequest(p, draftOf(p)), { op: "workflow.agent_copy", from: "swarm-implementer", packaged: false });
  assert.deepEqual(saveRequest(p, { ...draftOf(p), template: "{{ repo }}" }), {
    op: "workflow.agent_copy",
    from: "swarm-implementer",
    packaged: false,
    edit: { template: "{{ repo }}" },
  });
  const c = agent({ source: "operator", overrides_packaged: true });
  assert.equal(saveRequest(c, draftOf(c)), undefined, "nothing to save");
  assert.deepEqual(saveRequest(c, { ...draftOf(c), describe: "d" }), {
    op: "workflow.agent_set",
    name: "swarm-implementer",
    edit: { describe: "d" },
  });
});

test("Contribute is offered only for a copy that differs from the packaged text", () => {
  assert.equal(canContribute(agent()), false, "a packaged template");
  assert.equal(canContribute(agent({ source: "operator", overrides_packaged: true, matches_packaged: true })), false, "reverted");
  assert.equal(canContribute(agent({ source: "operator", overrides_packaged: true })), true);
  assert.equal(canContribute(agent({ source: "operator", packaged_version: null, packaged_base: null })), true, "the operator's own");
});

test("names and placeholders follow jkb's rules", () => {
  assert.equal(isAgentName("strict-reviewer"), true);
  for (const bad of ["", "Strict", "1x", "a_b", "x".repeat(65)]) assert.equal(isAgentName(bad), false, bad);
  assert.deepEqual(placeholdersOf("{{b}} {{a}} {{b}} {{Not}}"), ["a", "b"]);
});

test("the agent graph is an agent set's agents and their hand-offs, fragments left out", () => {
  const agents = [
    agent({ name: "a", hands_off_to: ["b", "c"] }),
    agent({ name: "b", hands_off_to: ["c", "gone"] }),
    agent({ name: "c", hands_off_to: ["b"] }),
    agent({ name: "frag", fragment: true }),
    agent({ name: "other", workflow: "code-review" }),
  ];
  assert.deepEqual(agentSetsOf(agents), ["task-swarm", "code-review"]);
  const g = agentGraph(agents, "task-swarm");
  assert.deepEqual(
    g.nodes.map((n) => [n.id, n.layer, n.row]),
    [
      ["a", 0, 0],
      ["b", 1, 0],
      ["c", 1, 1],
    ],
  );
  assert.deepEqual(g.dangling, [{ from: "b", to: "gone" }]);
  // b -> c stays within a layer, c -> b runs back: both drawn as back edges.
  assert.deepEqual(
    g.links.map((l) => [l.from, l.to, l.back]),
    [
      ["a", "b", false],
      ["a", "c", false],
      ["b", "c", true],
      ["c", "b", true],
    ],
  );
  assert.equal(g.layers, 2);
  assert.equal(g.rows, 2);
});

test("a cycle with no root still draws every node", () => {
  const l = layered(["x", "y"], [{ from: "x", to: "y", label: "" }, { from: "y", to: "x", label: "" }], []);
  assert.deepEqual(
    l.nodes.map((n) => n.layer),
    [0, 1],
  );
});

const machine = {
  states: [
    { name: "design", initial: true, settled: false, awaits_input: false, next_role: "designer", next_step: "s" },
    { name: "implement", initial: false, settled: false, awaits_input: false, next_role: "implementer", next_step: "s" },
    { name: "landed", initial: false, settled: true, awaits_input: false, next_role: null, next_step: null },
  ],
  transitions: [
    { from: "design", event: "submit_design", to: "implement", reconciled: false, guarded: false, planned: false, roles: ["operator"], fired_by: "operator" },
    { from: "implement", event: "observed_landed", to: "landed", reconciled: true, guarded: true, planned: false, roles: [], fired_by: "observed" },
    { from: "implement", event: "reopen", to: "implement", reconciled: false, guarded: false, planned: false, roles: [], fired_by: "applied" },
    { from: "design", event: "override", to: null, reconciled: false, guarded: false, planned: false, roles: ["operator"], fired_by: "operator" },
  ],
};

test("a machine's drawing keeps its states and edges, self-loops and overrides left to be listed", () => {
  const d = machineDrawing(machine);
  assert.deepEqual(
    d.states.map((s) => s.name),
    ["design", "implement", "landed"],
  );
  assert.deepEqual(
    d.edges.map((x) => x.event),
    ["submit_design", "observed_landed"],
  );
  assert.deepEqual(
    d.listed.map((t) => t.event),
    ["reopen", "override"],
  );
});

const st = (name, over = {}) => ({ name, initial: false, settled: false, awaits_input: false, next_role: "implementer", next_step: "s", ...over });
const tr = (from, event, to, over = {}) => ({ from, event, to, reconciled: false, guarded: false, planned: false, roles: ["operator"], fired_by: "operator", ...over });
const obs = (from, event, to, over = {}) => tr(from, event, to, { reconciled: true, guarded: true, roles: [], fired_by: "observed", ...over });

// Shaped like `design-reviewed`: six live phases, each with an observed landing and cancelling.
const PHASES = ["design", "design_review", "implement", "review", "landable", "changes_requested"];
const sixPhase = {
  // Its main path stops short of `landed`, so every phase's landing is one bundle.
  spine: ["design", "design_review", "implement", "review", "landable"],
  states: [
    ...PHASES.map((p, i) => st(p, { initial: i === 0 })),
    st("landed", { settled: true, next_role: null, next_step: null }),
    st("cancelled", { settled: true, next_role: null, next_step: null }),
  ],
  transitions: [
    tr("design", "submit_design", "design_review"),
    tr("design_review", "approve_design", "implement"),
    tr("implement", "submit_work", "review"),
    obs("review", "review_passed", "landable"),
    tr("review", "request_changes", "changes_requested"),
    tr("changes_requested", "submit_work", "review"),
    ...PHASES.map((p) => obs(p, "observed_landed", "landed", { guarded: p !== "landable" })),
    ...PHASES.map((p) => obs(p, "observed_cancelled", "cancelled")),
    ...PHASES.map((p) => tr(p, "override", null)),
    tr("implement", "note", "implement", { roles: [], fired_by: "applied" }),
  ],
};

test("one event from two or more states bundles into one per target", () => {
  const d = machineDrawing(sixPhase);
  assert.deepEqual(
    d.bundles.map((m) => [m.to, m.groups.map((g) => [g.event, g.rows.map((r) => r.from)])]),
    [
      ["landed", [["observed_landed", PHASES]]],
      ["cancelled", [["observed_cancelled", PHASES]]],
    ],
  );
  assert.equal(bundleSources(d.bundles[0]).length, 6, "every live phase is still counted, not hidden as 'from any'");
  assert.deepEqual(
    d.bundles[0].groups[0].rows.map((r) => r.guarded),
    PHASES.map((p) => p !== "landable"),
    "a guarded and an unguarded row of one (to, event) share a group, each keeping its own flag",
  );
  assert.ok(d.edges.every((e) => e.event !== "observed_landed" && e.event !== "observed_cancelled"));
  assert.deepEqual(
    d.edges.map((x) => x.event),
    ["submit_design", "approve_design", "submit_work", "review_passed", "request_changes", "submit_work"],
    "the graph draws only the real phase-to-phase edges",
  );
  assert.ok(d.states.some((s) => s.name === "landed") && d.states.some((s) => s.name === "cancelled"), "a state only bundles reach is still drawn");

  // Two bundled events reaching one target: one bundle, two groups.
  const two = {
    ...sixPhase,
    transitions: [...sixPhase.transitions, obs("design", "observed_merged", "landed"), obs("review", "observed_merged", "landed")],
  };
  const m = machineDrawing(two).bundles.filter((x) => x.to === "landed");
  assert.equal(m.length, 1);
  assert.deepEqual(
    m[0].groups.map((g) => g.event),
    ["observed_landed", "observed_merged"],
  );
  assert.equal(bundleSources(m[0]).length, 6, "N counts distinct source states, not rows");

  // A person's moves bundle too: cancel from every phase is one bundle, not six arrows.
  const cancels = { ...sixPhase, transitions: [...sixPhase.transitions, ...PHASES.map((p) => tr(p, "cancel", "cancelled"))] };
  const cancelled = machineDrawing(cancels).bundles.find((b) => b.to === "cancelled");
  assert.deepEqual(
    cancelled.groups.map((g) => [g.event, g.rows.length]),
    [
      ["observed_cancelled", 6],
      ["cancel", 6],
    ],
    "a person's cancel and jkb's share the bundle into cancelled",
  );
});

test("a step of the main path is always its own arrow, and never counts towards a bundle", () => {
  const spine = ["design", "design_review", "implement", "review", "landable", "landed"];
  const m = { ...sixPhase, spine };
  const d = machineDrawing(m);
  assert.equal(isSpineRow(spine, { from: "landable", to: "landed" }), true);
  assert.equal(isSpineRow(spine, { from: "design", to: "implement" }), false, "a skip is not a step");
  assert.equal(isSpineRow(spine, { from: "landed", to: null }), false);
  // `observed_landed` from ready-to-land is the spine's last step; from the others, a bundle.
  assert.ok(d.edges.some((e) => e.from === "landable" && e.event === "observed_landed"));
  const landed = d.bundles.find((b) => b.to === "landed");
  assert.deepEqual(bundleSources(landed), PHASES.filter((p) => p !== "landable"));
  for (const b of d.bundles) for (const g of b.groups) for (const r of g.rows) assert.equal(isSpineRow(spine, r), false, `${r.from} ${r.event} is bundled`);
  // A spine row whose event reaches its target from one other state only: that other is an arrow.
  const one = { states: [st("a", { initial: true }), st("b"), st("c")], spine: ["a", "b"], transitions: [tr("a", "go", "b"), tr("c", "go", "b")] };
  assert.deepEqual(machineDrawing(one).bundles, [], "one source besides the spine's own is not a bundle");
});

test("a single-source move stays an edge", () => {
  const d = machineDrawing(sixPhase);
  assert.ok(d.edges.some((e) => e.from === "review" && e.event === "review_passed" && e.to === "landable"));
  assert.ok(!d.bundles.some((m) => m.to === "landable"));
  // One live phase collapses nothing.
  const one = {
    states: [st("implement", { initial: true }), st("landed", { settled: true })],
    transitions: [obs("implement", "observed_landed", "landed"), tr("implement", "override", null)],
  };
  const o = machineDrawing(one);
  assert.deepEqual(o.bundles, []);
  assert.deepEqual(
    o.edges.map((e) => e.event),
    ["observed_landed"],
  );
});

test("a move is on the main path, back down it, or out of it", () => {
  const m = { spine: ["design", "implement", "review", "landed"] };
  assert.equal(moveSide(m, { from: "design", to: "implement" }), "main");
  assert.equal(moveSide(m, { from: "design", to: "review" }), "main", "a shortcut ahead");
  assert.equal(moveSide(m, { from: "review", to: "implement" }), "back");
  assert.equal(moveSide(m, { from: "landed", to: "implement" }), "back", "reopening a landed task");
  assert.equal(moveSide(m, { from: "review", to: "cancelled" }), "out");
  assert.equal(moveSide(m, { from: "systemic", to: "implement" }), "out");
  assert.equal(moveSide(m, { from: "review", to: null }), "out");
  assert.equal(moveSide({ spine: [] }, { from: "a", to: "b" }), "main", "without a spine, nothing is told apart");
});

test("every row is drawn, collapsed or listed, exactly once", () => {
  for (const m of [machine, sixPhase]) {
    const d = machineDrawing(m);
    const seen = [...d.edges, ...d.bundles.flatMap((x) => x.groups.flatMap((g) => g.rows)), ...d.listed];
    assert.equal(seen.length, m.transitions.length);
    assert.deepEqual(new Set(seen), new Set(m.transitions), "each row is the table's own object, none invented or lost");
    assert.equal(new Set(d.bundles.map((x) => x.to)).size, d.bundles.length, "one bundle per target");
    assert.ok(d.listed.every((t) => t.to === null || t.to === t.from));
    assert.ok(d.edges.every((t) => t.to !== null && t.to !== t.from));
    assert.equal(d.states, m.states);
  }
});

test("the graph answer decodes, with absent optionals as null", () => {
  const g = decodeWorkflowGraph(
    ok({
      result: "workflow_graph",
      graph: { strategy: "autonomous", graph: "direct", describe: "d", spec: {}, workflow: machine, lifecycle: machine },
    }),
  );
  assert.equal(g.ok, true);
  assert.equal(g.value.task, null);
  assert.equal(g.value.path, null, "an older daemon sends no path");
  assert.equal(g.value.workflow.transitions[3].to, null);
  const pathed = decodeWorkflowGraph(
    ok({ result: "workflow_graph", graph: { strategy: "x", graph: "g", describe: "A sentence.", path: "a → b", workflow: machine, lifecycle: machine } }),
  );
  assert.equal(pathed.value.describe, "A sentence.");
  assert.equal(pathed.value.path, "a → b");
  assert.equal(
    decodeWorkflowGraph(ok({ result: "workflow_graph", graph: { strategy: "x", graph: "g", describe: "d", path: 3, workflow: machine, lifecycle: machine } })).ok,
    false,
  );
  assert.equal(g.value.lifecycle.transitions[2].fired_by, "applied", "who fires a row is jkb's word, not redecided here");
  const unlabelled = { ...machine, transitions: machine.transitions.map(({ fired_by: _, ...t }) => t) };
  assert.equal(
    decodeWorkflowGraph(ok({ result: "workflow_graph", graph: { strategy: "x", graph: "g", describe: "d", workflow: unlabelled, lifecycle: machine } })).ok,
    false,
  );
  assert.equal(decodeWorkflowGraph(ok({ result: "workflow_graph", graph: { strategy: "x" } })).ok, false);
});

test("a state's rows are what leaves it, what arrives, and what is not drawn", () => {
  const d = machineDrawing(sixPhase);
  const ev = (rows) => rows.map((t) => `${t.from}|${t.event}|${t.to}`);
  const implement = stateRows(d, "implement");
  assert.deepEqual(
    ev(implement.leaves),
    ["implement|submit_work|review", "implement|observed_landed|landed", "implement|observed_cancelled|cancelled"],
    "its drawn edges, then its rows a bundle collapsed",
  );
  assert.deepEqual(ev(implement.arrives), ["design_review|approve_design|implement"]);
  assert.deepEqual(ev(implement.listed), ["implement|override|null", "implement|note|implement"], "its override and its self-loop, in table order");
  // A bundle's rows arrive at its target, after the drawn edges into it.
  const landed = stateRows(d, "landed");
  assert.deepEqual(landed.leaves, []);
  assert.deepEqual(ev(landed.arrives), PHASES.map((p) => `${p}|observed_landed|landed`));
  assert.deepEqual(landed.listed, []);
  // Each row is the table's own object.
  assert.ok(implement.leaves.every((t) => sixPhase.transitions.includes(t)));
});

test("every row of every machine is reachable from some state's panel", () => {
  const fixture = JSON.parse(fs.readFileSync(path.join(import.meta.dirname, "..", "..", "app", "test", "fixtures", "workflow-graphs.json"), "utf8"));
  const machines = Object.values(fixture).flatMap((g) => [g.workflow, g.lifecycle]);
  assert.equal(machines.length, 6);
  for (const m of [...machines, machine, sixPhase]) {
    const d = machineDrawing(m);
    const reached = new Set(
      m.states.flatMap((s) => {
        const r = stateRows(d, s.name);
        return [...r.leaves, ...r.arrives, ...r.listed];
      }),
    );
    for (const t of m.transitions) assert.ok(reached.has(t), `${t.from} --${t.event}--> ${t.to} is in no state's panel`);
  }
});

test("a selection survives a strategy switch only if it still names something drawn", () => {
  const d = machineDrawing(sixPhase);
  assert.equal(selectionIn(d, { kind: "state", machine: "workflow", name: "review" }), true);
  assert.equal(selectionIn(d, { kind: "state", machine: "workflow", name: "systemic_review" }), false);
  assert.equal(selectionIn(d, { kind: "edge", machine: "workflow", from: "review", event: "review_passed" }), true);
  // A row that is listed or collapsed is not an edge of the picture.
  assert.equal(selectionIn(d, { kind: "edge", machine: "workflow", from: "implement", event: "override" }), false);
  assert.equal(selectionIn(d, { kind: "edge", machine: "workflow", from: "implement", event: "observed_landed" }), false);
  assert.equal(selectionIn(d, { kind: "bundle", machine: "workflow", to: "landed" }), true);
  assert.equal(selectionIn(d, { kind: "bundle", machine: "workflow", to: "landable" }), false);
});

test("two selections are the same only for the same part of the same machine", () => {
  const s = { kind: "state", machine: "workflow", name: "review" };
  assert.equal(sameSelection(s, { name: "review", machine: "workflow", kind: "state" }), true, "key order does not matter");
  assert.equal(sameSelection(s, { ...s, machine: "lifecycle" }), false);
  assert.equal(sameSelection(s, { kind: "bundle", machine: "workflow", to: "review" }), false);
  assert.equal(sameSelection({ kind: "edge", machine: "workflow", from: "a", event: "x" }, { kind: "edge", machine: "workflow", from: "a", event: "y" }), false);
  assert.equal(sameSelection(undefined, undefined), true);
  assert.equal(sameSelection(s, undefined), false);
});

test("a role's events are those the strategy lets it fire, once each", () => {
  assert.deepEqual(eventsFiredBy(sixPhase, "operator"), ["submit_design", "approve_design", "submit_work", "request_changes", "override"]);
  assert.deepEqual(eventsFiredBy(sixPhase, "designer"), []);
});

test("a task's moves count per row, an override's destinations summed", () => {
  const taken = takenByRow([
    { from: "review", event: "override", to: "design", count: 1 },
    { from: "review", event: "override", to: "implement", count: 2 },
    { from: "implement", event: "submit_work", to: "review", count: 2 },
  ]);
  assert.equal(taken.get(rowKey("review", "override")), 3);
  assert.equal(taken.get(rowKey("implement", "submit_work")), 2);
  assert.equal(taken.size, 2);
});

test("a row's guard and command are jkb's words, absent ones null; every role's op classes come with the graph", () => {
  const worded = {
    ...machine,
    transitions: machine.transitions.map((t, i) => (i === 1 ? { ...t, guard: "a landing is recorded", command: "jkb workflow observe <uid>" } : t)),
  };
  const g = decodeWorkflowGraph(
    ok({ result: "workflow_graph", graph: { strategy: "x", graph: "g", describe: "d", workflow: worded, lifecycle: machine, role_ops: { operator: ["read"] } } }),
  );
  assert.equal(g.ok, true);
  assert.equal(g.value.workflow.transitions[1].guard, "a landing is recorded");
  assert.equal(g.value.workflow.transitions[1].command, "jkb workflow observe <uid>");
  assert.equal(g.value.workflow.transitions[0].guard, null, "an older jkb's row has no guard words");
  assert.equal(g.value.workflow.transitions[0].command, null);
  assert.deepEqual(g.value.role_ops, { operator: ["read"] });
  const older = decodeWorkflowGraph(ok({ result: "workflow_graph", graph: { strategy: "x", graph: "g", describe: "d", workflow: machine, lifecycle: machine } }));
  assert.deepEqual(older.value.role_ops, {});
  const bad = (graph) => decodeWorkflowGraph(ok({ result: "workflow_graph", graph: { strategy: "x", graph: "g", describe: "d", workflow: machine, lifecycle: machine, ...graph } })).ok;
  assert.equal(bad({ role_ops: { operator: "read" } }), false);
  assert.equal(bad({ workflow: { ...machine, transitions: [{ ...machine.transitions[0], guard: 3 }] } }), false);
});

// `workflow.roles`, read from what jkb answers for every preset (fixtures/workflow-roles.json, which
// `roles_fixture_matches_presets` in crates/jkb-api holds to the op).
const rolesFixture = JSON.parse(fs.readFileSync(path.join(import.meta.dirname, "..", "..", "app", "test", "fixtures", "workflow-roles.json"), "utf8"));

test("workflow.roles asks for a strategy's roles, or the default's", () => {
  assert.deepEqual(workflowOps.roles(), { op: "workflow.roles" });
  assert.deepEqual(workflowOps.roles("autonomous"), { op: "workflow.roles", strategy: "autonomous" });
});

test("every preset's workflow.roles answer decodes whole, every role once", () => {
  assert.deepEqual(Object.keys(rolesFixture).sort(), ["autonomous", "coordinated", "design-reviewed"]);
  for (const [name, roles] of Object.entries(rolesFixture)) {
    const d = decodeRoles(ok({ result: "workflow_roles", roles }));
    assert.equal(d.ok, true, name);
    assert.deepEqual(d.value, roles, `${name}: nothing dropped or renamed`);
    assert.deepEqual(
      d.value.roles.map((r) => r.name),
      [
        "operator",
        "coordinator",
        "designer",
        "implementer",
        "reviewer",
        "systemic_reviewer",
        "investigator",
        "advocate",
        "judge",
      ],
    );
    assert.ok(d.value.roles.every((r) => r.ops.every((o) => o.describe.length > 0)), `${name}: every op class has its sentence`);
  }
  const autonomous = decodeRoles(ok({ result: "workflow_roles", roles: rolesFixture.autonomous })).value;
  const coordinator = autonomous.roles.find((r) => r.name === "coordinator");
  assert.equal(coordinator.lands, true);
  assert.ok(coordinator.ops.some((o) => o.name === "land"), "the strategy's lands toggle shows as the land op class");
});

test("a malformed or foreign answer is refused, and a missing acts_in is null", () => {
  const roles = rolesFixture["design-reviewed"];
  assert.equal(decodeRoles(ok({ result: "workflow_graph", roles })).ok, false);
  assert.equal(decodeRoles(ok({ result: "workflow_roles", roles: { ...roles, roles: [{ name: "x" }] } })).ok, false);
  assert.equal(decodeRoles(ok({ result: "workflow_roles", roles: { ...roles, toggles: [{ name: "lands" }] } })).ok, false);
  const bad = { ...roles.roles[0], toggled_by: [{ toggle: "lands", on: "yes" }] };
  assert.equal(decodeRoles(ok({ result: "workflow_roles", roles: { ...roles, roles: [bad] } })).ok, false);
  const { acts_in: _, ...lands } = roles.toggles.find((t) => t.name === "lands");
  const d = decodeRoles(ok({ result: "workflow_roles", roles: { ...roles, toggles: [lands] } }));
  assert.equal(d.ok, true);
  assert.equal(d.value.toggles[0].acts_in, null);
  // An older daemon sends a toggle with no phases: read as none.
  const { phase_domain: _d, phases: _p, ...older } = roles.toggles.find((t) => t.name === "lands");
  const o = decodeRoles(ok({ result: "workflow_roles", roles: { ...roles, toggles: [older] } }));
  assert.equal(o.ok, true);
  assert.deepEqual([o.value.toggles[0].phase_domain, o.value.toggles[0].phases], [[], []]);
  const badPhases = { ...older, phases: "implement" };
  assert.equal(decodeRoles(ok({ result: "workflow_roles", roles: { ...roles, toggles: [badPhases] } })).ok, false);
  const failure = { ok: false, error: { code: "bad_request", message: "unknown variant" } };
  assert.equal(decodeRoles(failure), failure, "a refusal passes through");
});

test("a role's toggle marks say which toggle grants what, on or off in this strategy", () => {
  const view = rolesFixture["design-reviewed"];
  const coordinator = view.roles.find((r) => r.name === "coordinator");
  assert.deepEqual(toggleMarks(view, coordinator), [
    { toggle: "approves_design", label: "approves designs", on: false, controls: ["approve_design", "reject_design"], phases: [] },
    { toggle: "lands", label: "lands", on: false, controls: ["land"], phases: [] },
    { toggle: "edits_design", label: "edits designs", on: false, controls: ["design_text"], phases: [] },
  ]);
  // A phase-valued toggle says where its holder holds it; the operator holds it everywhere.
  const editsDesign = (v, role) => toggleMarks(v, v.roles.find((r) => r.name === role)).find((m) => m.toggle === "edits_design");
  assert.deepEqual(editsDesign(rolesFixture.coordinated, "coordinator").phases, ["design_review"]);
  assert.equal(editsDesign(rolesFixture.coordinated, "coordinator").on, true);
  assert.deepEqual(editsDesign(rolesFixture.autonomous, "coordinator").phases, ["implement"]);
  assert.deepEqual(editsDesign(rolesFixture.coordinated, "operator").phases, []);
  const edits = rolesFixture.coordinated.toggles.find((t) => t.name === "edits_design");
  assert.deepEqual(edits.phase_domain, ["design_review", "implement", "review", "systemic_review", "landable"]);
  const coordinated = rolesFixture.coordinated;
  assert.equal(toggleMarks(coordinated, coordinated.roles.find((r) => r.name === "coordinator"))[0].on, true);
  assert.deepEqual(toggleMarks(view, view.roles.find((r) => r.name === "designer")), [], "no toggle can name a designer");
});

test("a role's agents are the templates acting as it in any agent set, never a fragment", () => {
  const agents = [
    agent({ name: "a", workflow: "task-swarm", role: "reviewer" }),
    agent({ name: "b", workflow: "code-review", role: "reviewer" }),
    agent({ name: "c", workflow: "code-review", role: "reviewer", fragment: true }),
    agent({ name: "d", role: "implementer" }),
  ];
  assert.deepEqual(templatesActingAs(agents, "reviewer").map((a) => a.name), ["a", "b"]);
  assert.deepEqual(templatesActingAs(agents, "systemic_reviewer"), []);
});
