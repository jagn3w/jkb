//! The work board as `@jkb/core` reads it: the decoders over the wire the Rust side answers
//! (`fixtures/board-wire.json`, held to `jkb_api::Response` by `board_wire` in
//! `crates/jkb-api/src/tasks.rs`), and the requests. Runs against `dist/`.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import test from "node:test";

import { boardOps, decodeBoard, decodeWorkflowMove } from "../dist/index.js";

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
});
