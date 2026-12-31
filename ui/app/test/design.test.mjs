//! The Design tab's Document pane (D53.4–5) without a window: main's live-update feeds against a
//! stand-in daemon, the renderer's design session against a stand-in jkb (a Yjs document playing the
//! table), the *Discuss* terminal spec, and the margin's line state.
//
// Bundled with esbuild, as in shell.test.mjs. `yjs` is left external, so the test's own documents and
// the session's are one Yjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as path from "node:path";
import test, { afterEach } from "node:test";

import * as esbuild from "esbuild";

import { bundleDir } from "./bundle-dir.mjs";

const here = import.meta.dirname;
// Every module-level load goes before the first test(): bundle-dir.mjs says why.
const { dir: work, guard } = bundleDir("jkb-app-design-");
const require = createRequire(import.meta.url);

const load = guard(async (entry) => {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({
    entryPoints: [entry],
    bundle: true,
    format: "cjs",
    platform: "node",
    outfile,
    logLevel: "silent",
    // The bundle is written outside the package, so `yjs` is kept external by its resolved path.
    plugins: [
      {
        name: "external-yjs",
        setup(build) {
          build.onResolve({ filter: /^yjs$/ }, () => ({ path: require.resolve("yjs"), external: true }));
        },
      },
    ],
  });
  return require(outfile);
});

const src = path.join(here, "..", "src");
const { DesignFeeds, DESIGN_GROUP } = await load(path.join(src, "main", "designFeeds.ts"));
const { DesignSession } = await load(path.join(src, "renderer", "src", "design", "session.ts"));
const { discussSpec, exclusive, repoDir } = await load(path.join(src, "renderer", "src", "design", "discuss.ts"));
const { SessionRegistry } = await load(path.join(src, "renderer", "src", "design", "registry.ts"));
const { INITIAL_LISTING, listingFailed, listingLoaded, listingLoading } = await load(path.join(src, "renderer", "src", "design", "listing.ts"));
const { LAUNCH_SCRIPT } = await load(path.join(src, "renderer", "src", "design", "launch.ts"));
const { createAndOpen, createDesign, createTargets, defaultTarget } = await load(path.join(src, "renderer", "src", "design", "create.ts"));
const { SIDEBAR_WIDTH, clampSidebarWidth, parseSidebarWidth } = await load(path.join(src, "renderer", "src", "design", "sidebarWidth.ts"));
const { DEFAULT_MEASURE, MEASURES, MEASURE_KEY, marginCollapsed, measureLength, parseMeasure } = await load(path.join(src, "renderer", "src", "design", "measure.ts"));
const { APPROVE_BUSY, approveBlocked, approveSelection, inFlight, settle, IDLE_TIMEOUT_MS } = await load(path.join(src, "renderer", "src", "design", "approve.ts"));
const { changeAndReload, listRetired, nestedCount, restoreDesign, retireConfirm, retiredByRepo, retireDesign, sidebarRepos } = await load(
  path.join(src, "renderer", "src", "design", "retire.ts"),
);
const { FAILED, REFUSED, approveAll, approveChange, confirmSelfApproved, requestChanges, requestChangesAll, undoChange } = await load(path.join(src, "renderer", "src", "design", "reviewActions.ts"));
const { notListedNotice, revealedTask } = await load(path.join(src, "renderer", "src", "design", "reveal.ts"));
const Y = require("yjs");

const TOPIC = "design/design.factory-1";
const ok = (value) => ({ ok: true, value });
const err = (code, message = code) => ({ ok: false, error: { code, message } });
const tick = () => new Promise((r) => setImmediate(r));
async function until(cond, what) {
  for (let i = 0; i < 400; i++) {
    if (cond()) return;
    await new Promise((r) => setTimeout(r, 2));
  }
  assert.fail(`timed out waiting for ${what}`);
}

// ---- main's feeds --------------------------------------------------------------------------------

/** A daemon that answers each op from a script of handlers, recording what it was asked. */
function scriptedDaemon(handlers) {
  const calls = [];
  const queue = [];
  const op = async (request, options) => {
    calls.push({ request, options });
    const h = handlers[request.op];
    if (h === undefined) return err("bad_request", `unexpected ${request.op}`);
    return h(request, options);
  };
  return { op, calls, queue };
}

/** A poll answer that waits until released, as a held long-poll does. */
function heldPolls() {
  const pending = [];
  return {
    poll: () => new Promise((resolve) => pending.push(resolve)),
    answer(value) {
      const r = pending.shift();
      assert.ok(r, "a poll is held");
      r(value);
    },
    get waiting() {
      return pending.length;
    },
  };
}

test("a feed joins the app's group, then delivers each update to every window holding it, and acks", async () => {
  const polls = heldPolls();
  const daemon = scriptedDaemon({
    "mq.group_create": () => ok({ result: "created", created: true }),
    "mq.poll": polls.poll,
    "mq.ack": (r) => ok({ result: "position", position: r.seq }),
  });
  const heard = [];
  const feeds = new DesignFeeds(daemon.op, (owner, event) => heard.push({ owner, event }), { sleep: tick });
  const joined = await feeds.subscribe(1, TOPIC);
  assert.deepEqual(joined, ok(null));
  assert.deepEqual(daemon.calls[0].request, { op: "mq.group_create", topic: TOPIC, group: DESIGN_GROUP });
  assert.deepEqual(await feeds.subscribe(2, TOPIC), ok(null), "a second window shares the joined feed");
  await until(() => polls.waiting === 1, "the long-poll");
  const poll = daemon.calls.find((c) => c.request.op === "mq.poll");
  assert.equal(poll.request.group, DESIGN_GROUP);
  assert.ok(poll.options.waitMs > 0, "a poll is a long-poll");

  polls.answer(
    ok({
      result: "messages",
      messages: [
        { seq: 7, kind: "update", payload: { design: "design:factory-1", seq: 3, update: "AA==" } },
        { seq: 8, kind: "other", payload: {} },
        { seq: 9, kind: "update", payload: { design: "design:factory-1", seq: 4, update: null } },
        { seq: 10, kind: "prompt", payload: { design: "design:factory-1", prompt: "prompt:p" } },
        { seq: 11, kind: "prompt", payload: { design: "design:factory-1" } },
        { seq: 12, kind: "span", payload: { design: "design:factory-1", span: "span:s", state: "APPROVED" } },
        { seq: 13, kind: "span", payload: { design: "design:factory-1", span: "span:s" } },
        { seq: 14, kind: "thread", payload: { design: "design:factory-1", thread: "thread:t", what: "replied" } },
        { seq: 15, kind: "thread", payload: { design: "design:factory-1" } },
      ],
    }),
  );
  await until(() => daemon.calls.some((c) => c.request.op === "mq.ack"), "the ack");
  assert.deepEqual(
    heard.map((h) => [h.owner, h.event.kind, h.event.seq ?? h.event.prompt ?? h.event.span ?? h.event.thread, h.event.update]),
    [
      [1, "update", 3, "AA=="],
      [2, "update", 3, "AA=="],
      [1, "update", 4, null],
      [2, "update", 4, null],
      [1, "prompt", "prompt:p", undefined],
      [2, "prompt", "prompt:p", undefined],
      [1, "span", "span:s", undefined],
      [2, "span", "span:s", undefined],
      [1, "thread", "thread:t", undefined],
      [2, "thread", "thread:t", undefined],
    ],
  );
  assert.equal(daemon.calls.find((c) => c.request.op === "mq.ack").request.seq, 15, "acked through the last message");
  assert.equal(daemon.calls.filter((c) => c.request.op === "mq.group_create").length, 1, "one feed per topic");

  // The feed ends when its last window goes: after the held poll answers, nothing more is asked.
  feeds.unsubscribe(1, TOPIC);
  feeds.closeAll(2);
  await until(() => polls.waiting === 1, "the next poll");
  polls.answer(ok({ result: "messages", messages: [] }));
  await until(() => feeds.topics.length === 0, "the feed to end");
  const asked = daemon.calls.length;
  await tick();
  assert.equal(daemon.calls.length, asked);
});

test("a feed waits out an unreachable daemon, says so, and says when it is back", async () => {
  let down = 2;
  const polls = heldPolls();
  const daemon = scriptedDaemon({
    "mq.group_create": () => (down-- > 0 ? err("unavailable", "cannot reach jkb serve") : ok({ result: "created", created: true })),
    "mq.poll": polls.poll,
  });
  const heard = [];
  const feeds = new DesignFeeds(daemon.op, (_owner, event) => heard.push(event), { sleep: tick });
  const joined = await feeds.subscribe(1, TOPIC);
  assert.deepEqual(joined, ok(null), "the subscriber waited for the join rather than failing");
  assert.deepEqual(
    heard.map((e) => e.kind),
    ["error", "error", "live"],
  );
  assert.match(heard[0].message, /cannot reach/);
  feeds.closeAll();
  await until(() => polls.waiting === 1, "the poll");
  polls.answer(ok({ result: "messages", messages: [] }));
  await until(() => feeds.topics.length === 0, "the feed to end");
});

test("a group the queue removed is rejoined, and the window is told it may have missed updates", async () => {
  let polled = 0;
  const polls = heldPolls();
  const daemon = scriptedDaemon({
    "mq.group_create": () => ok({ result: "created", created: true }),
    "mq.poll": () => (polled++ === 0 ? err("no_such_group") : polls.poll()),
  });
  const heard = [];
  const feeds = new DesignFeeds(daemon.op, (_owner, event) => heard.push(event), { sleep: tick });
  await feeds.subscribe(1, TOPIC);
  await until(() => polls.waiting === 1, "the poll after the rejoin");
  assert.equal(daemon.calls.filter((c) => c.request.op === "mq.group_create").length, 2);
  assert.deepEqual(heard.map((e) => e.kind), ["gap"]);
  feeds.closeAll();
  polls.answer(ok({ result: "messages", messages: [] }));
  await until(() => feeds.topics.length === 0, "the feed to end");
});

