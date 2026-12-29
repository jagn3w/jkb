//! The work queue as `@jkb/core` reads it: the decoders over the wire the Rust side answers
//! (`fixtures/queue-wire.json`, held to `jkb_api::Response` by `the_answers_are_the_wire_the_app_decodes`
//! in `crates/jkb-api/src/queue.rs`), and the requests. Runs against `dist/`.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import test from "node:test";

import { applyWrite, decodeOpReply, decodeSessionSent, sessionSendOp, decodeQueuePrompt, decodeQueueView, decodeQueues, planOps, queueOps, queueProgress, scopeOf } from "../dist/index.js";

const wire = JSON.parse(fs.readFileSync(path.join(import.meta.dirname, "fixtures", "queue-wire.json"), "utf8"));
const ok = (value) => ({ ok: true, value });

test("a queue decodes with its facts, its stub and its proposal", () => {
  const got = decodeQueueView(ok(wire.queue));
  assert.equal(got.ok, true, JSON.stringify(got));
  const q = got.value;
  assert.equal(q.repo, "jkb");
  assert.equal(q.remote, "https://example.com/org/jkb.git");
  assert.equal(q.seq, 4);
  assert.equal(q.stale_because[0].why, "added");
  const [first, stub, added] = q.entries;
  assert.equal(first.pinned, true);
  assert.equal(first.moved_from, 2);
  assert.equal(first.facts.unblocks, 2);
  assert.deepEqual(first.facts.unblocks_entries, ["plan:b-2"]);
  assert.equal(first.facts.best_priority, 1);
  assert.equal(stub.here, false);
  assert.equal(stub.facts, null, "a stub has no facts here");
  assert.equal(stub.design, null);
  assert.equal(added.unranked, true);
  assert.equal(added.kind, "task");
  assert.equal(q.proposal.seq, 4);
  assert.equal(q.proposal.entries[0].position_proposed, 0);
  assert.deepEqual(scopeOf(q), { repo: "jkb" });
});

test("a milestone's progress reads in sprints, in tasks for one sprint, and in sprints from an older daemon that counts no tasks", () => {
  const [first] = decodeQueueView(ok(wire.queue)).value.entries;
  assert.equal(first.facts.tasks_total, 5);
  assert.equal(first.facts.tasks_done, 3);
  assert.equal(queueProgress(first.facts), "1 of 3 sprints done");
  assert.equal(queueProgress({ ...first.facts, steps_total: 1, steps_done: 0 }), "3 of 5 tasks done");
  const view = wire.queue.queue;
  const { tasks_total, tasks_done, ...older } = view.entries[0].facts;
  void tasks_total;
  void tasks_done;
  const answer = (facts) => ({ ...wire.queue, queue: { ...view, entries: [{ ...view.entries[0], facts }] } });
  const old = decodeQueueView(ok(answer(older)));
  assert.equal(old.ok, true, JSON.stringify(old));
  assert.equal(old.value.entries[0].facts.tasks_total, undefined, "absent, never read as 0");
  assert.equal(old.value.entries[0].facts.tasks_done, undefined);
  assert.equal(queueProgress(old.value.entries[0].facts), "1 of 3 sprints done", "not \"no tasks yet\"");
  assert.equal(queueProgress({ ...old.value.entries[0].facts, steps_total: 1 }), "1 of 1 sprints done");
  // A daemon that counts and finds none says so.
  assert.equal(queueProgress({ ...first.facts, tasks_total: 0, tasks_done: 0 }), "no tasks yet");
  assert.equal(decodeQueueView(ok(answer({ ...older, tasks_total: -1 }))).ok, false);
});

test("every queue decodes: the global one and each repo's", () => {
  const got = decodeQueues(ok(wire.queues));
  assert.equal(got.ok, true, JSON.stringify(got));
  assert.equal(got.value.global.global, true);
  assert.equal(got.value.global.repo, null);
  assert.deepEqual(scopeOf(got.value.global), { global: true });
  assert.equal(got.value.queues.length, 1);
});

