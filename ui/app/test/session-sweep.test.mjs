//! The container's session sweep, asked for by the app (the Sessions tab design, "A dead session is
//! proved ended, so Resume appears without waiting"): main runs `jkb notify sweep` headless in the
//! container at app start, once the container is up, and on *Check again*; the renderer re-reads
//! after it, and a session the sweep proved ended moves from Live elsewhere to Ended.
//
// Bundled with esbuild, as in shell.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-sweep-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const src = path.join(here, "..", "src");
const sw = await load(path.join(src, "main", "sessionSweep.ts"));
const { parseSpec } = await load(path.join(src, "shared", "terminal.ts"));
const { checkAgain, registryReread, STILL_LIVE_NOTE, ANOTHER_PROCESS_NOTE } = await load(path.join(src, "renderer", "src", "sessions", "sweep.ts"));
const { loadHolders } = await load(path.join(src, "renderer", "src", "sessions", "data.ts"));
const ws = await load(path.join(src, "renderer", "src", "sessions", "workspace.ts"));
const { joinSessions } = await load(path.join(here, "..", "..", "core", "src", "index.ts"));

const ROOTS = {
  container: "jkb-dev",
  containerRepos: "/home/vscode/repos",
  hostRepos: "/Users/me/repos",
  hostReposReal: "/Users/me/repos",
  hostHome: "/Users/me",
};
const S1 = "0b5c1d2e-3f40-4a5b-8c6d-7e8f9a0b1c2d";

/** A stand-in for `TerminalHost.runHeadless`: records each spec, and plays `script` for each run. */
function headless(script) {
  const runs = [];
  return {
    runs,
    runHeadless: (spec, run) => {
      runs.push(spec);
      const play = script(runs.length);
      if (play.fail !== undefined) {
        run.onFail(play.fail);
        return;
      }
      let stopped = false;
      run.onOpen({ id: runs.length, stop: async () => void (stopped = true) });
      if (play.hang) return;
      setTimeout(() => {
        if (stopped) return;
        run.onData(play.output ?? "");
        run.onExit({ exitCode: play.code ?? 0 });
      }, play.delayMs ?? 0);
    },
  };
}

test("the sweep runs the container's pinned jkb, headless, in the container, never on the host", () => {
  const spec = sw.sweepSpec(ROOTS);
  assert.equal(spec.target, "container");
  assert.equal(spec.cwd, ROOTS.containerRepos);
  assert.deepEqual(spec.argv.slice(0, 2), ["/bin/sh", "-c"]);
  assert.match(spec.argv[2], /exec "\$JKB_HOOK_BIN" --json notify sweep$/);
  assert.match(spec.argv[2], /JKB_HOOK_BIN is not set/, "no pinned binary: nothing runs, no PATH fallback");
  assert.equal(parseSpec(spec).ok, true, "a spec the terminal layer accepts");
});

test("the sweep's output is read from its JSON line, through a PTY's line ends and stderr", () => {
  assert.deepEqual(sw.parseSwept(`{"ended":["${S1}","b"]}\r\n`), [S1, "b"]);
  assert.deepEqual(sw.parseSwept(`jkb notify sweep: session.gone: Unavailable: down\r\n{"ended":[]}\r\n`), []);
  assert.equal(sw.parseSwept("error: unrecognized subcommand 'sweep'\r\n"), undefined, "an older pinned jkb");
  assert.equal(sw.parseSwept('{"ended":[1]}'), undefined);
});

const pause = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(cond, what, ms = 2000) {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) assert.fail(`timed out waiting for ${what}`);
    await pause(2);
  }
}