test("only a design topic is subscribed to, and a design with no topic is refused, not retried", async () => {
  const daemon = scriptedDaemon({ "mq.group_create": () => err("no_such_topic", "no topic") });
  const feeds = new DesignFeeds(daemon.op, () => assert.fail("nothing to deliver"), { sleep: tick });
  for (const topic of ["claude/notify", "design/a/b", 5, undefined]) {
    const r = await feeds.subscribe(1, topic);
    assert.equal(r.ok, false);
    assert.equal(r.error.code, "bad_request");
  }
  assert.equal(daemon.calls.length, 0, "a refused topic asks the daemon nothing");
  const r = await feeds.subscribe(1, TOPIC);
  assert.equal(r.ok, false);
  assert.equal(r.error.code, "no_such_topic");
  assert.deepEqual(feeds.topics, []);
  assert.equal(daemon.calls.length, 1);
});

// ---- the renderer's session ----------------------------------------------------------------------

const b64 = (bytes) => Buffer.from(bytes).toString("base64");
const unb64 = (text) => new Uint8Array(Buffer.from(text, "base64"));

/** jkb, played by a Yjs document: the table is the merge of every update it accepted. */
function standInJkb(initial, { spans = [] } = {}) {
  const table = new Y.Doc({ gc: false });
  table.getText("body").insert(0, initial);
  let seq = 1;
  const listeners = new Set();
  const asked = [];
  const version = () => `${seq}.${b64(Y.encodeStateVector(table))}`;
  const jkb = {
    table,
    asked,
    get seq() {
      return seq;
    },
    refuseApply: undefined,
    spans,
    /** Another editor writes: stored, then announced. */
    writeElsewhere(change, { announce = true, inline = true } = {}) {
      let update;
      const capture = (u) => {
        update = u;
      };
      table.on("update", capture);
      table.transact(() => change(table.getText("body")));
      table.off("update", capture);
      seq += 1;
      if (announce) {
        for (const l of listeners) l({ topic: TOPIC, kind: "update", design: "d", seq, update: inline ? b64(update) : null });
      }
    },
    emit(event) {
      for (const l of listeners) l({ topic: TOPIC, ...event });
    },
    bridge: {
      async op(request) {
        asked.push(request);
        switch (request.op) {
          case "design.state": {
            const since = request.since === undefined ? undefined : unb64(request.since);
            return ok({ result: "design_update", update: b64(Y.encodeStateAsUpdate(table, since)), version: version(), seq });
          }
          case "design.apply": {
            if (jkb.refuseApply !== undefined) return jkb.refuseApply;
            Y.applyUpdate(table, unb64(request.update));
            seq += 1;
            return ok({ result: "design_written", written: { uid: "d", seq, version: version(), demoted: [] } });
          }
          case "design.cat": {
            const text = table.getText("body").toString();
            return ok({
              result: "design_text",
              design: { uid: "d", title: "T", text, marked: text, version: version(), seq, topic: TOPIC, spans: jkb.spans },
            });
          }
          default:
            return err("bad_request", request.op);
        }
      },
      subscribe: async () => ok(null),
      unsubscribe: () => undefined,
      onEvent(listener) {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
    },
  };
  return jkb;
}

const quick = { spansDelayMs: 0, minBackoffMs: 1, maxBackoffMs: 2 };

// Every session a test opens is disposed after it, passed or failed: one left retrying against a
// stand-in that stays down would keep its timers, and the run, alive forever.
const opened = [];
function Session(...args) {
  const s = new DesignSession(...args);
  opened.push(s);
  return s;
}
afterEach(() => {
  for (const s of opened.splice(0)) s.dispose();
});
const bodyOf = (doc) => doc.getText("body").toString();

test("a session loads the design, sends local edits as updates, and merges updates from elsewhere", async () => {
  const jkb = standInJkb("hello world");
  const s = Session(jkb.bridge, "d", TOPIC, quick);
  await s.open();
  assert.equal(s.text.toString(), "hello world");
  assert.equal(s.status.kind, "live");

  s.text.insert(5, ",");
  s.text.insert(12, "!");
  await s.idle();
  assert.equal(bodyOf(jkb.table), "hello, world!");
  const applies = jkb.asked.filter((r) => r.op === "design.apply");
  assert.ok(applies.length >= 1 && applies.length <= 2, "edits leave in order, merged while one is in flight");

  // The CLI edits: the announcement is a hint, and what the table holds is fetched.
  const before = jkb.asked.length;
  jkb.writeElsewhere((t) => t.insert(0, "Oh, "));
  await until(() => s.text.toString() === "Oh, hello, world!", "the announced update");
  assert.ok(jkb.asked.slice(before).some((r) => r.op === "design.state"), "an announcement is read from the table");

  // Too large to announce inline: the session fetches what it lacks.
  jkb.writeElsewhere((t) => t.insert(t.length, " Bye."), { inline: false });
  await until(() => s.text.toString().endsWith("Bye."), "the fetched update");

  // Missed entirely, then a gap is announced: the session catches up from its state vector.
  jkb.writeElsewhere((t) => t.delete(0, 4), { announce: false });
  assert.equal(s.text.toString(), "Oh, hello, world! Bye.");
  jkb.emit({ kind: "gap", message: "lost" });
  await until(() => s.text.toString() === "hello, world! Bye.", "the catch-up");
  s.dispose();
});

test("an update built on one the session missed is completed from the table", async () => {
  const jkb = standInJkb("abc");
  const s = Session(jkb.bridge, "d", TOPIC, quick);
  await s.open();
  jkb.writeElsewhere((t) => t.insert(3, "d"), { announce: false });
  jkb.writeElsewhere((t) => t.insert(4, "e"));
  await until(() => s.text.toString() === "abcde", "the pending merge to complete");
  s.dispose();
});

test("spans are kept only from an answer whose text is the document's, and *Discuss* waits for one", async () => {
  const span = { uid: "span:x", reviewer: "operator", anchored: true, start: 0, end: 5, text: "hello", state: "APPROVED", demoted: false, pieces: [], approved_by: "operator", approved_at: null, steps: [] };
  const jkb = standInJkb("hello world", { spans: [span] });
  const s = Session(jkb.bridge, "d", TOPIC, quick);
  await s.open();
  await until(() => s.current !== undefined, "the first spans");
  assert.equal(s.current.spans[0].uid, "span:x");

  // An answer read while the document differs is dropped.
  const kept = s.current;
  jkb.refuseApply = new Promise(() => undefined); // the apply hangs: the table lags the document
  s.text.insert(0, "x");
  assert.equal(await s.refreshSpans(), false);
  assert.equal(s.current, kept);
  s.dispose();

  // Settled: every edit sent, and the answer's text is what is shown.
  const jkb2 = standInJkb("one two");
  const t = Session(jkb2.bridge, "d", TOPIC, quick);
  await t.open();
  t.text.insert(7, " three");
  const settled = await t.settledVersion();
  assert.ok(settled.ok);
  assert.equal(settled.doc.text, "one two three");
  assert.equal(settled.doc.version.split(".")[0], String(jkb2.seq));
  t.dispose();
});

test("an announcement's bytes are never merged: a forged update cannot put text in the editor", async () => {
  const jkb = standInJkb("abc");
  const s = Session(jkb.bridge, "d", TOPIC, quick);
  await s.open();
  // Anyone who may send to the queue could announce any bytes, from any client and clock.
  const forger = new Y.Doc({ gc: false });
  forger.getText("body").insert(0, "INJECTED ");
  jkb.emit({ kind: "update", design: "d", seq: 99, update: b64(Y.encodeStateAsUpdate(forger)) });
  jkb.emit({ kind: "update", design: "d", seq: 100, update: b64(new Uint8Array([255, 1, 2])) });
  await until(() => jkb.asked.filter((r) => r.op === "design.state").length >= 2, "the re-read");
  await s.idle();
  await tick();
  assert.equal(s.text.toString(), "abc", "the table's text, not the announcement's");
  assert.notEqual(s.status.kind, "failed", "undecodable bytes in an announcement do not stop the session");
  s.dispose();
});

test("why there is no settled version is said as it is: stopped, unread, or moved", async () => {
  const jkb = standInJkb("abc");
  const s = Session(jkb.bridge, "d", TOPIC, quick);
  await s.open();
  const realOp = jkb.bridge.op;
  jkb.bridge.op = async (request) => (request.op === "design.cat" ? err("unavailable", "cannot reach jkb serve") : realOp(request));
  assert.deepEqual(await s.settledVersion(), { ok: false, why: { kind: "unread", message: "cannot reach jkb serve" } });
  jkb.bridge.op = async (request) => {
    // Another editor writes between the save and the read-back.
    if (request.op === "design.cat") jkb.writeElsewhere((t) => t.insert(0, "z"), { announce: false });
    return realOp(request);
  };
  assert.deepEqual(await s.settledVersion(), { ok: false, why: { kind: "moved" } });
  jkb.bridge.op = async (request) => (request.op === "design.apply" ? err("invalid", "the update does not apply") : realOp(request));
  s.text.insert(0, "x");
  await until(() => s.status.kind === "failed", "the refusal");
  const failed = await s.settledVersion();
  assert.equal(failed.ok, false);
  assert.equal(failed.why.kind, "failed");
  assert.match(failed.why.message, /does not apply/);
  s.dispose();
  assert.deepEqual(await s.settledVersion(), { ok: false, why: { kind: "closed" } });
});

test("a session is not editable until its first load has merged, nor after a refusal", async () => {
  const jkb = standInJkb("the real text");
  const realOp = jkb.bridge.op;
  let down = true;
  jkb.bridge.op = async (request) => (down && request.op === "design.state" ? err("unavailable", "down") : realOp(request));
  const s = Session(jkb.bridge, "d", TOPIC, quick);
  await s.open();
  assert.equal(s.status.kind, "retrying");
  assert.equal(s.editable, false, "an empty document before the load is not the design");
  down = false;
  await until(() => s.editable, "the load");
  assert.equal(s.text.toString(), "the real text");
  jkb.bridge.op = async (request) => (request.op === "design.apply" ? err("invalid", "no") : realOp(request));
  s.text.insert(0, "x");
  await until(() => s.status.kind === "failed", "the refusal");
  assert.equal(s.editable, false);
  s.dispose();
});

test("a read stopped past its budget is retried, never a refusal: the load and the spans read both recover", async () => {
  const jkb = standInJkb("the real text");
  const realOp = jkb.bridge.op;
  let stopped = true;
  const asked = [];
  jkb.bridge.op = async (request) => {
    asked.push(request.op);
    return stopped && (request.op === "design.state" || request.op === "design.cat")
      ? err("read_timeout", "design.state ran past its 25 s read budget and was stopped")
      : realOp(request);
  };
  const s = Session(jkb.bridge, "d", TOPIC, quick);
  await s.open();
  assert.equal(s.status.kind, "retrying", "a stopped read is retried, not a failed session");
  await until(() => asked.filter((op) => op === "design.state").length > 1, "the load asked again");
  assert.equal(s.status.kind, "retrying");
  stopped = false;
  await until(() => s.editable, "the load");
  assert.equal(s.text.toString(), "the real text");
  await until(() => s.status.kind === "live", "live again");
  s.dispose();
});

test("a failed pull does not cancel a failed edit's retry: both are retried, and the edit is sent", async () => {
  const jkb = standInJkb("abc");
  const s = Session(jkb.bridge, "d", TOPIC, { spansDelayMs: 0, minBackoffMs: 5, maxBackoffMs: 5 });
  await s.open();
  const realOp = jkb.bridge.op;
  let down = true;
  jkb.bridge.op = async (request) => (down ? err("unavailable", "down") : realOp(request));
  s.text.insert(3, "d");
  await until(() => s.status.kind === "retrying", "the edit's retry");
  // A gap while the daemon is still down: the pull fails too, and schedules its own retry.
  jkb.emit({ kind: "gap", message: "lost" });
  await tick();
  down = false;
  await until(() => bodyOf(jkb.table) === "abcd", "the edit, resent");
  await s.idle();
  await until(() => s.status.kind === "live", "Saved");
  s.dispose();
});

// ---- the window's registry: one session per design -----------------------------------------------

/** A registry over a stand-in jkb, counting feed joins and leaves; its sessions are disposed after. */
function registryOver(jkb, options = quick) {
  const feed = { subscribed: 0, unsubscribed: 0 };
  const bridge = {
    ...jkb.bridge,
    op: (request) => jkb.bridge.op(request),
    subscribe: async (topic) => {
      feed.subscribed += 1;
      return jkb.bridge.subscribe(topic);
    },
    unsubscribe: (topic) => {
      feed.unsubscribed += 1;
      jkb.bridge.unsubscribe(topic);
    },
  };
  const registry = new SessionRegistry(bridge, options);
  const notices = () => registry.notices.map((n) => n.message);
  const attach = () => {
    const s = registry.attach({ uid: "d", topic: TOPIC, title: "Code Factory" });
    opened.push(s);
    return s;
  };
  return { registry, feed, notices, attach };
}

/** Make the stand-in's daemon unreachable until `back()`. */
function downUntilBack(jkb) {
  const realOp = jkb.bridge.op;
  let down = true;
  jkb.bridge.op = async (request) => (down ? err("unavailable", "down") : realOp(request));
  return {
    back() {
      down = false;
    },
  };
}

test("a design reopened while its old pane's edits are unsent reuses the session, and stays live", async () => {
  const jkb = standInJkb("abc");
  const { registry, feed, notices, attach } = registryOver(jkb);
  const first = attach();
  await until(() => first.status.kind === "live", "the load");
  const daemon = downUntilBack(jkb);
  first.text.insert(3, " typed");
  await until(() => first.status.kind === "retrying", "the retry");
  registry.detach(first);
  assert.deepEqual(notices(), ["Edits to Code Factory are still being saved in the background."]);

  const again = attach();
  assert.equal(again, first, "one session per design: the pane reattaches to the one still sending");
  assert.deepEqual(notices(), [], "shown again, its own status says how saving goes");
  daemon.back();
  await until(() => bodyOf(jkb.table) === "abc typed", "the old pane's edits, sent");
  await until(() => again.status.kind === "live", "Saved");
  assert.equal(feed.subscribed, 1);
  assert.equal(feed.unsubscribed, 0, "nothing ended the feed under the reopened pane");
  // Still hearing other editors.
  jkb.writeElsewhere((t) => t.insert(0, ">"));
  await until(() => again.text.toString() === ">abc typed", "a later edit from elsewhere");
  registry.detach(again);
  assert.equal(registry.session("d"), undefined, "nothing unsent and no pane: disposed");
  assert.equal(feed.unsubscribed, 1);
});

test("a detached session sends what it holds, then is disposed and leaves the feed", async () => {
  const jkb = standInJkb("abc");
  // No span re-read to wake the registry: the drained outbox alone must.
  const { registry, feed, notices, attach } = registryOver(jkb, { ...quick, spansDelayMs: 60_000 });
  const s = attach();
  await until(() => s.status.kind === "live", "the load");
  const daemon = downUntilBack(jkb);
  s.text.insert(3, " typed while away");
  await until(() => s.status.kind === "retrying", "the retry");
  registry.detach(s);
  assert.equal(registry.session("d"), s, "kept while it holds edits");
  assert.equal(notices().length, 1);
  daemon.back();
  await until(() => bodyOf(jkb.table) === "abc typed while away", "the held edit, sent after the pane left");
  await until(() => registry.session("d") === undefined, "the dispose once sent");
  assert.ok(s.doc.isDestroyed);
  assert.deepEqual(notices(), [], "\"still being saved\" is withdrawn once saved");
  assert.equal(feed.unsubscribed, 1);
});

test("a detached session's refused edit is reported naming the design, and its retries are bounded", async () => {
  const refused = standInJkb("abc");
  const r1 = registryOver(refused);
  const s = r1.attach();
  await until(() => s.status.kind === "live", "the load");
  const realOp = refused.bridge.op;
  let answer = err("unavailable", "down");
  refused.bridge.op = async (request) => (request.op === "design.apply" ? answer : realOp(request));
  s.text.insert(3, "d");
  await until(() => s.status.kind === "retrying", "the retry");
  r1.registry.detach(s);
  answer = err("invalid", "the update does not apply");
  await until(() => r1.registry.session("d") === undefined, "the dispose");
  assert.deepEqual(r1.notices(), ["Edits to Code Factory were not saved: invalid: the update does not apply"]);

  // A daemon that never answers: a detached session gives up after its retries, and says so.
  const gone = standInJkb("abc");
  const r2 = registryOver(gone, { ...quick, detachedRetries: 3 });
  const t = r2.attach();
  await until(() => t.status.kind === "live", "the load");
  downUntilBack(gone);
  t.text.insert(3, "d");
  await until(() => t.status.kind === "retrying", "the retry");
  r2.registry.detach(t);
  await until(() => r2.registry.session("d") === undefined, "the give-up");
  assert.match(r2.notices().at(-1), /^Edits to Code Factory were not saved: not saved after 3 retries/);
});

test("a report of lost edits stays until it is dismissed, whatever is said after it", async () => {
  const jkb = standInJkb("abc");
  const { registry, notices, attach } = registryOver(jkb);
  const s = attach();
  await until(() => s.status.kind === "live", "the load");
  const realOp = jkb.bridge.op;
  jkb.bridge.op = async (request) => (request.op === "design.apply" ? err("unavailable", "down") : realOp(request));
  s.text.insert(3, "d");
  await until(() => s.status.kind === "retrying", "the retry");
  registry.detach(s);
  jkb.bridge.op = async (request) => (request.op === "design.apply" ? err("invalid", "no") : realOp(request));
  await until(() => registry.session("d") === undefined, "the refusal");
  // Later notices — another design's, a Discuss not started — and a design reopened do not erase it.
  registry.notify("other", "closed", "A Discuss of Other was not started.");
  jkb.bridge.op = realOp;
  const t = attach();
  await until(() => t.status.kind === "live", "the fresh load");
  assert.deepEqual(notices(), ["Edits to Code Factory were not saved: invalid: no", "A Discuss of Other was not started."]);
  registry.notify("other", "closed", "A Discuss of Other was not started.");
  assert.equal(notices().length, 2, "the same notice is not repeated");
  // The reopened design is left with edits unsent, then they land: only "still being saved" goes.
  const daemon = downUntilBack(jkb);
  t.text.insert(0, "x");
  await until(() => t.status.kind === "retrying", "the retry");
  registry.detach(t);
  assert.equal(notices().length, 3);
  daemon.back();
  await until(() => registry.session("d") === undefined, "the save");
  assert.deepEqual(notices(), ["Edits to Code Factory were not saved: invalid: no", "A Discuss of Other was not started."]);
  const lost = registry.notices[0];
  registry.dismiss(lost.id);
  assert.deepEqual(notices(), ["A Discuss of Other was not started."]);
});

test("a Discuss waiting on a design the pane has left resolves as closed", async () => {
  const jkb = standInJkb("abc");
  // Retries far from their bound: the wait ends because the pane left, not because the session gave up.
  const { registry, attach } = registryOver(jkb, { ...quick, detachedRetries: 1_000_000 });
  const s = attach();
  await until(() => s.status.kind === "live", "the load");
  downUntilBack(jkb);
  s.text.insert(3, "d");
  const waiting = s.settledVersion();
  await until(() => s.status.kind === "retrying", "the retry");
  registry.detach(s);
  const late = new Promise((r) => setTimeout(() => r("still waiting"), 2000));
  assert.deepEqual(await Promise.race([waiting, late]), { ok: false, why: { kind: "closed" } });
  assert.notEqual(s.status.kind, "failed");
});

test("a stopped session is not reused: reopening the design opens a fresh one", async () => {
  const jkb = standInJkb("abc");
  const { registry, attach } = registryOver(jkb);
  const s = attach();
  await until(() => s.status.kind === "live", "the load");
  const realOp = jkb.bridge.op;
  jkb.bridge.op = async (request) => (request.op === "design.apply" ? err("invalid", "no") : realOp(request));
  s.text.insert(0, "x");
  await until(() => s.status.kind === "failed", "the refusal");
  jkb.bridge.op = realOp;
  const t = attach();
  assert.notEqual(t, s);
  assert.ok(s.doc.isDestroyed);
  await until(() => t.status.kind === "live", "the fresh load");
  registry.detach(t);
});

test("a design with no topic yet is joined once it has one, and re-read then", async () => {
  const jkb = standInJkb("");
  let topicExists = false;
  const joins = [];
  jkb.bridge.subscribe = async () => {
    joins.push(topicExists);
    return topicExists ? ok(null) : err("no_such_topic", "no topic");
  };
  const s = Session(jkb.bridge, "d", TOPIC, quick);
  await s.open();
  assert.match(s.feedProblem, /no topic/);
  // The CLI's first edit creates the topic; this editor never heard it announced.
  jkb.writeElsewhere((t) => t.insert(0, "first words"), { announce: false });
  topicExists = true;
  await until(() => s.feedProblem === undefined, "the join");
  await until(() => s.text.toString() === "first words", "the re-read after the join");
  assert.ok(joins.length >= 2);
  s.dispose();
});

test("a refresh keeps the designs it has while it loads, and when it fails", () => {
  const a = { uid: "design:a", title: "A", namespace: "designs/jkb", topic: "design/design.a" };
  let l = listingLoaded([a]);
  l = listingLoading(l);
  assert.deepEqual(l.designs, [a], "loading keeps the list, so the open design stays open");
  assert.equal(l.loading, true);
  l = listingFailed(l, "cannot reach jkb serve");
  assert.deepEqual(l.designs, [a]);
  assert.equal(l.error, "cannot reach jkb serve");
  assert.equal(listingLoaded([]).error, undefined);
  assert.equal(listingFailed(INITIAL_LISTING, "x").designs, undefined, "before any read there is no list to keep");
});

test("a Discuss is one at a time: a click while one is pending is ignored", async () => {
  let release;
  let runs = 0;
  const run = exclusive(async () => {
    runs += 1;
    await new Promise((r) => {
      release = r;
    });
  });
  const first = run();
  await run();
  assert.equal(runs, 1);
  release();
  await first;
  const again = run();
  assert.equal(runs, 2, "once the first is done, the next runs");
  release();
  await again;
});

test("a refused edit stops the session; an unreachable daemon is retried and the edit kept", async () => {
  const jkb = standInJkb("abc");
  const s = Session(jkb.bridge, "d", TOPIC, quick);
  await s.open();
  let attempts = 0;
  const realOp = jkb.bridge.op;
  jkb.bridge.op = async (request) => {
    if (request.op === "design.apply" && attempts++ < 2) return err("unavailable", "down");
    return realOp(request);
  };
  s.text.insert(3, "d");
  await until(() => bodyOf(jkb.table) === "abcd", "the retried edit");
  assert.equal(s.status.kind, "live");

  jkb.bridge.op = async (request) =>
    request.op === "design.apply" ? err("invalid", "the update does not apply") : realOp(request);
  s.text.insert(4, "e");
  await until(() => s.status.kind === "failed", "the refusal");
  assert.match(s.status.message, /does not apply/);
  await s.idle();
  s.dispose();
});

test("a feed problem is shown beside the status and cleared when the feed is back", async () => {
  const jkb = standInJkb("abc");
  const s = Session(jkb.bridge, "d", TOPIC, quick);
  await s.open();
  jkb.emit({ kind: "error", message: "cannot reach jkb serve" });
  assert.equal(s.feedProblem, "cannot reach jkb serve");
  assert.equal(s.status.kind, "live", "saving is unaffected");
  jkb.emit({ kind: "live" });
  assert.equal(s.feedProblem, undefined);
  s.dispose();
});

// ---- the margin ----------------------------------------------------------------------------------

test("a line's margin shows its least advanced state, and a run that only touches it is its neighbour's", async () => {
  const { lineState } = await load(path.join(src, "renderer", "src", "design", "editor.ts"));
  const { Decoration } = require("@codemirror/view");
  const mark = (state) => Decoration.mark({ state });
  // "aaaa\nbbbb\ncccc": lines at 0–4, 5–9, 10–14.
  const marks = Decoration.set([
    mark("APPROVED").range(0, 5),
    mark("PROPOSED").range(5, 7),
    mark("STAGED").range(7, 10),
    mark("IMPLEMENTED").range(10, 14),
  ]);
  assert.equal(lineState(marks, 0, 4), "APPROVED", "the run ending at the next line's start is not that line's");
  assert.equal(lineState(marks, 5, 9), "PROPOSED", "a line mixing states shows the least advanced");
  assert.equal(lineState(marks, 10, 14), "IMPLEMENTED");
  assert.equal(lineState(Decoration.none, 0, 4), undefined);
});

test("typing inside a drawn mark does not widen it: new words read PROPOSED until the next answer", async () => {
  const { mapStates } = await load(path.join(src, "renderer", "src", "design", "editor.ts"));
  const { Decoration } = require("@codemirror/view");
  const { ChangeSet } = require("@codemirror/state");
  const approved = Decoration.mark({ class: "cm-state cm-state-approved cm-state-span", state: "APPROVED" });
  const marks = Decoration.set([approved.range(0, 5)]);
  const runs = (set) => {
    const out = [];
    for (const it = set.iter(); it.value !== null; it.next()) out.push([it.from, it.to, it.value.spec.state]);
    return out;
  };
  // "hello" → "heXYZllo": the insert lands strictly inside the approved mark.
  assert.deepEqual(runs(mapStates(marks, ChangeSet.of({ from: 2, insert: "XYZ" }, 10))), [
    [0, 2, "APPROVED"],
    [2, 5, "PROPOSED"],
    [5, 8, "APPROVED"],
  ]);
  // A replacement inside it: the new words are PROPOSED, the rest keep their state.
  assert.deepEqual(runs(mapStates(marks, ChangeSet.of({ from: 1, to: 3, insert: "AB" }, 10))), [
    [0, 1, "APPROVED"],
    [1, 3, "PROPOSED"],
    [3, 5, "APPROVED"],
  ]);
  // A deletion only shrinks it.
  assert.deepEqual(runs(mapStates(marks, ChangeSet.of({ from: 1, to: 3 }, 10))), [[0, 3, "APPROVED"]]);
});

// ---- prose: a hard-wrapped paragraph reads as one ---------------------------------------------------

test("a hard-wrapped paragraph's newlines are drawn as spaces; blank lines, lists, headings, quotes and code still break", async () => {
  const { softBreaksOf } = await load(path.join(src, "renderer", "src", "design", "editor.ts"));
  const at = (doc) => softBreaksOf(doc).map((i) => doc.slice(Math.max(0, i - 4), i));
  // One paragraph over three source lines: two soft breaks, at its newlines.
  const para = "The first line\nwraps here\nand here.";
  assert.deepEqual(softBreaksOf(para), [14, 25]);
  assert.ok(softBreaksOf(para).every((i) => para[i] === "\n"), "only newlines are hidden");
  assert.deepEqual(softBreaksOf("One.\n\nTwo."), [], "a blank line is a paragraph break");
  assert.deepEqual(softBreaksOf("Intro:\n- one\n- two"), [], "a list item starts its own block");
  assert.deepEqual(softBreaksOf("Text\n# Heading\nMore"), [], "a heading breaks");
  assert.deepEqual(softBreaksOf("```\ncode\nmore code\n```"), [], "nothing in a fence");
  assert.deepEqual(softBreaksOf("    code\n    more"), [], "nothing in an indented code block");
  assert.deepEqual(softBreaksOf("| a | b |\n| - | - |\n| 1 | 2 |"), [], "a table row is no paragraph");
  assert.deepEqual(softBreaksOf("Hard  \nbreak"), [], "two trailing spaces keep their break");
  assert.deepEqual(softBreaksOf("Hard\\\nbreak"), [], "a trailing backslash keeps its break");
  // A list item's own wrapped paragraph reads as one, and the next item still breaks.
  assert.deepEqual(at("- one wraps\n  onto two\n- next"), ["raps"]);
});

test("the hidden newline is one cursor step, and the stored text is untouched", async () => {
  const { proseOf } = await load(path.join(src, "renderer", "src", "design", "editor.ts"));
  const doc = "A paragraph\nthat wraps.\n\nNext.";
  const p = proseOf(doc);
  assert.deepEqual(p.atomic, [[11, 12]], "the soft break is one atomic step");
  assert.equal(p.copied, doc, "a selection copies the stored text, newline and all");
  assert.deepEqual(proseOf("One.\n\nTwo.").atomic, [], "a paragraph break is not hidden");
});

test("an unfinished span is marked by a margin bar and a thin underline, never a band; finished text is not marked", () => {
  const css = fs.readFileSync(path.join(src, "renderer", "src", "styles", "design.css"), "utf8");
  for (const state of ["proposed", "approved", "staged"]) {
    const rule = new RegExp(`\\.cm-state-span\\.cm-state-${state}\\s*\\{([^}]*)\\}`).exec(css);
    assert.ok(rule !== null, state);
    assert.doesNotMatch(rule[1], /background/, `${state}: no band behind the text`);
    assert.match(rule[1], /text-decoration-color/, `${state}: underlined in its state's colour`);
  }
  assert.doesNotMatch(css, /\.cm-state-span\.cm-state-implemented/, "finished text has no underline colour");
  assert.doesNotMatch(css, /\.cm-state-bar-implemented/, "finished lines have no margin bar");
  assert.doesNotMatch(css, /\.tree-bar\b/, "the sidebar row's state bar is gone");
  assert.match(css, /\.cm-state-span \{[^}]*text-decoration-line: underline/);
});

test("the reading measure caps each prose line, in the body text's pixels, and never a code block's or a table's", () => {
  const css = fs.readFileSync(path.join(src, "renderer", "src", "styles", "design.css"), "utf8");
  const rule = (selector) => {
    const m = new RegExp(`(?:^|\\n)${selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}\\s*\\{([^}]*)\\}`).exec(css);
    assert.ok(m !== null, `${selector} has a rule`);
    return m[1];
  };
  // The cap is on each line, not the content box or the editor, so code and tables can run wider.
  assert.doesNotMatch(rule(".design-editor"), /max-width/, "the editor fills the space beside the margin");
  const content = rule(".design-editor .cm-content");
  assert.doesNotMatch(content, /max-width/, "the content box is not capped");
  assert.match(content, /--design-line-max: var\(--design-measure, 100ch\)/, "the measure is resolved at the content's font");
  assert.match(rule(".design-editor .cm-line"), /max-width: var\(--design-line-max\)/);
  assert.match(rule(".design-editor .cm-line.cm-md-codeblock,\n.design-editor .cm-line.cm-md-table"), /max-width: none/);
  // Registered as a length, so `ch` computes once at .cm-content and a heading inherits pixels.
  const prop = /@property --design-line-max \{([^}]*)\}/.exec(css);
  assert.ok(prop !== null, "--design-line-max is a registered property");
  assert.match(prop[1], /syntax: "<length-percentage>"/);
  assert.match(prop[1], /inherits: true/);
  assert.match(rule(".thread-margin[data-collapsed]"), /flex: 0 0 auto/, "a collapsed margin gives its width away");
});

