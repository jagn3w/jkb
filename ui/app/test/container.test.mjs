//! The Container tab's half in main (D53.8) without a window: finding the installed kit, refusing one
//! whose own `run.sh --kit-path` names somewhere else, reading `run.sh --status`, the spec each button
//! runs, and the headless runs main makes of it. Against a stand-in kit `run.sh` in a scratch home, run for real.
//
// The module is bundled with esbuild, as in terminal.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-container-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  // Named by its whole path: two modules may share a file name (the tab's containerRun.ts and the shared one).
  const outfile = path.join(work, `${path.relative(here, entry).replaceAll(path.sep, "_")}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const src = path.join(here, "..", "src");
const { ContainerKit, machineKit, plain } = await load(path.join(src, "main", "container.ts"));
const { parseSpec } = await load(path.join(src, "shared", "terminal.ts"));
// Every module is loaded before the first test: a load left between tests can finish after the
// tests before it have, when `after` has already removed the scratch directory it writes into.
const { ActionGate, runAction, withRunEvent, hasEnded } = await load(path.join(src, "renderer", "src", "tabs", "containerRun.ts"));
const runs = await load(path.join(src, "main", "containerRuns.ts"));
const shown = await load(path.join(src, "shared", "containerRun.ts"));

const STATUS = {
  schema: 1,
  docker: "reachable",
  name: "jkb-dev",
  image: "jkb-dev",
  kit: null,
  checkout: null,
  kit_changed: [],
  want_args_hash: "h",
  image_on_disk: { id: "sha256:a", created: null, built_at: "2026-10-08T10:00:00Z", source_commit: "abc", source_branch: "main" },
  container: null,
  drift: { args: null, image: null },
};

let n = 0;
/**
 * A scratch home with a stand-in kit whose run.sh answers `--kit-path` with `kitPath` (default: the
 * kit itself) and `--status` with `status` on stdout, `stderr` and `exit`. Every call is logged.
 */
function home({ kitPath, status = JSON.stringify(STATUS), stderr = "", exit = 0, kit = true } = {}) {
  const h = path.join(work, `home-${n++}`);
  const kitDir = path.join(h, ".local/share/jkb-container-kit/kit");
  fs.mkdirSync(path.join(kitDir, ".container"), { recursive: true });
  const log = path.join(h, "calls");
  if (kit) {
    const q = (s) => `'${s.replaceAll("'", "'\\''")}'`;
    fs.writeFileSync(
      path.join(kitDir, ".container", "run.sh"),
      `#!/bin/sh
printf '%s\\n' "$*" >> ${q(log)}
env > ${q(path.join(h, "env"))}
case "$1" in
  --kit-path) printf '%s\\n' ${q(kitPath ?? kitDir)} ;;
  --status) printf '%s' ${q(status)}; printf '%s' ${q(stderr)} >&2; exit ${exit} ;;
