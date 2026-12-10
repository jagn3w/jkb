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
const { checkAgain, STILL_LIVE_NOTE } = await load(path.join(src, "renderer", "src", "sessions", "sweep.ts"));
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

test("at app start: once the container is up, one sweep, the same answer for every window", async () => {
  const h = headless(() => ({ output: `{"ended":["${S1}"]}\r\n` }));
  let asked = 0;
  const logs = [];
  const sweeper = new sw.SessionSweeper({
    roots: ROOTS,
    runHeadless: h.runHeadless,
    containerRunning: async () => {
      asked++;
      return true;
    },
    log: (m) => logs.push(m),
  });
  const [a, b] = await Promise.all([sweeper.atStart(), sweeper.atStart()]);
  assert.deepEqual(a, { ok: true, ended: [S1] });
  assert.equal(b, a);
  assert.equal(await sweeper.atStart(), a, "a window opened later gets the same answer");
  assert.equal(h.runs.length, 1, "the start's sweep runs once");
  assert.equal(asked, 1);
  assert.equal(h.runs[0].target, "container");
  assert.ok(logs.some((l) => l.includes(S1)), "what it ended is logged");

  // A container that is not running is answered as such, and nothing runs in it.
  const down = headless(() => assert.fail("ran with the container down"));
  const idle = new sw.SessionSweeper({ roots: ROOTS, runHeadless: down.runHeadless, containerRunning: async () => false, log: () => undefined });
  const answer = await idle.atStart();
  assert.equal(answer.ok, false);
  assert.match(answer.error, /not running/);
  assert.equal(down.runs.length, 0);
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
  const stillLive = (a) => !a.ok || a.value.holders.some((h) => h.session === S1 && h.endedAt === null);

  const before = rowOf(await loadHolders(op, true));
  assert.equal(ws.areaOf(before, undefined, NOW).kind, "elsewhere");
  assert.equal(ws.areaOf(before, undefined, NOW).resumable, false, "seen a minute ago: no Resume yet");

  const sweep = async () => {
    order.push("sweep");
    ended = true;
    return { ok: true, ended: [S1] };
  };
  const { reread, notice } = await checkAgain(sweep, () => loadHolders(op, true), stillLive);
  assert.deepEqual(order, ["session.list", "sweep", "session.list"], "the sweep, THEN the re-read");
  assert.equal(notice, undefined);
  assert.deepEqual(ws.areaOf(rowOf(reread), undefined, NOW), { kind: "ended" }, "Ended, with Resume here");

  // One the sweep could not judge stays Live elsewhere, and says why; a failed sweep says so.
  ended = false;
  const unjudged = await checkAgain(async () => ({ ok: true, ended: [] }), () => loadHolders(op, true), stillLive);
  assert.equal(unjudged.notice, STILL_LIVE_NOTE);
  assert.equal(ws.areaOf(rowOf(unjudged.reread), undefined, NOW).kind, "elsewhere");
  const broken = await checkAgain(async () => ({ ok: false, error: "the container is not running" }), () => loadHolders(op, true), stillLive);
  assert.equal(broken.notice, "Could not check: the container is not running");
  // A sweep that threw is a failure, and the registry is still re-read.
  order.length = 0;
  const threw = await checkAgain(async () => { throw new Error("ipc gone"); }, () => loadHolders(op, true), stillLive);
  assert.equal(threw.notice, "Could not check: ipc gone");
  assert.deepEqual(order, ["session.list"]);
});