test("the measure is Narrow, Wide or Full, Wide by default, and an unreadable stored one is the default", () => {
  assert.deepEqual([...MEASURES], ["narrow", "wide", "full"]);
  assert.equal(DEFAULT_MEASURE, "wide");
  assert.equal(MEASURE_KEY, "jkb.app.design.measure");
  assert.equal(measureLength("narrow"), "80ch");
  assert.equal(measureLength("wide"), "100ch");
  assert.equal(measureLength("full"), "100%");
  assert.equal(parseMeasure(null), "wide");
  assert.equal(parseMeasure(""), "wide");
  assert.equal(parseMeasure("huge"), "wide");
  assert.equal(parseMeasure(" narrow"), "wide");
  for (const m of MEASURES) assert.equal(parseMeasure(m), m);
});

test("the thread margin collapses only when no card is shown and no comment is being started", () => {
  assert.equal(marginCollapsed(0, false), true);
  assert.equal(marginCollapsed(0, true), false);
  assert.equal(marginCollapsed(1, false), false);
  assert.equal(marginCollapsed(2, true), false);
});

test("every line of a GFM table is marked as a table, and no prose or code line is", async () => {
  const { lineClassesOf } = await load(path.join(src, "renderer", "src", "design", "editor.ts"));
  const doc = ["# Title", "", "A paragraph of prose.", "", "| a | b |", "| - | - |", "| 1 | **2** |", "", "```", "code", "```", "", "After."].join("\n");
  const lines = lineClassesOf(doc);
  const table = new Set([4, 5, 6]);
  lines.forEach((classes, i) => {
    assert.equal(classes.includes("cm-md-table"), table.has(i), `line ${i + 1}: ${JSON.stringify(classes)}`);
  });
  assert.ok(lines[0].includes("cm-md-h1"), "the heading keeps its class");
  for (const i of [8, 9, 10]) assert.ok(lines[i].includes("cm-md-codeblock"), `line ${i + 1} is code`);
});