esac
`,
      { mode: 0o755 },
    );
  }
  return { h, kitDir, runSh: path.join(kitDir, ".container", "run.sh"), calls: () => (fs.existsSync(log) ? fs.readFileSync(log, "utf8").trim().split("\n") : []) };
}

test("with no kit installed, the tab is told how to install one, and nothing runs", async () => {
  const { h } = home({ kit: false });
  const r = await new ContainerKit(machineKit(h, process.env)).status();
  assert.equal(r.ok, false);
  assert.match(r.error, /No container kit at .*--install-kit/);
});

test("a kit whose run.sh names another kit is refused before its --status runs", async () => {
  const k = home({ kitPath: "/somewhere/else" });
  const kit = new ContainerKit(machineKit(k.h, process.env));
  const r = await kit.status();
  assert.equal(r.ok, false);
  assert.match(r.error, /says the kit is at \/somewhere\/else.*refusing/);
  assert.deepEqual(k.calls(), ["--kit-path"], "only --kit-path ran");
  const s = await kit.spec("build");
  assert.equal(s.ok, false, "nor does a button get a terminal for it");
});

test("run.sh --status is read into the tab's shape", async () => {
  const k = home();
  const r = await new ContainerKit(machineKit(k.h, process.env)).status();
  assert.equal(r.ok, true, r.ok ? "" : r.error);
  assert.equal(r.value.imageOnDisk.builtAt, "2026-10-08T10:00:00Z");
  assert.deepEqual(k.calls(), ["--kit-path", "--status"]);
});

test("a failed --status is reported by its last lines, without run.sh's colours", async () => {
  const k = home({ status: "", stderr: "\u001b[31merror:\u001b[0m no /x/container.json\n", exit: 1 });
  const r = await new ContainerKit(machineKit(k.h, process.env)).status();
  assert.equal(r.ok, false);
  assert.match(r.error, /--status failed \(exit 1\):\nerror: no \/x\/container\.json$/);
  assert.equal(plain("\u001b[1m==> a\u001b[0m "), "==> a");
});

test("output that is not a status is refused, not shown as one", async () => {
  const k = home({ status: "docker run --name jkb-dev" });
  const r = await new ContainerKit(machineKit(k.h, process.env)).status();
  assert.equal(r.ok, false);
  assert.match(r.error, /not JSON/);
});

test("a timeout is said as one", async () => {
  const kit = new ContainerKit({
    home: "/h",
    isFile: () => true,
    realpath: (p) => p,
    run: async (_file, args) => (args[0] === "--kit-path" ? { code: 0, stdout: "/h/.local/share/jkb-container-kit/kit\n", stderr: "" } : { code: null, stdout: "", stderr: "" }),
  });
  const r = await kit.status();
  assert.equal(r.ok, false);
  assert.match(r.error, /timed out after 60s/);
});

test("run.sh is started without Electron's variables", async () => {
  const k = home();
  await new ContainerKit(machineKit(k.h, { ...process.env, ELECTRON_RUN_AS_NODE: "1", JKB_CONTAINER_NAME: "other" })).status();
  const env = fs.readFileSync(path.join(k.h, "env"), "utf8");
  assert.doesNotMatch(env, /^ELECTRON_RUN_AS_NODE=/m);
  assert.match(env, /^JKB_CONTAINER_NAME=other$/m, "the container-name override run.sh reads still reaches it");
});

test("each button opens the kit's run.sh with its one flag, on the host, from the home", async () => {
  const k = home();
  const kit = new ContainerKit(machineKit(k.h, process.env));
  const flags = { build: "--build", verify: "--verify", "install-extensions": "--install-extensions", stop: "--stop", remove: "--rm" };
  for (const [action, flag] of Object.entries(flags)) {
    const r = await kit.spec(action);
    assert.equal(r.ok, true, r.ok ? "" : r.error);
    assert.deepEqual([r.value.target, r.value.cwd, r.value.argv], ["host", k.h, [k.runSh, flag]]);
    assert.equal(parseSpec(r.value).ok, true, "and it is a spec main's terminal host accepts");
  }
});

test("an action the tab does not offer is refused, flags and programs included", async () => {
  const k = home();
  const kit = new ContainerKit(machineKit(k.h, process.env));
  for (const bad of ["--build", "shell", "../run.sh", undefined, { action: "build" }]) {
    const r = await kit.spec(bad);
    assert.equal(r.ok, false, `${JSON.stringify(bad)} should be refused`);
    assert.match(r.error, /not a container action/);
  }
  assert.deepEqual(k.calls(), [], "nothing ran for any of them");
});

// ---- the headless runs (the integrated terminal design, "The drawer is gone: shells have their own
// tab, and Container actions run headless") ------------------------------------------------------

test("the Container tab runs each action headless through main, and opens no terminal", () => {
  // The tab is not rendered in these tests, so its calls are read: it asks main to run the action, and
  // never opens a terminal for it (a terminal's Restart once re-ran a Remove past the confirmation).
  const tab = fs.readFileSync(path.join(src, "renderer", "src", "tabs", "ContainerTab.tsx"), "utf8");
  assert.match(tab, /start: \(a\) => window\.jkb\.container\.run\(a\)/, "runAction starts the run in main");
  assert.doesNotMatch(tab, /\.open\(spec/, "no terminal is opened for an action");
  assert.match(tab, /runAction\(action, gate\.current,/, "and every action runs through runAction and the tab's one gate");
  assert.match(tab, /withRunEvent\(rows, event\)/, "its rows follow main's events");
});


const view = (over = {}) => ({ id: 7, action: "build", label: "Build", startedAt: 1000, endedAt: null, exitCode: null, signal: null, error: null, stopped: false, ...over });

/** Deps whose start answers only when `answer()` is called, so a second click lands mid-run. */
function deps({ confirm = true, ok = true } = {}) {
  const log = [];
  let answer;
  const pending = new Promise((resolve) => (answer = resolve));
  return {
    log,
    answer: () => answer(ok ? { ok: true, value: view() } : { ok: false, error: "no kit" }),
    d: {
      confirm: (m) => (log.push(`confirm ${m.split("?")[0]}`), confirm),
      beforeRun: async (a) => void log.push(`before ${a}`),
      start: (a) => (log.push(`start ${a}`), pending),
      notice: (m) => m !== undefined && log.push(`notice ${m}`),
    },
  };
}

test("a second click while an action is starting runs nothing: the gate is taken before the first await", async () => {
  const gate = new ActionGate();
  const t = deps();
  const first = runAction("build", gate, t.d);
  const second = await runAction("build", gate, t.d);
  assert.equal(second, undefined, "the double click is refused");
  assert.equal(await runAction("remove", gate, t.d), undefined, "as is any other action");
  t.answer();
  assert.deepEqual(await first, view());
  assert.deepEqual(t.log, ["before build", "start build"], "one record, one run");
  assert.equal(gate.busy, true, "held until the tab sees the run end");
  gate.release();
  assert.equal(gate.busy, false);
});

test("every path that starts nothing releases the gate, and a run that failed to start does too", async () => {
  const gate = new ActionGate();
  const declined = deps({ confirm: false });
  assert.equal(await runAction("remove", gate, declined.d), undefined);
  assert.deepEqual(declined.log, ["confirm Remove the container"], "declined: main is not asked");
  assert.equal(gate.busy, false);
  const refused = deps({ ok: false });
  const r = runAction("verify", gate, refused.d);
  refused.answer();
  assert.equal(await r, undefined);
  assert.deepEqual(refused.log, ["before verify", "start verify", "notice no kit"]);
  assert.equal(gate.busy, false);
  const failed = await runAction("verify", gate, { ...deps().d, start: async () => ({ ok: true, value: view({ endedAt: 1001, error: "docker not found" }) }) });
  assert.equal(failed.error, "docker not found", "its row is answered, to say why");
  assert.equal(gate.busy, false, "nothing runs, so nothing holds the gate");
});

test("the rows follow main's events: a new run on top, an end in place, output moves nothing", () => {
  let rows = [];
  rows = withRunEvent(rows, { kind: "run", run: view({ id: 1 }) });
  rows = withRunEvent(rows, { kind: "run", run: view({ id: 2, action: "verify", label: "Verify" }) });
  assert.deepEqual(rows.map((r) => r.id), [2, 1], "newest first");
  assert.equal(hasEnded(rows, 1), false);
  const before = rows;
  assert.equal(withRunEvent(rows, { kind: "output", id: 1, from: 0, data: "x" }), before, "output is not a row change");
  rows = withRunEvent(rows, { kind: "run", run: view({ id: 1, endedAt: 5000, exitCode: 0 }) });
  assert.deepEqual(rows.map((r) => r.id), [2, 1], "an end stays where it was");
  assert.equal(hasEnded(rows, 1), true, "and is what releases the tab's gate");
  assert.equal(hasEnded(rows, 99), false, "a run the rows do not hold has not ended");
});

test("a run's row says its exit and duration, in the alert colour when it failed", () => {
  assert.deepEqual(shown.runRow(view(), 46_000), { state: "running", text: "running · 45s" });
  assert.deepEqual(shown.runRow(view({ endedAt: 1000 + 185_000, exitCode: 0 }), 0), { state: "ok", text: "exit 0 · 3m 05s" });
  assert.deepEqual(shown.runRow(view({ endedAt: 1000 + 2_000, exitCode: 2 }), 0), { state: "failed", text: "exit 2 · 2s" });
  assert.deepEqual(shown.runRow(view({ endedAt: 1000 + 2_000, signal: 15 }), 0), { state: "failed", text: "ended by signal 15 · 2s" });
  assert.deepEqual(shown.runRow(view({ endedAt: 1000, error: "docker not found" }), 0), { state: "failed", text: "did not start: docker not found" });
  assert.equal(shown.duration(3_725_000), "1h 02m");
});

test("output followed after its snapshot is not added twice, and only its tail is kept", () => {
  let o = shown.appendOutput(shown.NO_OUTPUT, 0, "abc");
  o = shown.appendOutput(o, 3, "def");
  assert.deepEqual(o, { text: "abcdef", end: 6, truncated: false });
  assert.equal(shown.appendOutput(o, 0, "abc"), o, "a chunk the snapshot holds changes nothing");
  assert.deepEqual(shown.appendOutput(o, 4, "efgh"), { text: "abcdefgh", end: 8, truncated: false }, "an overlapping chunk adds only what is new");
  const big = shown.appendOutput(shown.NO_OUTPUT, 0, "x".repeat(shown.OUTPUT_MAX + 10));
  assert.equal(big.text.length, shown.OUTPUT_MAX);
  assert.equal(big.truncated, true);
  assert.equal(big.end, shown.OUTPUT_MAX + 10);
});

test("output is read as a terminal would leave it: no colour codes, a redrawn line at its last state", () => {
  assert.equal(shown.plainOutput("\x1b[1;32mok\x1b[0m\r\n"), "ok\n");
  assert.equal(shown.plainOutput("step 1/3\rstep 2/3\rstep 3/3\ndone"), "step 3/3\ndone");
  assert.equal(shown.plainOutput("\x1b]0;title\x07after"), "after");
});

/** A stand-in for `TerminalHost.runHeadless`: records each run, and lets the test drive it. */
function headless() {
  const started = [];
  return {
    started,
    runHeadless: (spec, run) => {
      started.push({ spec, run });
      run.onOpen({ id: started.length, stop: async () => undefined });
    },
  };
}

test("main runs a Container action headless, with its row, its output and its end told to every window", async () => {
  const h = headless();
  const events = [];
  let changing = 0;
  let t = 1000;
  const spec = { target: "host", cwd: "/h", argv: ["/k/run.sh", "--build"], title: "container: build" };
  const r = new runs.ContainerRuns({
    spec: async () => ({ ok: true, value: spec }),
    runHeadless: h.runHeadless,
    emit: (e) => events.push(e),
    changing: () => changing++,
    now: () => t,
  });
  const started = await r.start("build");
  assert.equal(started.ok, true);
  assert.deepEqual(started.value, view({ id: 1 }));
  assert.equal(h.started.length, 1);
  assert.deepEqual(h.started[0].spec, spec, "the kit's run.sh and the action's flag, from main's own spec");
  assert.equal(changing, 1, "the session sweep hears that the boot may change");
  assert.equal((await r.start("verify")).ok, false, "a second action while one runs is refused");
  h.started[0].run.onData("hello ");
  h.started[0].run.onData("world");
  assert.deepEqual(r.output(1), { ok: true, value: { text: "hello world", end: 11, truncated: false } });
  t = 4000;
  h.started[0].run.onExit({ exitCode: 0 });
  assert.deepEqual(r.list(), [view({ id: 1, endedAt: 4000, exitCode: 0 })]);
  assert.deepEqual(
    events.map((e) => (e.kind === "run" ? `run ${e.run.id} ${e.run.endedAt === null ? "running" : `exit ${e.run.exitCode}`}` : `output ${e.from} ${e.data}`)),
    ["run 1 running", "output 0 hello ", "output 6 world", "run 1 exit 0"],
  );
  assert.equal((await r.start("verify")).ok, true, "once it ended, the next action runs");
});

test("a run that cannot start is a row that says why; an unknown action or a missing kit asks nothing", async () => {
  const events = [];
  let asked = 0;
  const r = new runs.ContainerRuns({
    spec: async (a) => (a === "verify" ? { ok: false, error: "No container kit at /h/kit." } : { ok: true, value: { target: "host", cwd: "/h", argv: ["/k/run.sh", "--build"], title: "b" } }),
    runHeadless: (_spec, run) => {
      asked++;
      run.onFail("docker not found");
    },
    emit: (e) => events.push(e),
    changing: () => undefined,
    now: () => 9,
  });
  const failed = await r.start("build");
  assert.equal(failed.ok, true);
  assert.equal(failed.value.error, "docker not found");
  assert.equal(failed.value.endedAt, 9);
  assert.match((await r.start("verify")).error, /No container kit/);
  assert.match((await r.start("--rm")).error, /not a container action/);
  assert.equal(asked, 1, "only the action main could build ran");
  assert.deepEqual(r.output(99).ok, false, "a run not kept has no output");
});

test("Stop ends a running action: TERM then KILL, its row says stopped, and the next action may run once it exits", async () => {
  const stops = [];
  const started = [];
  const events = [];
  const r = new runs.ContainerRuns({
    spec: async () => ({ ok: true, value: { target: "host", cwd: "/h", argv: ["/k/run.sh", "--build"], title: "b" } }),
    runHeadless: (_spec, run) => {
      started.push(run);
      run.onOpen({ id: 1, stop: async (grace) => void stops.push(grace) });
    },
    emit: (e) => events.push(e),
    changing: () => undefined,
    now: () => 5000,
  });
  await r.start("build");
  assert.equal((await r.start("verify")).ok, false, "held while the hung build runs");
  const stopped = r.stop(1);
  assert.equal(stopped.ok, true);
  assert.equal(stopped.value.stopped, true);
  assert.deepEqual(stops, [runs.STOP_GRACE_MS], "its process group is stopped, with the grace before KILL");
  r.stop(1);
  assert.equal(stops.length, 1, "a second Stop sends nothing more");
  assert.deepEqual(shown.runRow(r.list()[0], 6000).text, "stopping · 1s");
  started[0].onExit({ exitCode: 143 });
  assert.equal(shown.runRow(r.list()[0], 0).text, "stopped · 0s");
  assert.equal(hasEnded(r.list(), 1), true, "the tab's gate is released by the end");
  assert.equal((await r.start("verify")).ok, true, "and main's");
  assert.equal(r.stop(1).ok, false, "an ended run cannot be stopped");
  assert.equal(r.stop(99).ok, false);
  const tab = fs.readFileSync(path.join(src, "renderer", "src", "tabs", "ContainerTab.tsx"), "utf8");
  assert.match(tab, /\{r\.endedAt === null && \([\s\S]*?onClick=\{\(\) => void window\.jkb\.container\.stop\(r\.id\)\}/, "a running row offers Stop");
});

test("main keeps only the newest runs", async () => {
  const h = headless();
  const r = new runs.ContainerRuns({
    spec: async () => ({ ok: true, value: { target: "host", cwd: "/h", argv: ["/k/run.sh", "--verify"], title: "v" } }),
    runHeadless: h.runHeadless,
    emit: () => undefined,
    changing: () => undefined,
  });
  for (let i = 0; i < runs.KEEP_RUNS + 3; i++) {
    await r.start("verify");
    h.started[h.started.length - 1].run.onExit({ exitCode: 0 });
  }
  assert.equal(r.list().length, runs.KEEP_RUNS);
  assert.equal(r.list()[0].id, runs.KEEP_RUNS + 3, "newest first");
});
