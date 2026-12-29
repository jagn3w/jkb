//! The landing order of a staging branch's ready work, and why each entry waits (the Work tab design,
//! "Landing order: numbered inside the slated-to-land list, with the reason each waits"). Pure; runs
//! against `dist/`.

import assert from "node:assert/strict";
import test from "node:test";

import { decodeCloseMerged, decodeHold, decodePrObserved, landingOrder, landingReason, reachedLandable, taskCloseMergedOp } from "../dist/index.js";

const hold = (uid, over = {}) => ({ uid, title: `Task ${uid}`, phase: "landable", status: "needs_review", waits_on: [], review_rounds: 1, phase_since_ms: null, lag: null, ...over });
const group = (key, branch, holds) => ({ key, branch, holds });
const none = { landRows: [], waitsOnYou: () => false };
const view = (g) => g;

test("ready groups are numbered by when each reached landable, oldest first; one with no time recorded goes last", () => {
  const a = group("a", "swarm-task/a", [hold("a", { phase_since_ms: 3000 })]);
  const b = group("b", "swarm-task/b", [hold("b", { phase_since_ms: 1000 })]);
  const c = group("c", "swarm-task/c", [hold("c")]);
  const d = group("d", "swarm-task/d", [hold("d", { phase_since_ms: 2000 })]);
  const out = landingOrder([a, b, c, d], view, none);
  assert.deepEqual(
    out.map((l) => [l.position, l.group.key]),
    [
      [1, "b"],
      [2, "d"],
      [3, "a"],
      [4, "c"],
    ],
  );
  assert.ok(out.every((l) => l.reason.kind === "next"), "nothing recorded holds any of them");
  // A group's time is its landable tasks', the newest: it reached landable when its last one did.
  assert.equal(reachedLandable(group("g", null, [hold("x", { phase_since_ms: 5 }), hold("y", { phase_since_ms: 9 }), hold("z", { phase: "review", phase_since_ms: 50 })])), 9);
});

test("the scheduler's positions, when given, decide the order of the groups they name", () => {
  const a = group("a", null, [hold("a", { phase_since_ms: 1 })]);
  const b = group("b", null, [hold("b", { phase_since_ms: 2 })]);
  const c = group("c", null, [hold("c", { phase_since_ms: 3 })]);
  const out = landingOrder([a, b, c], view, none, new Map([["c", 1], ["b", 2]]));
  assert.deepEqual(
    out.map((l) => l.group.key),
    ["c", "b", "a"],
  );
});

test("a group's reason is the first that applies, in the design's order", () => {
  const g = group("g", "swarm-task/g", [hold("g", { waits_on: [{ uid: "task:dep", title: "The ui gate" }] }), hold("h", { phase: "review", review_rounds: 2 })]);
  const you = { landRows: [], waitsOnYou: () => true };
  // 1. Its own landing is queued or running.
  assert.deepEqual(landingReason(g, { ...you, landRows: [{ branch: "swarm-task/g", onto: "fleet/next", state: "running", since_ms: 7 }] }), { kind: "landing_now", state: "running", since_ms: 7 });
  // 2. Another branch's landing holds the repository's one slot.
  assert.deepEqual(landingReason(g, { ...you, landRows: [{ branch: "swarm-task/other", onto: "fleet/next", state: "pending", since_ms: 5 }] }), {
    kind: "slot_held",
    by_branch: "swarm-task/other",
    since_ms: 5,
  });
  // 3. An unsettled dependency beats waiting on you.
  assert.deepEqual(landingReason(g, you), { kind: "waits_on", task: { uid: "task:dep", title: "The ui gate" } });
  // 4. Waiting on you.
  const g2 = group("g2", "b", [hold("g"), hold("h", { phase: "review", review_rounds: 2 })]);
  assert.deepEqual(landingReason(g2, you), { kind: "you" });
  // 5. A member's last review round is not clean.
  assert.deepEqual(landingReason(g2, none), { kind: "review_not_clean", task: { uid: "h", title: "Task h" }, round: 2 });
  // 6. Nothing applies.
  assert.deepEqual(landingReason(group("g3", "b", [hold("g")]), none), { kind: "next" });
  // A dependency inside the group lands with it, and holds nothing.
  assert.deepEqual(landingReason(group("g4", "b", [hold("g", { waits_on: [{ uid: "m", title: "Member" }] }), hold("m")]), none), { kind: "next" });
});

test("a hold's new facts decode, and are absent from an older daemon", () => {
  const base = {
    uid: "task:a",
    title: "A",
    status: "needs_review",
    phase: "design",
    claimed: true,
    claimed_at_ms: 1,
    bound_agents: [],
    strategy: null,
    unreadable: "x",
  };
  const old = decodeHold(base);
  assert.deepEqual([old.blocks, old.lag, old.phase_since_ms, old.waits_since_ms], [[], null, null, null]);
  const now = decodeHold({ ...base, blocks: [{ uid: "task:b", title: "B" }], lag: { status: "needs_review", implied: "review" }, phase_since_ms: 5, waits_since_ms: 4 });
  assert.deepEqual([now.blocks, now.lag, now.phase_since_ms, now.waits_since_ms], [[{ uid: "task:b", title: "B" }], { status: "needs_review", implied: "review" }, 5, 4]);
  assert.equal(decodeHold({ ...base, lag: { status: 3 } }), undefined, "a malformed lag is refused");
  assert.equal(decodeHold({ ...base, blocks: [{ uid: 1 }] }), undefined);
});

test("recording an already-merged task as landed sends what the landing history said, and reads the answer", () => {
  const observed = decodePrObserved({ ok: true, value: { result: "pr_facts", uid: "task:a", pr: 91, live_landing: false, resumed_at: null, superseded: null } });
  assert.deepEqual(observed, { ok: true, value: { live_landing: false, resumed_at: null, pr: 91 } });
  assert.deepEqual(taskCloseMergedOp("task:a", observed.value, 91, "d".repeat(40)), {
    op: "task.close_merged",
    uid: "task:a",
    merged: "yes",
    observed: { live_landing: false, resumed_at: null, pr: 91 },
    pr: 91,
    head: "d".repeat(40),
    dry_run: false,
  });
  assert.deepEqual(taskCloseMergedOp("task:a", observed.value, null, null), { op: "task.close_merged", uid: "task:a", merged: "yes", observed: observed.value, dry_run: false });
  assert.deepEqual(decodeCloseMerged({ ok: true, value: { result: "closed", refusal: null } }), { ok: true, value: null });
  assert.deepEqual(decodeCloseMerged({ ok: true, value: { result: "closed", refusal: "held" } }), { ok: true, value: "held" });
  assert.equal(decodeCloseMerged({ ok: true, value: { result: "other" } }).ok, false);
});