test("finished text keeps its state but not the underline class; every other state is underlined", async () => {
  const { MARKS, MARKED_STATES } = await load(path.join(src, "renderer", "src", "design", "editor.ts"));
  const done = MARKS.IMPLEMENTED.inSpan.spec;
  assert.equal(done.state, "IMPLEMENTED", "the run still carries its state, for the margin's least-advanced rule");
  assert.equal(done.attributes["data-state"], "IMPLEMENTED");
  assert.doesNotMatch(done.class, /\bcm-state-span\b/, "no underline on finished text");
  assert.match(done.class, /\bcm-state-implemented\b/);
  for (const s of MARKED_STATES) {
    assert.match(MARKS[s].inSpan.spec.class, /\bcm-state-span\b/, `${s} is underlined`);
    assert.equal(MARKS[s].inSpan.spec.state, s);
  }
});

test("the margin draws nothing for a line that is all finished, and a bar for every other state", async () => {
  const { lineMarkerFor, MARKED_STATES } = await load(path.join(src, "renderer", "src", "design", "editor.ts"));
  assert.equal(lineMarkerFor("IMPLEMENTED"), null, "no bar, and so no hover target");
  assert.equal(lineMarkerFor(undefined), null, "a line with no text");
  for (const s of MARKED_STATES) {
    const m = lineMarkerFor(s);
    assert.ok(m !== null, s);
    assert.equal(m.state, s);
  }
});

