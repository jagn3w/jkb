//! The work board as `@jkb/core` reads it: the decoders over the wire the Rust side answers
//! (`fixtures/board-wire.json`, held to `jkb_api::Response` by `board_wire` in
//! `crates/jkb-api/src/tasks.rs`), and the requests. Runs against `dist/`.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import test from "node:test";

import { boardOps, decodeBoard, decodeGoverningDesign, decodeWorkflowMove, decodeWorkflowShown, laneKey, sameLane } from "../dist/index.js";

const wire = JSON.parse(fs.readFileSync(path.join(import.meta.dirname, "fixtures", "board-wire.json"), "utf8"));
const ok = (value) => ({ ok: true, value });

test("a board decodes with its cards, their moves and the facets", () => {
  const got = decodeBoard(ok(wire.board));
  assert.equal(got.ok, true, JSON.stringify(got));
  const b = got.value;
  assert.equal(b.repo, "jkb");
  assert.deepEqual(b.columns, ["design", "design_review"]);
  const [card] = b.cards;
  assert.equal(card.column, "design_review");
  assert.equal(card.priority, 1);
  assert.equal(card.hold.uid, "task:a-1");
  assert.equal(card.hold.waits_on[0].title, "The dependency");
  assert.equal(card.step.number, 2);
  assert.equal(card.plan.uid, "plan:p-1");
  assert.deepEqual(card.queue, { repo_position: 0, global_position: 3 });
  assert.equal(card.moves[0].event, "approve_design");
  assert.equal(card.moves[0].to, "implement");
  assert.equal(card.moves[0].allowed, true);
  assert.equal(card.moves[1].allowed, false);
  assert.match(card.moves[1].refusal, /operator/);
  const [odd] = b.unreadable;
  assert.equal(odd.hold.strategy, null);
  assert.equal(odd.queue, null);
  assert.deepEqual(odd.moves, []);
  assert.deepEqual(b.settled_counts, { landed: 4, cancelled: 1 });
  assert.equal(b.facets.plans[0].count, 1);
  assert.equal(b.facets.steps[0].plan, "plan:p-1");
  assert.equal(b.facets.strategies[0].name, "design-reviewed");
  assert.match(b.queue_unreadable, /unreadable metadata/);
  const readable = structuredClone(wire.board);
  delete readable.board.queue_unreadable;
  assert.equal(decodeBoard(ok(readable)).value.queue_unreadable, null, "absent when the queue reads");
});

test("a malformed board is refused, never half-read", () => {
  const bad = structuredClone(wire.board);
  bad.board.cards[0].moves[0].allowed = "yes";
  assert.equal(decodeBoard(ok(bad)).ok, false);
  assert.equal(decodeBoard(ok({ result: "queue" })).ok, false);
});

test("a fire's refusal decodes", () => {
  const got = decodeWorkflowMove(ok(wire.moved));
  assert.equal(got.ok, true, JSON.stringify(got));
  assert.equal(got.value.moved, false);
  assert.match(got.value.refusal, /no longer in `design`/);
});

test("the requests: filters as the op's fields, and every fire names its phase", () => {
  assert.deepEqual(boardOps.board({}), { op: "task.board" });
  assert.deepEqual(boardOps.board({ repo: "jkb", plan: null, claimed: "any", settled: true }), { op: "task.board", repo: "jkb", no_plan: true, settled: true });
  assert.deepEqual(boardOps.board({ plan: "plan:p", step: "step:s", strategy: "team", claimed: "unclaimed" }), {
    op: "task.board",
    plan: "plan:p",
    step: "step:s",
    strategy: "team",
    claimed: "unclaimed",
  });
  assert.deepEqual(boardOps.fire("task:a", "cancel", "implement"), { op: "workflow.fire", uid: "task:a", event: "cancel", from: "implement" });
  assert.deepEqual(boardOps.fire("task:a", "submit_systemic", "systemic_review", "why"), {
    op: "workflow.fire",
    uid: "task:a",
    event: "submit_systemic",
    from: "systemic_review",
    reason: "why",
  });
  // A digest only when given: the CLI's and the board's fires name none.
  assert.equal("design_digest" in boardOps.fire("task:a", "approve_design", "design_review"), false);
  assert.equal("design_digest" in boardOps.fire("task:a", "approve_design", "design_review", undefined), false);
  assert.deepEqual(boardOps.fire("task:a", "approve_design", "design_review", undefined, "d1"), {
    op: "workflow.fire",
    uid: "task:a",
    event: "approve_design",
    from: "design_review",
    design_digest: "d1",
  });
  assert.deepEqual(boardOps.fire("task:a", "reject_design", "design_review", "split it", "d1"), {
    op: "workflow.fire",
    uid: "task:a",
    event: "reject_design",
    from: "design_review",
    reason: "split it",
    design_digest: "d1",
  });
  assert.deepEqual(boardOps.show("task:a"), { op: "workflow.show", uid: "task:a" });
});

