//! The app's sounds, without audio (the Code Factory design, "Sound"): every cue is short and quiet;
//! with the window not focused only the alerts play; each cue keeps its rate limit; sound off plays
//! nothing; the volume scales every gain. Then the ends of runs that sound: a landing that succeeded,
//! a run the operator ran that failed, each once. Played into a fake AudioContext: Xvfb has none.
//
// Bundled with esbuild, as in navigation.test.mjs.

import assert from "node:assert/strict";
import { createRequire } from "node:module";
import * as path from "node:path";
import test from "node:test";

import * as esbuild from "esbuild";

import { bundleDir } from "./bundle-dir.mjs";

const here = import.meta.dirname;
const { dir: work, guard } = bundleDir("jkb-app-sfx-");
const require = createRequire(import.meta.url);

const load = guard(async (entry) => {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
});

const sfx = await load(path.join(here, "..", "src", "renderer", "src", "sound", "sfx.ts"));
const CUES = ["jump", "landed", "failed", "needs-you"];

/** A fake AudioContext that records every node made and every gain value set. */
function fakeAudio() {
  const made = { oscillators: [], gains: [], filters: [], resumed: 0 };
  const param = () => {
    const p = { values: [], setValueAtTime: (v) => p.values.push(v), linearRampToValueAtTime: (v) => p.values.push(v), exponentialRampToValueAtTime: (v) => p.values.push(v) };
    return p;
  };
  const node = (extra) => ({ connect: () => undefined, ...extra });
  const ctx = {
    currentTime: 0,
    destination: node({}),
    resume: async () => {
      made.resumed++;
    },
    createOscillator: () => {
      const o = node({ type: "sine", frequency: param(), start: () => undefined, stop: () => undefined });
      made.oscillators.push(o);
      return o;
    },
    createGain: () => {
      const g = node({ gain: param() });
      made.gains.push(g);
      return g;
    },
    createBiquadFilter: () => {
      const f = node({ type: "lowpass", frequency: param() });
      made.filters.push(f);
      return f;
    },
  };
  return { ctx, made };
}

const state = (over = {}) => ({ sound: { on: true, volume: 1 }, focused: true, now: 100_000, last: new Map(), ...over });

test("every cue is 200 ms or shorter, with a gain of 0.08 or less", () => {
  for (const cue of CUES) {
    assert.ok(sfx.cueLength(cue) <= 200, `${cue}: ${sfx.cueLength(cue)} ms`);
    assert.ok(sfx.CUES[cue].gain <= 0.08, `${cue}: gain ${sfx.CUES[cue].gain}`);
    const { ctx, made } = fakeAudio();
    sfx.render(ctx, cue, 1);
    const peak = Math.max(...made.gains.flatMap((g) => g.gain.values));
    assert.ok(peak <= 0.08 && peak > 0, `${cue}: drawn at peak ${peak}`);
  }
});

test("shouldPlay: with the window not focused, jump and landed are refused and the alerts play", () => {
  const away = state({ focused: false });
  assert.equal(sfx.shouldPlay("jump", away), false);
  assert.equal(sfx.shouldPlay("landed", away), false);
  assert.equal(sfx.shouldPlay("failed", away), true);
  assert.equal(sfx.shouldPlay("needs-you", away), true);
  for (const cue of CUES) assert.equal(sfx.shouldPlay(cue, state()), true, `${cue}, focused`);
});

test("shouldPlay keeps each cue's rate: jump once per 2 s, the rest once per 10 s", () => {
  const at = (cue, last, now) => sfx.shouldPlay(cue, state({ now, last: new Map([[cue, last]]) }));
  assert.equal(at("jump", 0, 1_999), false);
  assert.equal(at("jump", 0, 2_000), true);
  for (const cue of ["landed", "failed", "needs-you"]) {
    assert.equal(at(cue, 0, 9_999), false, cue);
    assert.equal(at(cue, 0, 10_000), true, cue);
  }
  // One cue's last play does not hold up another.
  assert.equal(sfx.shouldPlay("failed", state({ now: 1, last: new Map([["jump", 0]]) })), true);
});