test("the legend lists the marked states, and finished is not one of them", async () => {
  const { MARKED_STATES } = await load(path.join(src, "renderer", "src", "design", "editor.ts"));
  assert.deepEqual([...MARKED_STATES], ["PROPOSED", "APPROVED", "STAGED"]);
  const tab = fs.readFileSync(path.join(src, "renderer", "src", "tabs", "DesignTab.tsx"), "utf8");
  const legend = /<ul className="state-legend"[^>]*>\s*\{([A-Z_]+)\.map/.exec(tab);
  assert.ok(legend !== null, "the legend is drawn from a list");
  assert.equal(legend[1], "MARKED_STATES", "from the list the editor marks by, so the two cannot drift apart");
});

test("prose is in the UI font through the editor's own theme, which outranks the base theme's monospace scroller", async () => {
  const { livePreview, proseTheme, PROSE_THEME_SPEC } = await load(path.join(src, "renderer", "src", "design", "editor.ts"));
  // CodeMirror's base theme sets `.cm-scroller { font-family: monospace }`; only an editor theme on the
  // scroller itself outranks it, so that is where the font must be.
  assert.equal(PROSE_THEME_SPEC[".cm-scroller"].fontFamily, "var(--font-ui)");
  assert.equal(PROSE_THEME_SPEC[".cm-scroller"].lineHeight, "1.65");
  assert.ok(Array.isArray(livePreview) && livePreview.includes(proseTheme), "livePreview carries the prose theme");
  // One source for the font: design.css no longer sets it on `.cm-editor`, where it never reached a line.
  const css = fs.readFileSync(path.join(src, "renderer", "src", "styles", "design.css"), "utf8");
  const editorRule = /\.design-editor \.cm-editor \{([^}]*)\}/.exec(css);
  assert.ok(editorRule !== null);
  assert.doesNotMatch(editorRule[1], /font-family|line-height/, "the theme owns the scroller's font and line height");
  // Code stays monospace.
  for (const cls of ["cm-md-code", "cm-md-codeblock"]) {
    assert.match(css, new RegExp(`\\.${cls} \\{[^}]*font-family: var\\(--font-mono\\)`), `${cls} is monospace`);
  }
});

// ---- Discuss -------------------------------------------------------------------------------------

const ROOTS = { container: "jkb-dev", containerRepos: "/home/vscode/repos", hostRepos: "/Users/me/repos", hostReposReal: "/Users/me/repos", hostHome: "/Users/me" };

test("Discuss runs Claude in the design's repo with the prompt as one argument, never as shell", () => {
  const prompt = { kind: "discuss", uid: "design:x", title: "Code Factory", version: "3.AQ", start: 0, end: 4, quote: "text", occurrence: null, spans: [], prompt: "it's $(rm -rf /) `x` \"q\"" };
  const uuid = "0f8fad5b-d9cb-469f-a165-70867728950e";
  const spec = discussSpec(prompt, "jkb", ROOTS, uuid);
  assert.deepEqual(spec, {
    target: "container",
    cwd: "/home/vscode/repos/jkb",
    // Recorded as one of the design's prompts (no subject: the design itself), then Claude.
    // The selection rides last, so the record can name the session by its start.
    argv: ["/bin/bash", "-lc", LAUNCH_SCRIPT, "claude", "design:x", uuid, "discuss", "", "Discuss · Code Factory", prompt.prompt, "text"],
    title: "Discuss · Code Factory",
    sessionUuid: uuid,
  });
  assert.ok(!LAUNCH_SCRIPT.includes(prompt.prompt));
  assert.equal(repoDir(ROOTS, ".."), "/home/vscode/repos", "a repo name that is not one directory stays at the root");
  assert.equal(repoDir(ROOTS, "a/b"), "/home/vscode/repos");
  assert.equal(discussSpec({ ...prompt, title: "t".repeat(400) }, "jkb", ROOTS, uuid).title.length, 200);
  assert.equal(discussSpec({ ...prompt, quote: "q".repeat(5000) }, "jkb", ROOTS, uuid).argv.at(-1).length, 200, "only the quote's start is carried");
  assert.equal(discussSpec({ ...prompt, quote: "  " }, "jkb", ROOTS, uuid).argv.length, 10, "no quote, no argument");
});

// ---- New design ----------------------------------------------------------------------------------

const node = (uid, title, children = []) => ({ design: { uid, title, namespace: "designs/x", seq: 1, topic: `design/${uid}` }, children });
const TREE = [
  { repo: "alpha", designs: [node("design:a", "A", [node("design:a1", "A1")])] },
  { repo: "jkb", designs: [node("design:j", "J")] },
];

test("a new design may go at a repo's top level or under any design, offered in the tree's order", () => {
  const targets = createTargets(TREE);
  assert.deepEqual(
    targets.map((t) => [t.key, t.repo, t.under, t.depth]),
    [
      ["repo:alpha", "alpha", undefined, 0],
      ["design:a", "alpha", "design:a", 1],
      ["design:a1", "alpha", "design:a1", 2],
      ["repo:jkb", "jkb", undefined, 0],
      ["design:j", "jkb", "design:j", 1],
    ],
  );
  assert.deepEqual(createTargets([]), []);
});

test("the place offered first is the open design's repo's top level, never under a design", () => {
  const targets = createTargets(TREE);
  // There is no un-nesting, so a parent is only ever the operator's own choice.
  assert.equal(defaultTarget(targets, "jkb").key, "repo:jkb");
  assert.equal(defaultTarget(targets, "alpha").under, undefined);
  assert.equal(defaultTarget(targets, undefined).key, "repo:alpha");
  assert.equal(defaultTarget(targets, "gone").key, "repo:alpha");
  assert.equal(defaultTarget([], "jkb"), undefined);
});

test("a design is created by one design.create, its parent in the same op, never a following move", async () => {
  const design = { uid: "design:new", title: "New", namespace: "designs/alpha", seq: 0, topic: "design/design.new", parent: "design:a" };
  const d = scriptedDaemon({ "design.create": async () => ok({ result: "design_created", design }) });
  assert.deepEqual(await createDesign(d.op, "  New  ", { repo: "alpha", under: "design:a" }), ok(design));
  assert.deepEqual(
    d.calls.map((c) => c.request),
    [{ op: "design.create", repo: "alpha", title: "New", under: "design:a" }],
  );
  // At the top level `under` is not sent: a daemon that predates it refuses unknown fields.
  await createDesign(d.op, "Top", { repo: "alpha", under: undefined });
  assert.deepEqual(d.calls[1].request, { op: "design.create", repo: "alpha", title: "Top" });
  // A blank title is refused here, before anything is written.
  const blank = await createDesign(d.op, "   ", { repo: "alpha", under: undefined });
  assert.equal(blank.ok, false);
  assert.equal(d.calls.length, 2);
  // The daemon's refusal (an unknown parent) is passed on as it is.
  const refusing = scriptedDaemon({ "design.create": async () => err("invalid", "no design design:gone") });
  assert.deepEqual(await createDesign(refusing.op, "X", { repo: "alpha", under: "design:gone" }), err("invalid", "no design design:gone"));
});

