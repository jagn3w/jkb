//! The work queue as `@jkb/core` reads it: the decoders over the wire the Rust side answers
//! (`fixtures/queue-wire.json`, held to `jkb_api::Response` by `the_answers_are_the_wire_the_app_decodes`
//! in `crates/jkb-api/src/queue.rs`), and the requests. Runs against `dist/`.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import test from "node:test";

import { decodeQueuePrompt, decodeQueueView, decodeQueues, queueOps, scopeOf } from "../dist/index.js";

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
