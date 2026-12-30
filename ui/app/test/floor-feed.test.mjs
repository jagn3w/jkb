//! The Work floor's fetcher in main (`floorFeed.ts`): one per window, sharing an ask between views,
//! sending the seq it last got, reading nothing while hidden, and backing off a busy daemon
//! 5 → 10 → 20 → 40 → 60 s with one busy event a spell — against a stand-in daemon and a hand-run
//! clock.
//
// Bundled with esbuild, as in appearance.test.mjs.

import assert from "node:assert/strict";
import { createRequire } from "node:module";
import * as path from "node:path";
import test from "node:test";

import * as esbuild from "esbuild";

import { bundleDir } from "./bundle-dir.mjs";

const here = import.meta.dirname;
const { dir: work, guard } = bundleDir("jkb-app-floor-feed-");
const require = createRequire(import.meta.url);

const load = guard(async (entry) => {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
});

const f = await load(path.join(here, "..", "src", "main", "floorFeed.ts"));

const floor = (seq) => ({ seq, now_ms: 1, repos: [] });

/** A clock whose timers run only when told, and a daemon answering from a script. */
function world(answers) {
  const timers = [];
  const asked = [];
  const events = [];
  const op = async (request) => {
    asked.push(request);
    const next = answers.shift() ?? { unchanged: request.since_seq ?? "s0" };
    if (next === "busy") return { ok: false, error: { code: "busy", message: "busy" } };
    return { ok: true, value: { result: "work_floor", floor: next } };
  };
  const feed = new f.FloorFeed(op, (owner, event) => events.push({ owner, ...event }), {
    setTimer: (fn, ms) => {
      const t = { fn, ms, live: true };
      timers.push(t);
      return t;
    },
    clearTimer: (t) => {
      t.live = false;
    },
  });
  /** Run the one live timer, and answer the delay it was set for. */
  const run = async () => {
    const live = timers.filter((t) => t.live);
    assert.equal(live.length, 1, `one live timer, not ${live.length}`);
    live[0].live = false;
    live[0].fn();
    await new Promise((r) => setImmediate(r));
    return live[0].ms;
  };
  const pending = () => timers.filter((t) => t.live).map((t) => t.ms);
  return { feed, asked, events, run, pending };
}

test("a window's two views of one ask share one read, and the next read sends the seq", async () => {
  const w = world([floor("s1")]);
  const k1 = w.feed.watch(7, { repos: ["repo-b", "repo-a"] });
  const k2 = w.feed.watch(7, { repos: ["repo-a", "repo-b"] });
  assert.equal(k1, k2);
  assert.equal(await w.run(), 0, "the first read is at once");
  assert.deepEqual(w.asked, [{ op: "work.floor", repos: ["repo-b", "repo-a"] }]);
  assert.deepEqual(w.events, [{ owner: 7, kind: "floor", key: k1, floor: floor("s1") }]);
  assert.deepEqual(w.pending(), [f.MIN_GAP_MS], "then every 5 s");
  await w.run();
  assert.equal(w.asked[1].since_seq, "s1");
  assert.equal(w.events.length, 1, "unchanged: nothing delivered");
});

test("a hidden window reads nothing, and is read at once when shown", async () => {
  const w = world([floor("s1")]);
  w.feed.watch(1, {});
  await w.run();
  w.feed.visible(1, false);
  assert.deepEqual(w.pending(), []);
  w.feed.visible(1, true);
  assert.deepEqual(w.pending(), [0]);
});

test("a busy daemon backs off 5, 10, 20, 40, 60 s with one busy event, and recovery is told", async () => {
  const w = world([floor("s1"), "busy", "busy", "busy", "busy", "busy", "busy"]);
  const key = w.feed.watch(1, {});
  await w.run();
  const waits = [];
  for (let i = 0; i < 6; i += 1) {
    await w.run();
    waits.push(w.pending()[0]);
  }
  assert.deepEqual(waits, [5_000, 10_000, 20_000, 40_000, 60_000, 60_000]);
  assert.deepEqual(
    w.events.filter((e) => e.kind === "busy"),
    [{ owner: 1, kind: "busy", key, retry_in_ms: 5_000 }],
  );
  await w.run();
  assert.equal(w.events.at(-1).kind, "floor", "answering again is told, though unchanged");
  assert.deepEqual(w.pending(), [f.MIN_GAP_MS]);
});

test("the last unwatch stops the reads; a malformed answer is an error, never a floor", async () => {
  const w = world([{ seq: "s1", now_ms: 1, repos: [{ repo: 3 }] }]);
  const key = w.feed.watch(1, {});
  await w.run();
  assert.equal(w.events[0].kind, "error");
  w.feed.unwatch(1, key);
  assert.deepEqual(w.pending(), []);
});

test("a window's ask is checked", () => {
  assert.deepEqual(f.floorAsk({ repos: ["repo-a"], session: "s" }), { repos: ["repo-a"], session: "s" });
  assert.throws(() => f.floorAsk({ since_seq: "x" }));
  assert.throws(() => f.floorAsk({ repos: "repo-a" }));
  assert.throws(() => f.floorAsk({ session: "" }));
});