test("a created design is opened once the listing is read again, unless the operator opened another meanwhile", async () => {
  const made = ok({ uid: "design:new", title: "New", namespace: "designs/alpha", seq: 0, topic: "design/design.new" });
  const run = async (answer, moveDuring) => {
    const log = [];
    let current = "design:j";
    const out = await createAndOpen({
      create: async () => {
        log.push("create");
        if (moveDuring) current = "design:a";
        return answer;
      },
      reload: async () => log.push("reload"),
      current: () => current,
      open: (uid) => log.push(`open ${uid}`),
    });
    return { out, log };
  };
  assert.deepEqual(await run(made, false), { out: made, log: ["create", "reload", "open design:new"] });
  assert.deepEqual(await run(made, true), { out: made, log: ["create", "reload"] });
  const refused = err("invalid", "no");
  assert.deepEqual(await run(refused, false), { out: refused, log: ["create"] });
});

// ---- Retire and restore --------------------------------------------------------------------------

test("a retire takes every design nested under it, at any depth, and the confirm says so", () => {
  assert.equal(nestedCount(TREE, "design:a"), 1);
  assert.equal(nestedCount(TREE, "design:a1"), 0);
  assert.equal(nestedCount(TREE, "design:j"), 0);
  assert.equal(nestedCount(TREE, "design:gone"), 0);
  const deep = [{ repo: "x", designs: [node("design:p", "P", [node("design:c", "C", [node("design:g", "G")]), node("design:d", "D")])] }];
  assert.equal(nestedCount(deep, "design:p"), 3);
  const lone = retireConfirm({ title: "Lone", doc_target: null }, 0).join("\n");
  assert.match(lone, /Retire “Lone”\?/);
  const tree = retireConfirm({ title: "P" }, 3).join("\n");
  assert.match(tree, /the 3 designs nested under it/);
  assert.match(retireConfirm({ title: "P" }, 1).join("\n"), /the design nested under it/);
});

test("the retire confirm says what stays, how to take it back, and that a generated file is the operator's to remove", () => {
  const lines = retireConfirm({ title: "T", doc_target: "docs/t.md" }, 0).join("\n");
  for (const stays of ["Nothing is deleted", "spans and approvals", "milestones", "tasks", "threads", "prompts", "jkb design cat"]) {
    assert.ok(lines.includes(stays), `${stays}: ${lines}`);
  }
  assert.match(lines, /Retired fold/);
  assert.match(lines, /jkb undo/);
  assert.match(lines, /docs\/t\.md stays .* `git rm`/);
  assert.ok(!retireConfirm({ title: "T" }, 0).join("\n").includes("git rm"), "no file, no file to remove");
});

test("retire and restore are one op each, and a refusal is passed on verbatim", async () => {
  const design = { uid: "design:a", title: "A", namespace: "designs/alpha", seq: 1, topic: "design/design.a", retired: true };
  const d = scriptedDaemon({
    "design.retire": async () => ok({ result: "designs", designs: [design] }),
    "design.restore": async () => ok({ result: "designs", designs: [{ ...design, retired: false }] }),
  });
  assert.deepEqual(await retireDesign(d.op, "design:a"), ok([design]));
  assert.deepEqual(await restoreDesign(d.op, "design:a"), ok([{ ...design, retired: false }]));
  assert.deepEqual(
    d.calls.map((c) => c.request),
    [
      { op: "design.retire", uid: "design:a" },
      { op: "design.restore", uid: "design:a" },
    ],
  );
  const why = "design design:a has 1 task(s) under it that are not done or cancelled: task:x — finish or cancel them first";
  const refusing = scriptedDaemon({ "design.retire": async () => err("invalid", why) });
  assert.deepEqual(await retireDesign(refusing.op, "design:a"), err("invalid", why));
});

test("the retired designs are their own listing, and a daemon older than retiring has none", async () => {
  const design = { uid: "design:r", title: "R", namespace: "designs/alpha", seq: 1, topic: "design/design.r", retired: true };
  const d = scriptedDaemon({ "design.list": async () => ok({ result: "designs", designs: [design] }) });
  assert.deepEqual(await listRetired(d.op), ok([design]));
  assert.deepEqual(d.calls[0].request, { op: "design.list", retired: true });
  const old = scriptedDaemon({ "design.list": async () => err("bad_request", "unknown field `retired`") });
  assert.deepEqual(await listRetired(old.op), ok([]));
  const down = scriptedDaemon({ "design.list": async () => err("unavailable", "no daemon") });
  assert.equal((await listRetired(down.op)).ok, false);
});

test("each repo's Retired fold nests designs retired together, offering Restore only at a tree's top", () => {
  const d = (uid, repo, parent) => ({ uid, title: uid, namespace: `designs/${repo}`, seq: 1, topic: `design/${uid}`, parent, retired: true });
  const byRepo = retiredByRepo([d("design:p", "alpha", null), d("design:c", "alpha", "design:p"), d("design:orphan", "alpha", "design:live"), d("design:z", "zeta", null)]);
  // A child retired with its parent sits under it; one whose parent is live is a top of its own.
  assert.deepEqual(
    byRepo.get("alpha").map((n) => [n.design.uid, n.children.map((c) => c.design.uid)]),
    [
      ["design:orphan", []],
      ["design:p", ["design:c"]],
    ],
  );
  // A repo with only retired designs is still listed, so its fold can be reached.
  assert.deepEqual(sidebarRepos(TREE, byRepo), ["alpha", "jkb", "zeta"]);
  assert.deepEqual(sidebarRepos([], new Map()), []);
});

test("a retire or restore reads both listings again only when it was done", async () => {
  const run = async (answer) => {
    const log = [];
    const out = await changeAndReload({
      change: async () => {
        log.push("change");
        return answer;
      },
      reload: async () => log.push("reload"),
    });
    return { out, log };
  };
  assert.deepEqual(await run(ok([])), { out: ok([]), log: ["change", "reload"] });
  assert.deepEqual(await run(err("forbidden", "only the operator")), { out: err("forbidden", "only the operator"), log: ["change"] });
});

test("the sidebar's width stays between 180px and half the window, and an unreadable one is the default", () => {
  assert.equal(SIDEBAR_WIDTH.default, 260);
  assert.equal(clampSidebarWidth(100, 1000), 180);
  assert.equal(clampSidebarWidth(400.4, 1000), 400);
  assert.equal(clampSidebarWidth(700, 1000), 500);
  assert.equal(clampSidebarWidth(Number.NaN, 1000), 260);
  // A window too narrow for half of it to reach the minimum still gets the minimum.
  assert.equal(clampSidebarWidth(260, 300), 180);
  assert.equal(parseSidebarWidth(null), 260);
  assert.equal(parseSidebarWidth(""), 260);
  assert.equal(parseSidebarWidth("wide"), 260);
  assert.equal(parseSidebarWidth("320"), 320);
});

// Approve (approve.ts): every way it ends puts exactly one notice on screen, success included — an
// Approve that showed nothing could not be told from one never clicked.
const approvedSpan = { uid: "span:new", reviewer: "operator", anchored: true, start: 4, end: 9, text: "world", state: "APPROVED", demoted: false, pieces: [], approved_by: "operator", approved_at: null, steps: [] };
const settledOn = (text, version = "7.1") => ({ settledVersion: async () => ({ ok: true, doc: { text, version } }) });
async function approveWith(over = {}) {
  // `session: undefined` is a case of its own, so it is not defaulted away.
  const session = "session" in over ? over.session : settledOn("hello world");
  const { op, idleTimeoutMs } = over;
  const notices = [];
  const asked = [];
  const busy = [];
  const out = await approveSelection({
    design: "design:d",
    session,
    from: 4,
    to: 9,
    shown: "hello world",
    op: op ?? (async (request) => {
      asked.push(request);
      return ok({ result: "design_span", span: approvedSpan });
    }),
    onNotice: (m) => notices.push(m),
    onBusy: (b) => busy.push(b),
    idleTimeoutMs,
  });
  return { out, notices, asked, busy };
}

test("an approval with no session yet says the design is still opening", async () => {
  const { out, notices, busy } = await approveWith({ session: undefined, op: async () => assert.fail("no op without a version") });
  assert.equal(out, undefined);
  assert.deepEqual(notices, ["The design is still opening — select the text again."]);
  assert.deepEqual(busy, [true, false]);
});

test("an approval whose settle rejects says so, instead of an unhandled rejection", async () => {
  const session = { settledVersion: async () => { throw new Error("Error invoking remote method 'jkb:op': boom"); } };
  const { out, notices, busy } = await approveWith({ session, op: async () => assert.fail("no op without a version") });
  assert.equal(out, undefined);
  assert.deepEqual(notices, ["Cannot approve: Error invoking remote method 'jkb:op': boom"]);
  assert.deepEqual(busy, [true, false]);
});

test("an approval waiting on edits that are never saved stops waiting and says so", async () => {
  assert.equal(IDLE_TIMEOUT_MS, 10_000);
  const session = { settledVersion: () => new Promise(() => undefined) };
  const { out, notices, busy } = await approveWith({ session, idleTimeoutMs: 5, op: async () => assert.fail("no op without a version") });
  assert.equal(out, undefined);
  assert.deepEqual(notices, ["Edits are still being saved — try again in a moment."]);
  assert.deepEqual(busy, [true, false]);
  // A settle that rejects after the wait was abandoned is swallowed, not left unhandled.
  let reject;
  const late = { settledVersion: () => new Promise((_, r) => { reject = r; }) };
  const second = await approveWith({ session: late, idleTimeoutMs: 5 });
  assert.deepEqual(second.notices, ["Edits are still being saved — try again in a moment."]);
  const unhandled = [];
  const listen = (reason) => unhandled.push(reason);
  process.on("unhandledRejection", listen);
  try {
    reject(new Error("late"));
    await tick();
    await tick();
  } finally {
    process.off("unhandledRejection", listen);
  }
  assert.deepEqual(unhandled, []);
});

test("an approval whose op rejects says so, and is no longer busy", async () => {
  const { out, notices, busy } = await approveWith({ op: async () => { throw new Error("main process died"); } });
  assert.equal(out, undefined);
  assert.deepEqual(notices, ["Cannot approve: main process died"]);
  assert.deepEqual(busy, [true, false]);
});