test("the prompt decodes as its text", () => {
  assert.deepEqual(decodeQueuePrompt(ok(wire.prompt)), { ok: true, value: "Rank the work queue." });
});

test("a malformed or mislabelled answer is refused, and a failure passes through", () => {
  assert.equal(decodeQueueView(ok(wire.prompt)).ok, false);
  const broken = structuredClone(wire.queue);
  broken.queue.entries[0].kind = "epic";
  assert.equal(decodeQueueView(ok(broken)).ok, false);
  const noFacts = structuredClone(wire.queue);
  noFacts.queue.entries[0].facts = { open: 1 };
  assert.equal(decodeQueueView(ok(noFacts)).ok, false);
  const failure = { ok: false, error: { code: "stale", message: "re-read" } };
  assert.equal(decodeQueueView(failure), failure);
});

test("the requests name the queue: a repo's or the global one", () => {
  assert.deepEqual(queueOps.show({ repo: "jkb" }), { op: "queue.show", repo: "jkb" });
  assert.deepEqual(queueOps.all(), { op: "queue.show" });
  assert.deepEqual(queueOps.prompt({ global: true }), { op: "queue.prompt", global: true });
  assert.deepEqual(queueOps.accept({ repo: "jkb" }, 5), { op: "queue.accept", repo: "jkb", proposal: 5 });
  assert.deepEqual(queueOps.reject({ global: true }, 5), { op: "queue.reject", global: true, proposal: 5 });
  assert.deepEqual(queueOps.pin({ repo: "jkb" }, "plan:a", 3), { op: "queue.pin", repo: "jkb", uid: "plan:a", expected: 3 });
  assert.deepEqual(queueOps.unpin({ repo: "jkb" }, "plan:a", 3), { op: "queue.unpin", repo: "jkb", uid: "plan:a", expected: 3 });
  assert.deepEqual(queueOps.move({ global: true }, "plan:a", 0, 3), { op: "queue.move", global: true, uid: "plan:a", to: 0, expected: 3 });
});

test("a write's answer replaces its view in place, and only a stale refusal reads again", () => {
  const queues = decodeQueues(ok(wire.queues)).value;
  const repoView = queues.queues[0];
  const answered = { ...repoView, seq: repoView.seq + 1 };
  const applied = applyWrite(queues, { ok: true, value: answered });
  assert.equal(applied.kind, "applied");
  assert.equal(applied.queues.queues[0].seq, repoView.seq + 1, "the answered view is shown");
  assert.equal(applied.queues.global, queues.global, "the global queue is left as it was read");
  const global = applyWrite(queues, { ok: true, value: { ...queues.global, seq: 99 } });
  assert.equal(global.queues.global.seq, 99);
  assert.deepEqual(applyWrite(queues, { ok: false, error: { code: "stale", message: "changed" } }), { kind: "reread" });
  assert.deepEqual(applyWrite(queues, { ok: false, error: { code: "invalid", message: "no" } }), { kind: "refused", message: "no" });
});

test("each entry carries where it stands: a task its work state, a plan its counts and who", () => {
  const q = decodeQueueView(ok(wire.queue)).value;
  const [plan, stub, task] = q.entries;
  assert.deepEqual([plan.plan_work.active, plan.plan_work.claimed, plan.plan_work.waiting], [1, 0, 2]);
  assert.equal(plan.plan_work.who[0].session_name, "fleet coordinator");
  assert.equal(plan.plan_work.who[0].in_tool_call, true);
  assert.equal(plan.plan_work.sessions[0].session_name, "plan coordinator", "the session launched on the plan, holding nothing");
  assert.equal(plan.plan_work.sessions[0].agent_id, null);
  assert.equal(plan.work, null);
  assert.equal(stub.work, null);
  assert.equal(stub.plan_work, null);
  assert.equal(task.work.state, "claimed");
  assert.equal(task.work.holder.session_state, "live");
  assert.equal(task.work.holder_ended, false);
  const broken = structuredClone(wire.queue);
  broken.queue.entries[2].work = { state: "busy" };
  assert.equal(decodeQueueView(ok(broken)).ok, false, "an unknown state is refused, never guessed");
});