test("a task's workflow decodes with its governing design, as jkb serves it", () => {
  const got = decodeWorkflowShown(ok(wire.workflow));
  assert.equal(got.ok, true, JSON.stringify(got));
  const w = got.value;
  assert.equal(w.phase, "design_review");
  assert.deepEqual(w.may_fire, ["approve_design", "reject_design"]);
  assert.deepEqual(w.operator_only.map((k) => k.kind), ["flagged"]);
  assert.equal(w.design.summary, "read it once.");
  assert.match(w.design.text, /^Design \(revised; split\):/);
  assert.match(w.design.decisions_text, /^Operator decisions:/);
  assert.match(w.design.digest, /^[0-9a-f]{64}$/);
  assert.deepEqual(w.design.earlier, ["Design: first"]);
  // Any other phase: no design, and an older daemon's answer has no field.
  const other = structuredClone(wire.workflow);
  delete other.workflow.design;
  delete other.workflow.operator_only;
  assert.equal(decodeWorkflowShown(ok(other)).value.design, null);
  assert.deepEqual(decodeWorkflowShown(ok(other)).value.operator_only, []);
});

test("a governing design is accepted only whole", () => {
  const good = wire.workflow.workflow.design;
  assert.deepEqual(decodeGoverningDesign(good).earlier, ["Design: first"]);
  assert.deepEqual(decodeGoverningDesign({ ...good, earlier: undefined }).earlier, [], "from an older daemon");
  assert.equal(decodeGoverningDesign({ ...good, decisions_text: null }).decisions_text, null);
  for (const bad of [null, "x", { ...good, digest: 7 }, { ...good, text: undefined }, { ...good, summary: null }, { ...good, decisions_text: 3 }, { ...good, earlier: [1] }]) {
    assert.equal(decodeGoverningDesign(bad), undefined, JSON.stringify(bad));
  }
  const malformed = structuredClone(wire.workflow);
  malformed.workflow.design.digest = 7;
  assert.equal(decodeWorkflowShown(ok(malformed)).ok, false, "never half-read");
  assert.equal(decodeWorkflowShown(ok({ result: "workflow_moved" })).ok, false);
});

test("each card carries its lane and work state; the board its lane counts and every plan's steps", () => {
  const b = decodeBoard(ok(wire.board)).value;
  assert.deepEqual(b.cards[0].lane, { kind: "step", plan: "plan:p-1", step: "step:s-1" });
  assert.equal(b.cards[0].work.state, "active");
  assert.deepEqual(b.unreadable[0].lane, { kind: "no_plan" });
  assert.deepEqual(
    b.facets.lanes.map((l) => [laneKey(l.lane), l.count]),
    [
      ["step:plan:p-1:step:s-1", 1],
      ["open_work", 0],
      ["no_plan", 1],
    ],
  );
  assert.deepEqual(
    b.plans[0].steps.map((s) => s.text),
    ["An empty step", "The step"],
    "a step with no card is in the outline",
  );
  assert.equal(b.plans[0].sessions[0].session_name, "fleet coordinator", "the live session launched on the plan");
  assert.equal(b.offset, 0);
  assert.ok(sameLane(b.cards[0].lane, { kind: "step", plan: "plan:p-1", step: "step:s-1" }));
  assert.ok(!sameLane(b.cards[0].lane, { kind: "no_plan" }));
  const broken = structuredClone(wire.board);
  broken.board.cards[0].lane = { kind: "somewhere" };
  assert.equal(decodeBoard(ok(broken)).ok, false, "an unknown lane is refused, never guessed");
});

test("a lane, a state and a page are the op's fields", () => {
  assert.deepEqual(boardOps.board({ lane: { kind: "no_plan" }, state: "waiting", offset: 500 }), {
    op: "task.board",
    lane: { kind: "no_plan" },
    state: "waiting",
    offset: 500,
  });
  assert.deepEqual(boardOps.board({ offset: 0 }), { op: "task.board" });
});

test("a step's finished and the board's finished_plans decode, and read as none from an older daemon", () => {
  const b = decodeBoard(ok(wire.board)).value;
  assert.deepEqual(
    b.plans[0].steps.map((s) => s.finished),
    [false, false],
  );
  assert.equal(b.cards[0].step.finished, false);
  assert.equal(b.finished_plans, 1);
  const finished = structuredClone(wire.board);
  finished.board.plans[0].steps[1].finished = true;
  assert.equal(decodeBoard(ok(finished)).value.plans[0].steps[1].finished, true);
  const older = structuredClone(wire.board);
  delete older.board.finished_plans;
  for (const s of older.board.plans[0].steps) delete s.finished;
  delete older.board.cards[0].step.finished;
  const read = decodeBoard(ok(older)).value;
  assert.equal(read.finished_plans, 0);
  assert.deepEqual(
    read.plans[0].steps.map((s) => s.finished),
    [false, false],
  );
  assert.equal(read.cards[0].step.finished, false);
  const bad = structuredClone(wire.board);
  bad.board.plans[0].steps[0].finished = "yes";
  assert.equal(decodeBoard(ok(bad)).ok, false, "a malformed field is refused, never guessed");
});
