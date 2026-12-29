//! Approved without you as `@jkb/core` reads it: `workflow.approvals` and `workflow.revisit` asked
//! and decoded, a session card's `approved` list, the strategies listing's operator kinds, and what
//! Revisit will do said from jkb's verdict. Runs against `dist/`.

import assert from "node:assert/strict";
import test from "node:test";

import {
  approvalsOp,
  decodeApprovals,
  decodeRevisited,
  decodeSessionSummaries,
  decodeStrategies,
  revisitedWords,
  revisitOp,
  revisitWords,
} from "../dist/index.js";

const ok = (value) => ({ ok: true, value });

const approval = {
  row: 41,
  at: "2026-12-19T10:00:00.000Z",
  task: { uid: "task:a", title: "Parse the config" },
  actor: "session:s1",
  session: "s1",
  session_name: "Parser work",
  role: "coordinator",
  strategy: { name: "coordinated", version: null },
  design: "Design:\nRead it twice.\n\nOperator decisions:\n- none",
  earlier: "Design:\nRead it once.",
  diff: [
    { kind: "same", text: "Design:" },
    { kind: "removed", text: "Read it once." },
    { kind: "added", text: "Read it twice." },
  ],
  operator_decisions: "Operator decisions:\n- none",
  phase: "implement",
  building: false,
  building_since: null,
  revisit: { allowed: true, outcome: "returned", refusal: null },
  from_the_future: 1,
};

test("workflow.approvals and workflow.revisit are asked as the wire spells them", () => {
  assert.deepEqual(approvalsOp("s1"), { op: "workflow.approvals", session: "s1" });
  assert.deepEqual(revisitOp("task:a", 41, "  "), { op: "workflow.revisit", uid: "task:a", approval: 41 });
  assert.deepEqual(revisitOp("task:a", 41, " look again "), { op: "workflow.revisit", uid: "task:a", approval: 41, note: "look again" });
});

test("approvals decode in full, ignoring a field they do not know; a malformed one is refused", () => {
  const d = decodeApprovals(ok({ result: "approvals", approvals: [approval] }));
  assert.ok(d.ok, JSON.stringify(d));
  const a = d.value[0];
  assert.equal(a.task.title, "Parse the config");
  assert.equal(a.diff[1].kind, "removed");
  assert.equal(a.revisit.outcome, "returned");
  assert.equal("from_the_future" in a, false);
  const older = decodeApprovals(ok({ result: "approvals", approvals: [{ ...approval, session_name: undefined, operator_decisions: null, earlier: null, diff: [] }] }));
  assert.ok(older.ok);
  assert.equal(older.value[0].session_name, null);
  for (const bad of [{ ...approval, diff: [{ kind: "moved", text: "x" }] }, { ...approval, revisit: { allowed: true, outcome: "later" } }, { ...approval, row: "41" }]) {
    assert.equal(decodeApprovals(ok({ result: "approvals", approvals: [bad] })).ok, false);
  }
  const r = decodeRevisited(ok({ result: "revisited", revisited: { outcome: "change_task", uid: "task:c", phase: "design" } }));
  assert.ok(r.ok);
  assert.equal(revisitedWords(r.value), "A change task was filed; its design comes to you.");
  assert.equal(decodeRevisited(ok({ result: "revisited", revisited: { outcome: "maybe", uid: "x", phase: "y" } })).ok, false);
});

test("Revisit says what it will do before the click, from jkb's verdict", () => {
  assert.equal(revisitWords({ allowed: true, outcome: "returned", refusal: null }, undefined), "Send back to you: nothing is built yet, so the task waits for your approval");
  assert.equal(
    revisitWords({ allowed: true, outcome: "change_task", refusal: null }, "12m ago"),
    "File a change: building began 12m ago; it carries on, and the change comes to you",
  );
  assert.equal(revisitWords({ allowed: false, outcome: null, refusal: "the task is cancelled" }, undefined), undefined);
});

test("a session card carries its approvals without you; an older daemon's has none", () => {
  const card = {
    summary: { session: "s1", state: "live", cwd: "/w", started_at_ms: 1, ended_at_ms: null, claims: 0, last_event_ms: null, stalled: false, stalled_for_ms: null },
    name: { rung: "dir", dir: "/w" },
    branch: null,
    repo: null,
    prompt: null,
    holds: [],
    agents: [],
  };
  const older = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [card] }));
  assert.ok(older.ok, JSON.stringify(older));
  assert.deepEqual(older.value[0].approved, []);
  const refs = [{ row: 41, at: approval.at, task: approval.task }];
  const now = decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, approved: refs }] }));
  assert.deepEqual(now.value[0].approved, refs);
  assert.equal(decodeSessionSummaries(ok({ result: "session_summaries", sessions: [{ ...card, approved: [{ row: 1 }] }] })).ok, false);
});

test("the strategies listing carries the operator kinds jkb declares; an older daemon's has none", () => {
  const listing = { result: "strategies", strategies: [], default: "design-reviewed" };
  const kinds = [{ kind: "security", describe: "it touches security boundaries" }];
  const d = decodeStrategies(ok({ ...listing, operator_kinds: kinds }));
  assert.ok(d.ok);
  assert.deepEqual(d.value.operator_kinds, kinds);
  assert.equal(decodeStrategies(ok(listing)).value.operator_kinds, undefined);
  assert.equal(decodeStrategies(ok({ ...listing, operator_kinds: [{ kind: 1 }] })).ok, false);
});