test("Execute's in-flight refusal keeps who is on what, as the daemon sends it", () => {
  const got = decodeOpReply(409, JSON.stringify(wire.in_flight));
  assert.equal(got.ok, false);
  assert.equal(got.error.code, "in_flight");
  const d = got.error.in_flight;
  assert.ok(d !== undefined, "the detail survives the decode");
  assert.equal(d.active[0][0], "task:a-1");
  assert.equal(d.active[0][1].agent_type, "jkb-implementer");
  assert.equal(d.claimed[0][0], "task:b-2");
  assert.equal(d.claimed[0][1].session_state, "ended");
  assert.deepEqual(d.waiting, ["task:c-3"]);
  assert.equal(d.sessions[0][0], "plan:p-1", "the plan the live session was launched on");
  assert.equal(d.sessions[0][1].session_name, "plan coordinator");
  const older = structuredClone(wire.in_flight);
  delete older.in_flight.sessions;
  assert.deepEqual(decodeOpReply(409, JSON.stringify(older)).error.in_flight.sessions, [], "an older daemon names no session");
  const broken = structuredClone(wire.in_flight);
  broken.in_flight.claimed = [["task:b-2", { claimant: 7 }]];
  assert.equal(decodeOpReply(409, JSON.stringify(broken)).error.in_flight, undefined, "a malformed detail is dropped, never guessed");
  assert.equal(decodeOpReply(409, JSON.stringify(broken)).error.code, "in_flight", "the refusal itself still reads");
});

test("Execute's opt-ins and the step ask are design.prompt's own fields", () => {
  assert.deepEqual(planOps.play("plan:x", undefined, { onlyWaiting: true }), { op: "design.prompt", ask: { kind: "play", plan: "plan:x", only_waiting: true } });
  assert.deepEqual(planOps.play("plan:x", undefined, { onlyWaiting: false, takeOver: [] }), { op: "design.prompt", ask: { kind: "play", plan: "plan:x" } });
  assert.deepEqual(planOps.playStep("step:s", "mine@2", { takeOver: ["task:a"] }), {
    op: "design.prompt",
    ask: { kind: "step", step: "step:s", strategy: "mine", take_over: ["task:a"] },
  });
  assert.deepEqual(planOps.playTask("task:a", ["task:a"]), { op: "design.prompt", ask: { kind: "task", uid: "task:a", take_over: ["task:a"] } });
  assert.deepEqual(planOps.playTask("task:a", []), { op: "design.prompt", ask: { kind: "task", uid: "task:a" } });
});

test("Send to is session.send's own shape, and its answer decodes as the daemon sends it", () => {
  assert.deepEqual(sessionSendOp("s-1", ["step:s"], "  "), { op: "session.send", session: "s-1", targets: ["step:s"] });
  assert.deepEqual(sessionSendOp("s-1", ["task:a"], "first this"), { op: "session.send", session: "s-1", targets: ["task:a"], note: "first this" }, "no repository is ever sent");
  const got = decodeSessionSent(ok(wire.session_sent));
  assert.equal(got.ok, true, JSON.stringify(got));
  assert.equal(got.value.request, "send-7");
  assert.deepEqual(got.value.tasks, ["task:a-1"]);
  assert.equal(decodeSessionSent(ok({ result: "session_sent", sent: { request: 7 } })).ok, false);
});

test("an entry's finished count decodes, and reads as 0 from an older daemon", () => {
  const q = decodeQueueView(ok(wire.queue)).value;
  assert.equal(q.entries[0].facts.finished, 4);
  const older = structuredClone(wire.queue);
  delete older.queue.entries[0].facts.finished;
  assert.equal(decodeQueueView(ok(older)).value.entries[0].facts.finished, 0);
  const bad = structuredClone(wire.queue);
  bad.queue.entries[0].facts.finished = -1;
  assert.equal(decodeQueueView(ok(bad)).ok, false);
});