test("sound off, or at volume 0, plays nothing and makes no AudioContext", () => {
  for (const sound of [{ on: false, volume: 1 }, { on: true, volume: 0 }]) {
    let made = 0;
    const player = new sfx.Sfx(() => {
      made++;
      return fakeAudio().ctx;
    }, () => true);
    player.configure(sound);
    for (const cue of CUES) assert.equal(player.play(cue), false, `${cue} with ${JSON.stringify(sound)}`);
    assert.equal(made, 0, "no AudioContext");
  }
});

test("a player makes its AudioContext on the first cue, scales by the volume, and keeps the rates", () => {
  const fake = fakeAudio();
  let made = 0;
  let now = 50_000;
  let focused = true;
  const player = new sfx.Sfx(
    () => {
      made++;
      return fake.ctx;
    },
    () => focused,
    () => now,
  );
  player.configure({ on: true, volume: 0.5 });
  assert.equal(made, 0, "none before a cue");
  assert.equal(player.play("jump"), true);
  assert.equal(made, 1);
  const peak = Math.max(...fake.made.gains.flatMap((g) => g.gain.values));
  assert.equal(peak, sfx.CUES.jump.gain * 0.5, "the volume scales the gain");
  assert.equal(player.play("jump"), false, "again at once: held");
  now += 2_000;
  assert.equal(player.play("jump"), true);
  focused = false;
  now += 5_000;
  assert.equal(player.play("jump"), false, "unfocused: no jump");
  assert.equal(player.play("needs-you"), true, "unfocused: the alert");
  assert.equal(player.play("needs-you", true), true, "the dialog's sample skips the checks");
  assert.equal(made, 1, "one AudioContext for the window");
  player.configure({ on: true, volume: 9 });
  now += 20_000;
  focused = true;
  const before = fake.made.gains.length;
  player.play("landed");
  const loud = Math.max(...fake.made.gains.slice(before).flatMap((g) => g.gain.values));
  assert.equal(loud, sfx.CUES.landed.gain, "a volume over 1 is 1");
});

test("cuesForEnds: a landing that ended 0 is landed, a run that ended non-zero is failed, each once, and the first read says nothing", () => {
  const ended = [
    { id: "exec-1", state: "done", kind: "land", exit_status: 0 },
    { id: "exec-2", state: "done", kind: "run", exit_status: 1 },
    { id: "exec-3", state: "done", exit_status: 2 },
    { id: "exec-4", state: "done", kind: "run", exit_status: 0 },
    { id: "exec-5", state: "done", kind: "land", exit_status: 3 },
  ];
  assert.deepEqual(sfx.cuesForEnds(undefined, ended), [], "the first read: nothing just ended");
  assert.deepEqual(sfx.cuesForEnds(new Set(["exec-1", "exec-2", "exec-3", "exec-4", "exec-5"]), ended), ["landed", "failed"]);
  assert.deepEqual(sfx.cuesForEnds(new Set(["exec-4"]), ended), [], "a run that succeeded is quiet");
  assert.deepEqual(sfx.cuesForEnds(new Set(["exec-5"]), ended), [], "a landing that failed is not the operator's run");
  assert.deepEqual(sfx.cuesForEnds(new Set(["exec-9"]), ended), [], "only what was open at the last read");
  assert.deepEqual(sfx.cuesForEnds(new Set(["exec-2"]), [{ id: "exec-2", state: "running" }]), [], "no exit yet: nothing");
});

test("a run that ends between the running read and the all read sounds once, not again at the next read", () => {
  // Read 1: exec-7 runs. Read 2: the running list still has it, but `all` already shows its exit.
  const first = sfx.openAfter({ pending: [], running: [{ id: "exec-7" }], all: [{ id: "exec-7", state: "running" }] });
  assert.deepEqual([...first], ["exec-7"], "running, no exit yet: carried to the next read");
  const ended = [{ id: "exec-7", kind: "land", exit_status: 0, state: "finished" }];
  assert.deepEqual(sfx.cuesForEnds(first, ended), ["landed"], "it sounds at the read that sees it end");
  const second = sfx.openAfter({ pending: [], running: [{ id: "exec-7" }, { id: "exec-8" }], all: ended });
  assert.deepEqual([...second], ["exec-8"], "an id `all` shows ended is not carried, though `running` still lists it");
  assert.deepEqual(sfx.cuesForEnds(second, ended), [], "the next read is quiet");
});