test("the app starts with the container down; it comes up; one sweep; every window re-reads, and the area is Ended", async () => {
  const NOW = 1_800_000_000_000;
  // The registry, live until the sweep proves its process gone.
  let ended = false;
  const op = async () => ({
    ok: true,
    value: {
      result: "claude_sessions",
      sessions: [
        {
          session: S1,
          pid: "42",
          instance: "jkb-dev#pid:[1]/pid:[1]",
          cwd: "/home/vscode/repos/jkb",
          seen_at: NOW - 60_000,
          ...(ended ? { ended_at: NOW, end_reason: "gone" } : {}),
        },
      ],
    },
  });
  const rowOf = (answer) => joinSessions(answer.value.holders, [], { prompts: [], ended: true }).find((r) => r.session === S1);
  let up = false;
  let asked = 0;
  const h = headless(() => {
    ended = true;
    return { output: `{"ended":["${S1}"]}\r\n` };
  });
  const swept = [];
  const areas = [];
  const sweeper = new sw.SessionSweeper({
    roots: ROOTS,
    runHeadless: h.runHeadless,
    containerRunning: async () => {
      asked++;
      return up;
    },
    // What every window does on the event: re-read, and draw the area from it.
    onSwept: (answer) => {
      swept.push(answer);
      void loadHolders(op, true).then((l) => areas.push(ws.areaOf(rowOf(l), undefined, NOW)));
    },
    log: () => undefined,
    pollMs: 5,
  });
  assert.equal(ws.areaOf(rowOf(await loadHolders(op, true)), undefined, NOW).kind, "elsewhere");

  sweeper.watch();
  await until(() => asked >= 3, "a few polls while it is down");
  assert.equal(h.runs.length, 0, "nothing runs in a container that is down");

  up = true;
  await until(() => areas.length === 1, "the re-read after the sweep");
  assert.equal(h.runs.length, 1);
  assert.equal(h.runs[0].target, "container");
  assert.deepEqual(swept, [{ ok: true, ended: [S1] }]);
  assert.deepEqual(areas, [{ kind: "ended" }], "Live elsewhere → Ended, with Resume here");

  // Up: the poll stops, and a window's own --status read of a running container sweeps nothing more.
  const polls = asked;
  await pause(30);
  assert.equal(asked, polls, "no polling while it is known to be up");
  sweeper.observe(true);
  await pause(10);
  assert.equal(h.runs.length, 1, "the same boot is swept once");
  sweeper.stop();
});

test("a container already up at app start is swept at once; a rebuild or restart from the app is swept again", async () => {
  let up = true;
  let t = 0;
  const h = headless(() => ({ output: '{"ended":[]}\r\n' }));
  const swept = [];
  const sweeper = new sw.SessionSweeper({
    roots: ROOTS,
    runHeadless: h.runHeadless,
    containerRunning: async () => up,
    onSwept: (a) => swept.push(a),
    log: () => undefined,
    pollMs: 5,
    settleMs: 100,
    now: () => t,
  });
  sweeper.watch();
  await until(() => swept.length === 1, "the start's sweep");

  // A Container action is handed out (a rebuild): the container goes down, then comes back.
  sweeper.changing();
  up = false;
  await pause(20);
  const before = h.runs.length;
  up = true;
  await until(() => h.runs.length > before, "a sweep of the boot that came back");
  // Past the settle time, the first running answer is swept once more, and the poll then stops.
  t = 1000;
  const settled = h.runs.length;
  await until(() => h.runs.length === settled + 1, "the sweep after the settle time");
  await pause(30);
  assert.equal(h.runs.length, settled + 1, "then up: no more sweeps");

  // Stopped (the app quits): nothing more is asked.
  sweeper.changing();
  sweeper.stop();
  const runs = h.runs.length;
  await pause(30);
  assert.equal(h.runs.length, runs);
});

test("Check again: a sweep now, one at a time; a failure says why; a hung one is stopped", async () => {
  let n = 0;
  const h = headless(() => (++n === 1 ? { output: '{"ended":[]}\r\n', delayMs: 20 } : { output: "jkb notify sweep: session.list: Unavailable\r\n", code: 1 }));
  const sweeper = new sw.SessionSweeper({ roots: ROOTS, runHeadless: h.runHeadless, containerRunning: async () => true, log: () => undefined });
  const [a, b] = await Promise.all([sweeper.sweep(), sweeper.sweep()]);
  assert.deepEqual(a, { ok: true, ended: [] });
  assert.equal(b, a, "a second ask while one runs joins it");
  assert.equal(h.runs.length, 1);
  const failed = await sweeper.sweep();
  assert.equal(h.runs.length, 2, "once done, the next ask runs a fresh sweep");
  assert.equal(failed.ok, false);
  assert.match(failed.error, /session\.list: Unavailable/);

  const notStarted = new sw.SessionSweeper({
    roots: ROOTS,
    runHeadless: headless(() => ({ fail: "docker not found" })).runHeadless,
    containerRunning: async () => true,
    log: () => undefined,
  });
  assert.deepEqual(await notStarted.sweep(), { ok: false, error: "the sweep did not start: docker not found" });

  const hung = new sw.SessionSweeper({
    roots: ROOTS,
    runHeadless: headless(() => ({ hang: true })).runHeadless,
    containerRunning: async () => true,
    log: () => undefined,
    timeoutMs: 10,
  });
  const late = await hung.sweep();
  assert.equal(late.ok, false);
  assert.match(late.error, /did not finish/);
});