test("an approval jkb refuses says jkb's reason", async () => {
  const { out, notices, busy } = await approveWith({ op: async () => err("forbidden", "only the operator may approve") });
  assert.equal(out, undefined);
  assert.deepEqual(notices, ["only the operator may approve"]);
  assert.deepEqual(busy, [true, false]);
});

test("an approval over text that moved says to select it again", async () => {
  const { out, notices, busy } = await approveWith({ session: settledOn("hello there"), op: async () => assert.fail("no op on moved text") });
  assert.equal(out, undefined);
  assert.deepEqual(notices, ["The text changed while the approval was being sent — select it again."]);
  assert.deepEqual(busy, [true, false]);
  const moved = await approveWith({ session: { settledVersion: async () => ({ ok: false, why: { kind: "moved" } }) } });
  assert.deepEqual(moved.notices, ["The text changed while the approval was being sent — select it again."]);
  assert.deepEqual(moved.busy, [true, false]);
});

test("an approval is busy from the click: through the wait for the session to settle, until it ends", async () => {
  let settleNow;
  const session = { settledVersion: () => new Promise((resolve) => { settleNow = () => resolve({ ok: true, doc: { text: "hello world", version: "7.1" } }); }) };
  const busy = [];
  const notices = [];
  const out = approveSelection({
    design: "design:d",
    session,
    from: 4,
    to: 9,
    shown: "hello world",
    op: async () => ok({ result: "design_span", span: approvedSpan }),
    onNotice: (m) => notices.push(m),
    onBusy: (b) => busy.push(b),
  });
  await tick();
  assert.ok(settleNow, "the session is being waited on");
  assert.deepEqual(busy, [true], "busy before the session has settled");
  assert.deepEqual(notices, []);
  settleNow();
  assert.equal((await out).uid, "span:new");
  assert.deepEqual(busy, [true, false]);
  assert.deepEqual(notices, ["Approved 5 characters (span:new)."]);
});

// Actions in flight (approve.ts `inFlight`): one action ending releases only its own busy, so a
// comment that finishes mid-approval cannot re-enable Approve.
function heldApproval(f) {
  let settleNow;
  const session = { settledVersion: () => new Promise((resolve) => { settleNow = () => resolve({ ok: true, doc: { text: "hello world", version: "7.1" } }); }) };
  const out = approveSelection({
    design: "design:d",
    session,
    from: 4,
    to: 9,
    shown: "hello world",
    op: async () => ok({ result: "design_span", span: approvedSpan }),
    onNotice: () => undefined,
    onBusy: f.track(),
  });
  return { out, settle: () => settleNow() };
}

test("two overlapping actions: the first to end does not clear the other's busy", async () => {
  const seen = [];
  const f = inFlight((b) => seen.push(b));
  assert.equal(f.busy, false);
  const approval = heldApproval(f);
  await tick();
  assert.equal(f.busy, true, "busy from the approval's click");
  // A comment's `run`, start to end, while the approval waits on the session.
  const comment = f.track();
  comment(true);
  comment(false);
  assert.equal(f.busy, true, "the comment ending leaves the approval busy");
  assert.equal(approveBlocked(undefined, f.busy), APPROVE_BUSY);
  approval.settle();
  assert.equal((await approval.out).uid, "span:new");
  assert.equal(f.busy, false);
  assert.deepEqual(seen, [true, false], "told only when busy flips");
});

test("an in-flight handle holds once and releases once", () => {
  const seen = [];
  const f = inFlight((b) => seen.push(b));
  const a = f.track();
  const b = f.track();
  a(true);
  b(true);
  assert.deepEqual(seen, [true], "the second hold is 1→2: no change told");
  a(false);
  a(false);
  assert.equal(f.busy, true, "a doubled release does not take b's hold");
  assert.deepEqual(seen, [true]);
  b(false);
  assert.equal(f.busy, false);
  assert.deepEqual(seen, [true, false]);
  a(true);
  assert.equal(f.busy, false, "a handle used once does not hold again");
  const c = f.track();
  c(false);
  assert.equal(f.busy, false, "a release with no hold does nothing");
  c(true);
  c(true);
  assert.equal(f.busy, true);
  c(false);
  assert.equal(f.busy, false, "a doubled hold counts once");
  assert.deepEqual(seen, [true, false, true, false]);
});

test("a comment started before an approval and ending first keeps busy until the approval ends", async () => {
  const seen = [];
  const f = inFlight((b) => seen.push(b));
  const comment = f.track();
  comment(true);
  assert.equal(approveBlocked(undefined, f.busy), APPROVE_BUSY);
  const approval = heldApproval(f);
  await tick();
  assert.equal(approveBlocked(undefined, f.busy), APPROVE_BUSY);
  comment(false);
  assert.equal(f.busy, true);
  assert.equal(approveBlocked(undefined, f.busy), APPROVE_BUSY);
  approval.settle();
  await approval.out;
  assert.equal(f.busy, false);
  assert.equal(approveBlocked(undefined, f.busy), undefined);
  assert.deepEqual(seen, [true, false]);
});

test("Approve is blocked while busy, and for a caller known not to be the operator, saying why", () => {
  const operator = { label: "operator", roles: ["operator"], task: null };
  const designer = { label: "grant:3", roles: ["designer", "reviewer"], task: null };
  const roleless = { label: "grant:4", roles: [], task: null };
  assert.equal(approveBlocked(operator, false), undefined);
  // The role decides, not the label: a grant holding the operator role may approve.
  assert.equal(approveBlocked({ label: "grant:7", roles: ["reviewer", "operator"], task: null }, false), undefined);
  assert.equal(
    approveBlocked(designer, false),
    "Only the operator approves a selection. Code Factory is connected as grant:3 (designer, reviewer).",
  );
  assert.equal(
    approveBlocked(roleless, false),
    "Only the operator approves a selection. Code Factory is connected as grant:4 (no role).",
  );
  // An unknown caller (whoami pending, refused or failed) is offered Approve: the server decides.
  assert.equal(approveBlocked(undefined, false), undefined);
  for (const caller of [operator, designer, roleless, undefined]) {
    assert.equal(approveBlocked(caller, true), APPROVE_BUSY, "busy wins over every caller");
  }
  assert.equal(APPROVE_BUSY, "Wait: an action on this design is still being sent.");
});

test("a successful approval says what it approved, sent against the settled version", async () => {
  const { out, notices, asked, busy } = await approveWith();
  assert.equal(out.uid, "span:new");
  assert.deepEqual(asked, [{ op: "design.approve_selection", uid: "design:d", base: "7.1", start: 4, end: 9 }]);
  assert.deepEqual(notices, ["Approved 5 characters (span:new)."]);
  assert.deepEqual(busy, [true, false]);
});

test("a request that rejects is noticed with its verb; a refusal with its message", async () => {
  const notices = [];
  const doing = { during: "the reply was being sent", verb: "reply" };
  assert.equal(await settle(async () => { throw new Error("gone"); }, doing, (m) => notices.push(m)), undefined);
  assert.equal(await settle(async () => err("invalid", "no such thread"), doing, (m) => notices.push(m)), undefined);
  assert.equal(await settle(async () => ok(3), doing, (m) => notices.push(m)), 3);
  assert.deepEqual(notices, ["Cannot reply: gone", "no such thread"]);
});

// ---- Review changes -----------------------------------------------------------------------------

const CHANGE = { handle: "a1.7.3", span: "span:a1", word: "7.3", start: 3, end: 6, removed: "ops", added: "new" };
const changeItem = { key: CHANGE.handle, kind: "change", change: CHANGE, from: 3, to: 6, before: "It ", removed: "ops", added: "new", after: ".", staged: false };
const newItem = { key: "new:9", kind: "new", from: 9, to: 14, before: "", removed: "", added: "Fresh", after: "", staged: false };
const SETTLED = async () => ok({ result: "design_settled", settled: { already: false } });
const PUSHED = (threads = ["thread:t"]) => async () => ok({ result: "design_pushed", pushed: { already: false, threads } });

/** A review action against a stand-in jkb answering `answer`, recording what it was asked. */
async function reviewWith(act, extra = {}, answer = SETTLED) {
  const asked = [];
  const notices = [];
  const busy = [];
  const out = await act({
    design: "design:d",
    base: "7.1",
    op: async (request) => {
      asked.push(request);
      return answer(request);
    },
    onNotice: (m) => notices.push(m),
    onBusy: (b) => busy.push(b),
    ...extra,
  });
  return { out, asked, notices, busy };
}

test("Review changes approves a change by its handle, and new text by exactly its words, at the version read", async () => {
  const one = await reviewWith(approveChange, { item: changeItem });
  assert.equal(one.out, true);
  assert.deepEqual(one.asked, [{ op: "design.approve_changes", uid: "design:d", base: "7.1", change: "a1.7.3" }]);
  assert.deepEqual(one.notices, ["Approved the change."]);
  assert.deepEqual(one.busy, [true, false]);
  const fresh = await reviewWith(approveChange, { item: newItem }, async () => ok({ result: "design_span", span: { uid: "span:n", reviewer: "operator", anchored: true, start: 9, end: 14, state: "APPROVED", pieces: [] } }));
  assert.deepEqual(fresh.asked, [{ op: "design.approve_selection", uid: "design:d", base: "7.1", start: 9, end: 14 }]);
  assert.deepEqual(fresh.notices, ["Approved the new text."]);
});

test("Request changes leaves the text as written: one change by handle, new text by its range, with the note", async () => {
  const one = await reviewWith(requestChanges, { item: changeItem, note: "Why new?" }, PUSHED());
  assert.equal(one.out, true);
  assert.deepEqual(one.asked, [{ op: "design.request_changes", uid: "design:d", base: "7.1", change: "a1.7.3", note: "Why new?" }]);
  assert.match(one.notices[0], /the text is left as written/);
  const fresh = await reviewWith(requestChanges, { item: newItem, note: "" }, PUSHED());
  assert.deepEqual(fresh.asked, [{ op: "design.request_changes", uid: "design:d", base: "7.1", start: 9, end: 14 }]);
});

test("Request changes on all is one request naming no change, and says how many threads it started", async () => {
  const all = await reviewWith(requestChangesAll, { note: "Tighten." }, PUSHED(["thread:a", "thread:b"]));
  assert.deepEqual(all.asked, [{ op: "design.request_changes", uid: "design:d", base: "7.1", note: "Tighten." }]);
  assert.match(all.notices[0], /^Requested changes on 2 changes/);
  const none = await reviewWith(requestChangesAll, { note: "" }, async () => ok({ result: "design_pushed", pushed: { already: true } }));
  assert.match(none.notices[0], /^Nothing to ask about/);
});