/** The provider's step over one read (RequestsProvider's reload): the cues it plays, and what it carries. */
function step(was, read) {
  return { cues: sfx.cuesForEnds(was, read.all), open: sfx.openAfter(read) };
}

test("a run seen only pending that has ended by the next read sounds once", () => {
  // Read 1: exec-3 is waiting on the operator. Read 2: it ran and failed at once, so no read saw it running.
  const r1 = step(undefined, { pending: [{ id: "exec-3" }], running: [], all: [{ id: "exec-3", state: "pending" }] });
  assert.deepEqual(r1.cues, [], "the first read says nothing");
  assert.deepEqual([...r1.open], ["exec-3"], "a pending request is carried");
  const failedRow = { id: "exec-3", kind: "run", exit_status: 2, state: "finished" };
  const r2 = step(r1.open, { pending: [], running: [], all: [failedRow] });
  assert.deepEqual(r2.cues, ["failed"], "it sounds at the read that shows it ended");
  assert.deepEqual([...r2.open], [], "ended: not carried");
  const r3 = step(r2.open, { pending: [], running: [], all: [failedRow] });
  assert.deepEqual(r3.cues, [], "the next read is quiet");
});

test("a read overtaken and dropped does not lose a run's end", () => {
  // Read 1 sees exec-4 pending. Read A (pending -> running) is overtaken by read B (running -> ended),
  // so the provider drops A and B is judged against read 1.
  const r1 = step(new Set(), { pending: [{ id: "exec-4" }], running: [], all: [{ id: "exec-4", state: "pending" }] });
  const ended = [{ id: "exec-4", kind: "run", exit_status: 1, state: "finished" }];
  // B's running list was answered before the run ended, its `all` after.
  const b = step(r1.open, { pending: [], running: [{ id: "exec-4" }], all: ended });
  assert.deepEqual(b.cues, ["failed"], "it sounds although no kept read saw it running");
  assert.deepEqual([...b.open], [], "listed running but shown ended: not carried");
  assert.deepEqual(step(b.open, { pending: [], running: [], all: ended }).cues, [], "once per end");
});

test("a run only `all` saw open, its pending and running lists answered after it left them, sounds once", () => {
  // Read 1's pending and running lists came back after exec-6 had left them; its `all` came back
  // before the end, and shows it running with no exit. Read 2's `all` shows it exited 2.
  const r1 = step(new Set(), { pending: [], running: [], all: [{ id: "exec-6", kind: "run", state: "running" }] });
  assert.deepEqual([...r1.open], ["exec-6"], "an open row of `all` is carried");
  const failedRow = { id: "exec-6", kind: "run", exit_status: 2, state: "finished" };
  const r2 = step(r1.open, { pending: [], running: [], all: [failedRow] });
  assert.deepEqual(r2.cues, ["failed"], "it sounds at the read that shows it ended");
  assert.deepEqual([...r2.open], [], "ended: not carried");
  assert.deepEqual(step(r2.open, { pending: [], running: [], all: [failedRow] }).cues, [], "the next read is quiet");
});

test("a row `all` shows ended is never carried, whatever the other lists say", () => {
  for (const state of ["finished", "declined", "refused", "expired", "not_run"]) {
    const open = sfx.openAfter({ pending: [{ id: "exec-1" }], running: [{ id: "exec-1" }], all: [{ id: "exec-1", state }] });
    assert.deepEqual([...open], [], state);
  }
});

test("a request that leaves pending without running is quiet", () => {
  // Declined, refused and expired requests never ran: they have no exit status.
  const r1 = step(new Set(), { pending: [{ id: "exec-5" }], running: [], all: [{ id: "exec-5", state: "pending" }] });
  assert.deepEqual(step(r1.open, { pending: [], running: [], all: [{ id: "exec-5", kind: "run", state: "declined" }] }).cues, []);
});