test("Check again moves a session the sweep proved ended from Live elsewhere to Ended", async () => {
  const NOW = 1_800_000_000_000;
  // The registry as the daemon holds it: live, until the sweep ends its row.
  let ended = false;
  const order = [];
  const holder = () => ({
    session: S1,
    pid: "42",
    instance: "jkb-dev#pid:[1]/pid:[1]",
    cwd: "/home/vscode/repos/jkb",
    started_at: NOW - 60_000,
    start_source: "startup",
    seen_at: NOW - 60_000,
    ...(ended ? { ended_at: NOW, end_reason: "gone" } : {}),
  });
  const op = async (r) => {
    order.push(r.op);
    return { ok: true, value: { result: "claude_sessions", sessions: [holder()] } };
  };
  const rowOf = (answer) => joinSessions(answer.value.holders, [], { prompts: [], ended: true }).find((r) => r.session === S1);
  const stillLive = registryReread(S1);

  const before = rowOf(await loadHolders(op, true));
  assert.equal(ws.areaOf(before, undefined, NOW).kind, "elsewhere");
  assert.equal(ws.areaOf(before, undefined, NOW).resumable, false, "seen a minute ago: no Resume yet");

  const sweep = async () => {
    order.push("sweep");
    ended = true;
    return { ok: true, ended: [S1] };
  };
  const { reread, notice } = await checkAgain(S1, sweep, () => loadHolders(op, true), stillLive);
  assert.deepEqual(order, ["session.list", "sweep", "session.list"], "the sweep, THEN the re-read");
  assert.equal(notice, undefined);
  assert.deepEqual(ws.areaOf(rowOf(reread), undefined, NOW), { kind: "ended" }, "Ended, with Resume here");

  // One the sweep could not judge stays Live elsewhere, and says why; a failed sweep says so.
  ended = false;
  const unjudged = await checkAgain(S1, async () => ({ ok: true, ended: [] }), () => loadHolders(op, true), stillLive);
  assert.equal(unjudged.notice, STILL_LIVE_NOTE);
  assert.equal(ws.areaOf(rowOf(unjudged.reread), undefined, NOW).kind, "elsewhere");
  const broken = await checkAgain(S1, async () => ({ ok: false, error: "the container is not running" }), () => loadHolders(op, true), stillLive);
  assert.equal(broken.notice, "Could not check: the container is not running");
  // A sweep that threw is a failure, and the registry is still re-read.
  order.length = 0;
  const threw = await checkAgain(S1, async () => { throw new Error("ipc gone"); }, () => loadHolders(op, true), stillLive);
  assert.equal(threw.notice, "Could not check: ipc gone");
  assert.deepEqual(order, ["session.list"]);
});

test("Check again never calls a session still live when the session list could not be re-read", async () => {
  const unreadable = async () => ({ ok: false, error: { code: "unavailable", message: "jkb serve is not answering" } });
  const reread = () => loadHolders(unreadable, true);
  const stillLive = registryReread(S1);

  // The sweep ended it, but nobody could read that back: say so, and that a refresh will show it.
  const ended = await checkAgain(S1, async () => ({ ok: true, ended: [S1] }), reread, stillLive);
  assert.equal(ended.notice, "The sweep ended this session, but the session list could not be re-read: jkb serve is not answering. Refresh to see it ended.");
  // The sweep did not name it: the check ran, the read did not.
  for (const answer of [{ ok: true, ended: [] }, { ok: false, error: "x" }]) {
    const other = await checkAgain(S1, async () => answer, reread, stillLive);
    assert.equal(other.notice, "Checked, but the session list could not be re-read: jkb serve is not answering");
    assert.notEqual(other.notice, STILL_LIVE_NOTE);
  }

  // Read back live although the sweep ended one of its processes: another holds it.
  const live = async () => ({ ok: true, value: { result: "claude_sessions", sessions: [{ session: S1, pid: "7", instance: "i", cwd: "/w", seen_at: 1 }] } });
  const held = await checkAgain(S1, async () => ({ ok: true, ended: [S1] }), () => loadHolders(live, true), stillLive);
  assert.equal(held.notice, ANOTHER_PROCESS_NOTE);
});