test("Undo writes a change back by its handle or removes new text by its range, its note a thread", async () => {
  const one = await reviewWith(undoChange, { item: changeItem, note: "Keep ops." }, PUSHED());
  assert.deepEqual(one.asked, [{ op: "design.undo_change", uid: "design:d", base: "7.1", change: "a1.7.3", note: "Keep ops." }]);
  assert.deepEqual(one.notices, ["Undid the change: the text reads as it was approved. Your note is a comment thread beside it."]);
  const fresh = await reviewWith(undoChange, { item: newItem, note: " " }, PUSHED([]));
  assert.deepEqual(fresh.asked, [{ op: "design.undo_change", uid: "design:d", base: "7.1", start: 9, end: 14 }]);
  assert.deepEqual(fresh.notices, ["Removed the new text."]);
});

test("Approve all approves every change read, naming none, and says when nothing was left", async () => {
  const done = await reviewWith(approveAll);
  assert.deepEqual(done.asked, [{ op: "design.approve_changes", uid: "design:d", base: "7.1" }]);
  assert.deepEqual(done.notices, ["Approved every change you read."]);
  const already = await reviewWith(approveAll, {}, async () => ok({ result: "design_settled", settled: { already: true } }));
  assert.deepEqual(already.notices, ["Nothing to approve: every change you read is settled already."]);
});

test("a change settled already says so, and what went wrong after an approval is said with it", async () => {
  const settled = await reviewWith(approveChange, { item: changeItem }, async () => ok({ result: "design_settled", settled: { already: true } }));
  assert.match(settled.notices[0], /settled already, so nothing was written/);
  const warned = await reviewWith(approveChange, { item: changeItem }, async () =>
    ok({ result: "design_settled", settled: { already: false, warnings: ["The requests could not be ended."] } }),
  );
  assert.deepEqual(warned.notices, ["Approved the change. Its pending run requests could not all be closed; they are still listed under Requests."]);
  const undone = await reviewWith(undoChange, { item: changeItem, note: "" }, async () => ok({ result: "design_pushed", pushed: { already: true } }));
  assert.match(undone.notices[0], /settled already/);
});

test("a refused or failed review action says why once, is no longer busy, and reports it was not done", async () => {
  const refused = await reviewWith(approveChange, { item: changeItem }, async () => err("invalid", "the change differs now — re-read"));
  assert.equal(refused.out, false);
  assert.deepEqual(refused.notices, [`Could not approve the change. ${REFUSED.invalid}`]);
  assert.deepEqual(refused.busy, [true, false]);
  const failed = await reviewWith(undoChange, { item: changeItem, note: "" }, async () => {
    throw new Error("ipc gone");
  });
  assert.equal(failed.out, false);
  assert.deepEqual(failed.notices, [`Could not undo the change. ${FAILED}`]);
  assert.deepEqual(failed.busy, [true, false]);
  const odd = await reviewWith(requestChanges, { item: changeItem, note: "" }, async () => ok({ result: "design_settled", settled: { already: false } }));
  assert.equal(odd.out, false);
  assert.equal(odd.notices.length, 1);
});

test("a stale request on the screen says so plainly, naming no span, whatever jkb's message says", async () => {
  const STALE_FROM_JKB = async () => err("stale", 'the change "ops" → "new" at span:18f0abc 7.3 is not the change in the version you read');
  for (const [act, extra] of [
    [requestChanges, { item: changeItem, note: "Why?" }],
    [approveChange, { item: changeItem }],
    [undoChange, { item: changeItem, note: "" }],
    [requestChangesAll, { note: "" }],
    [approveAll, {}],
  ]) {
    const { out, notices, busy } = await reviewWith(act, extra, STALE_FROM_JKB);
    assert.equal(out, false);
    assert.equal(notices.length, 1);
    assert.doesNotMatch(notices[0], /span:/);
    assert.match(notices[0], /This change was edited after you opened the list/);
    assert.deepEqual(busy, [true, false]);
  }
});

const editedItem = { key: "edited:0", kind: "edited", span: "span:e1", from: 0, to: 5, before: "", removed: "", added: "alpha", after: "", staged: false };

test("a passage edited since approval is approved whole or asked about, and never rewound by an undo", async () => {
  const approved = await reviewWith(approveChange, { item: editedItem }, async () => ok({ result: "design_span", span: { uid: "span:e1", reviewer: "operator", anchored: true, start: 0, end: 5, state: "APPROVED", pieces: [] } }));
  assert.deepEqual(approved.asked, [{ op: "design.approve", span: "span:e1", base: "7.1" }]);
  assert.deepEqual(approved.notices, ["Approved the passage as it reads now."]);
  const undone = await reviewWith(undoChange, { item: editedItem, note: "Back." }, PUSHED());
  assert.deepEqual(undone.asked, []);
  assert.equal(undone.out, false);
  assert.equal(undone.notices.length, 1);
  const requested = await reviewWith(requestChanges, { item: editedItem, note: "" }, PUSHED());
  assert.deepEqual(requested.asked, [{ op: "design.request_changes", uid: "design:d", base: "7.1", start: 0, end: 5 }]);
  // Undo is offered on changes and new text only, and an edited row is labelled honestly.
  const screen = fs.readFileSync(path.join(src, "renderer", "src", "design", "ReviewChanges.tsx"), "utf8");
  assert.match(screen, /item\.kind !== "edited" && \(/);
  assert.doesNotMatch(screen, /undoEdited/);
  assert.match(screen, />\s*Edited since approval\s*</);
});

test("the screen never shows jkb's message text: each refusal kind is a fixed sentence", async () => {
  const leaky = (code) => async () => err(code, 'the change at span:18f0abc 7.3 crosses span span:18f0def — re-read');
  const fixed = new Set([...Object.values(REFUSED), FAILED]);
  for (const code of ["stale", "forbidden", "unauthorized", "invalid", "not_found", "busy", "internal", "something_new"]) {
    for (const [act, extra] of [
      [approveChange, { item: changeItem }],
      [approveChange, { item: newItem }],
      [approveChange, { item: editedItem }],
      [requestChanges, { item: changeItem, note: "" }],
      [requestChangesAll, { note: "" }],
      [undoChange, { item: newItem, note: "" }],
      [approveAll, {}],
    ]) {
      const { notices, out } = await reviewWith(act, extra, leaky(code));
      assert.equal(out, false);
      assert.equal(notices.length, 1, code);
      assert.doesNotMatch(notices[0], /span:|crosses|re-read/, `${code}: ${notices[0]}`);
      const sentence = notices[0].replace(/^Could not [^.]+\. /, "");
      assert.ok(fixed.has(sentence), `${code}: ${notices[0]}`);
    }
  }
  // A request that never reached jkb is said the same plain way.
  const thrown = await reviewWith(approveAll, {}, async () => {
    throw new Error("span:18f0abc is broken");
  });
  assert.deepEqual(thrown.notices, [`Could not approve the changes. ${FAILED}`]);
});

test("no review notice names a span, and no screen text offers to send a change back", async () => {
  const said = [];
  for (const [act, extra, answer] of [
    [approveChange, { item: changeItem }, SETTLED],
    [approveChange, { item: newItem }, async () => ok({ result: "design_span", span: { uid: "span:n", reviewer: "operator", anchored: true, start: 9, end: 14, state: "APPROVED", pieces: [] } })],
    [requestChanges, { item: changeItem, note: "" }, PUSHED()],
    [requestChangesAll, { note: "" }, PUSHED()],
    [undoChange, { item: newItem, note: "x" }, PUSHED()],
    [approveAll, {}, SETTLED],
  ]) {
    said.push(...(await reviewWith(act, extra, answer)).notices);
  }
  for (const n of said) assert.doesNotMatch(n, /span/i, n);
  const screen = fs.readFileSync(path.join(src, "renderer", "src", "design", "ReviewChanges.tsx"), "utf8");
  assert.doesNotMatch(screen, /send(?:s|ing)? (?:it |this change |the change )?back/i);
  assert.match(screen, />\s*Request changes on all\s*</);
  assert.doesNotMatch(screen, /Undo all/);
});

test("Approve too confirms a self-approved change by its handle, and nothing else", async () => {
  const done = await reviewWith(confirmSelfApproved, { handle: "a1.7.3" }, async () => ok({ result: "design_settled", settled: { already: false, confirmed: 1 } }));
  assert.equal(done.out, true);
  assert.deepEqual(done.asked, [{ op: "design.approve_changes", uid: "design:d", base: "7.1", change: "a1.7.3" }]);
  assert.deepEqual(done.notices, ["Approved the change too."]);
  const whole = await reviewWith(confirmSelfApproved, { handle: "a1" });
  assert.deepEqual(whole.asked, [{ op: "design.approve_changes", uid: "design:d", base: "7.1", change: "a1" }], "a passage approved whole is named by its span");
});

test("a jump to a task is shown when listed, waits while the plans are read, and is said missing once they are", () => {
  const tasks = [{ uid: "task:a" }, { uid: "task:b" }];
  assert.deepEqual(revealedTask(tasks, "task:b", true), { kind: "shown" });
  assert.deepEqual(revealedTask(tasks, "task:b", false), { kind: "shown" }, "listed already, even mid-read");
  assert.deepEqual(revealedTask([], "task:a", false), { kind: "wait" }, "the plans are still being read");
  assert.deepEqual(revealedTask(tasks, "task:z", true), { kind: "missing" });
  assert.equal(notListedNotice("task:z", "Shown"), "task:z is not in Shown's milestones, so it cannot be shown here.");
  // The Design tab's reveal uses it: a missing task is read again once, then raises the notice.
  const tab = fs.readFileSync(path.join(src, "renderer", "src", "tabs", "DesignTab.tsx"), "utf8");
  assert.match(tab, /revealedTask\(planTasks, reveal\.task, plansLoaded\)/);
  assert.match(tab, /if \(found\.kind === "wait"\) return;/, "a jump waits for the plans, never served against none");
  assert.match(tab, /void reloadPlans\(\);/, "read again once before it is said missing");
  assert.match(tab, /if \(found\.kind === "missing"\) onNotice\(notListedNotice\(reveal\.task, design\.title\)\);/);
});
