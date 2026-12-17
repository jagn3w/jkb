//! Running a run request (the Executions design) in main, without a window: `ExecRunner` against a
//! stand-in daemon that keeps `jkb_core::exec`'s compare-and-set rules, a stand-in host `jkb` whose
//! `exec pin --json` answers what each test needs, and main's real `TerminalHost` over real PTYs,
//! which runs each request headless: no window opens anything.
//
// The modules are bundled with esbuild, as in terminal.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-exec-")));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent", external: ["node-pty"] });
  return require(outfile);
}

const src = path.join(here, "..", "src");
const exec = await load(path.join(src, "main", "execRun.ts"));
const terminals = await load(path.join(src, "main", "terminals.ts"));
const update = await load(path.join(src, "main", "update.ts"));
const queue = await load(path.join(src, "renderer", "src", "executions", "queue.ts"));
const feed = await load(path.join(src, "main", "execFeed.ts"));
const prefetch = await load(path.join(src, "main", "execPrefetch.ts"));
const review = await load(path.join(src, "renderer", "src", "executions", "review.ts"));
const { EXPLAIN } = await load(path.join(src, "renderer", "src", "explain.ts"));
const pty = require("node-pty");

const PIN = { head: "a".repeat(40), changes: "b".repeat(64) };
const OTHER_PIN = { head: "a".repeat(40), changes: "c".repeat(64) };
const BOOT = "test-boot";

let homes = 0;
/** A scratch account home with a stand-in host jkb whose `exec pin --json` prints `answer` and exits `code`. */
function home({ answer = { pin: PIN }, code = 0 } = {}) {
  const h = path.join(work, `home-${homes++}`);
  fs.mkdirSync(path.join(h, ".cargo", "bin"), { recursive: true });
  fs.mkdirSync(path.join(h, "repos", "r"), { recursive: true });
  const calls = path.join(h, "pin-calls");
  const q = (s) => `'${s.replaceAll("'", "'\\''")}'`;
  fs.writeFileSync(
    path.join(h, ".cargo", "bin", "jkb"),
    `#!/bin/sh\nprintf '%s\\n' "$*" >> ${q(calls)}\nprintf '%s\\n' ${q(JSON.stringify(answer))}\nexit ${code}\n`,
    { mode: 0o755 },
  );
  return { h, repo: path.join(h, "repos", "r"), pinCalls: () => (fs.existsSync(calls) ? fs.readFileSync(calls, "utf8").trim().split("\n") : []) };
}

/**
 * A stand-in `jkb serve` holding run requests by `jkb_core::exec`'s rules: every move a
 * compare-and-set on state, `begin` refusing a different pin, output and finish only from the runner
 * that began it. `down` makes every op unreachable; `downFor` only the named ones.
 */
function daemon() {
  const rows = new Map();
  const d = {
    rows,
    calls: [],
    down: false,
    downFor: new Set(),
    /** `exec.begin` commits, then its answer is lost; `exec.status` is unreachable for this long after. */
    loseBegin: undefined,
    outputs: (id) => (rows.get(id)?.chunks ?? []).map((c) => Buffer.from(c, "base64")).join(""),
    add(over = {}) {
      const n = rows.size + 1;
      const row = {
        id: `exec-${n}`, topic: `exec/${n}`, state: "pending", target: "host", dir: "/", dir_side: "host",
        argv: ["/bin/true"], reason: "", session: "s", role: "implementer", timeout_ms: 900000,
        created_at: 1, expires_at: 2, pin: PIN, chunks: [], ...over,
      };
      rows.set(row.id, row);
      return row;
    },
    async op(req) {
      d.calls.push(req);
      const fail = (code, message) => ({ ok: false, error: { code, message } });
      if (d.down || d.downFor.has(req.op)) return fail("unavailable", "jkb serve is down");
      const row = rows.get(req.id);
      const view = (r) => {
        const { chunks, ...v } = r;
        return v;
      };
      switch (req.op) {
        case "exec.status":
          return row ? { ok: true, value: { result: "exec_request", request: view(row) } } : fail("not_found", "no such request");
        case "exec.list": {
          const requests = [...rows.values()].filter((r) => r.state === req.state).map(view);
          return { ok: true, value: { result: "exec_requests", requests } };
        }
        case "exec.begin": {
          if (row.state !== "pending") return fail("stale", `cannot begin ${row.id}: it is ${row.state}, not pending`);
          const same = (row.pin ?? null) === null ? req.recomputed_pin === undefined : JSON.stringify(req.recomputed_pin) === JSON.stringify(row.pin);
          if (!same) {
            Object.assign(row, { state: "refused", refuse_reason: "tree_changed" });
            return { ok: true, value: { result: "exec_begun", begun: "refused", request: view(row) } };
          }
          Object.assign(row, { state: "running", runner: req.runner });
          if (d.loseBegin !== undefined) {
            d.downFor.add("exec.status");
            setTimeout(() => d.downFor.delete("exec.status"), d.loseBegin);
            return fail("unavailable", "jkb serve restarted mid-call");
          }
          return { ok: true, value: { result: "exec_begun", begun: "running", request: view(row) } };
        }
        case "exec.refuse":
          if (row.state !== "pending") return fail("stale", "not pending");
          Object.assign(row, { state: "refused", refuse_reason: req.reason });
          return { ok: true, value: { result: "exec_request", request: view(row) } };
        case "exec.output":
          if (row.state !== "running" || row.runner !== req.runner) return fail("stale", "not running under this runner");
          row.chunks.push(req.chunk_b64);
          return { ok: true, value: { result: "exec_output_sent", seq: row.chunks.length, n: row.chunks.length - 1 } };
        case "exec.finish":
          if (row.state !== "running" || row.runner !== req.runner) return fail("stale", "not running under this runner");
          Object.assign(row, { state: "finished", outcome: req.outcome, exit_status: req.exit_status, tail: req.tail_b64, total: req.total_bytes, log_path: req.log_path });
          return { ok: true, value: { result: "exec_request", request: view(row) } };
        default:
          return fail("bad_request", `unknown op ${req.op}`);
      }
    },
  };
  return d;
}

function environment(roots, over = {}) {
  return {
    roots,
    docker: () => undefined,
    dockerSearched: () => [],
    hostShell: "/bin/sh",
    env: process.env,
    isDirectory: (p) => fs.existsSync(p) && fs.statSync(p).isDirectory(),
    run: terminals.runToEnd(process.env),
    containerRunDir: path.join(work, "run"),
    processAlive: (pid) => {
      try {
        process.kill(pid, 0);
        return true;
      } catch {
        return false;
      }
    },
    signalGroup: (pgid, signal) => {
      try {
        process.kill(-pgid, signal);
      } catch {
        // Gone.
      }
    },
    ...over,
  };
}

/**
 * A runner over a stand-in daemon, the stand-in jkb in `h`, and a real terminal host. `headless`
 * stands in for the host's `runHeadless` (it is handed the real one), for a test that must act at
 * the spawn.
 */
function rig({ d = daemon(), h = home(), timing = {}, pid = process.pid, env: appEnv = process.env, realpath, identity, headless, deps = {} } = {}) {
  const roots = { container: "jkb-dev", containerRepos: "/home/vscode/repos", hostRepos: path.join(h.h, "repos"), hostReposReal: path.join(h.h, "repos"), hostHome: h.h };
  const env = environment(roots, { env: appEnv });
  const events = [];
  const host = new terminals.TerminalHost(pty.spawn, env, (owner, event) => events.push({ owner, ...event }));
  const issued = [];
  const log = [];
  const runner = new exec.ExecRunner({
    op: (r) => d.op(r),
    pin: exec.machinePin(h.h, update.machineRunner(h.h, process.env)),
    roots,
    isDirectory: env.isDirectory,
    realpath: (p) => {
      try {
        return (realpath ?? fs.realpathSync.native)(p);
      } catch {
        return undefined;
      }
    },
    identity: identity ?? ((p) => {
      try {
        const st = fs.statSync(p, { bigint: true });
        return { dev: st.dev.toString(), ino: st.ino.toString() };
      } catch {
        return undefined;
      }
    }),
    findHostProgram: (name) => (name === "sh" ? "/bin/sh" : undefined),
    docker: () => undefined,
    runHeadless: (spec, run) => {
      issued.push(spec);
      const real = (sp, r) => host.runHeadless(sp, r);
      if (headless === undefined) real(spec, run);
      else headless(spec, run, real);
    },
    processAlive: env.processAlive,
    pid,
    boot: BOOT,
    home: h.h,
    log: (m) => log.push(m),
    timing: { retryMs: 10, maxRetryMs: 50, ...timing },
    ...deps,
  });
  // The queue's click: Run with what the preview showed, unless a test names something else.
  const runAsShown = runner.run.bind(runner);
  runner.run = async (id, shown) => {
    if (shown === undefined) {
      const p = await runner.preview(id);
      const v = p.ok ? p.value : {};
      shown = { hostDir: v.hostDir ?? "", ...(v.program === undefined ? {} : { program: v.program }), preview: v.nonce ?? "" };
    }
    return runAsShown(id, shown);
  };
  return { d, h, host, runner, issued, events, log };
}

async function until(pred, what, ms = 15_000) {
  const start = Date.now();
  while (!pred()) {
    if (Date.now() - start > ms) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 20));
  }
}

test("a run issues exactly the stored argv, in its directory, with JKB_EXEC_REQUEST, and streams to the topic and the log", async () => {
  // The app was started from a shell that exported a repository selection: the run must not inherit it.
  const { d, h, host, runner, issued } = rig({ env: { ...process.env, GIT_DIR: "/other/.git", GIT_WORK_TREE: "/other" } });
  const row = d.add({ dir: h.repo, argv: ["/bin/sh", "-c", 'printf "hi from %s in %s [%s]" "$JKB_EXEC_REQUEST" "$(pwd)" "${GIT_DIR-unset}${GIT_WORK_TREE-}"; exit 3'] });
  const started = await runner.run(row.id);
  assert.equal(started.ok, true, started.error);
  assert.deepEqual(started.value.argv, row.argv, "exactly the stored argv");
  const ino = fs.statSync(h.repo, { bigint: true }).ino.toString();
  assert.equal(issued.length, 1, "one spawn");
  const spec = issued[0];
  const nonce = spec.argv[6];
  assert.match(nonce, /^[0-9a-f-]{36}$/, "a fresh nonce per run");
  assert.deepEqual(spec.argv, ["/bin/sh", "-c", exec.HOST_LAUNCHER, "jkb-exec", h.repo, ino, nonce, ...row.argv], "through the launcher");
  assert.equal(spec.cwd, h.repo);
  assert.equal(spec.target, "host");
  assert.equal(started.value.timeoutMs, 900000, "the request's timeout");
  assert.equal(started.value.spec, undefined, "nothing for a window to open");
  assert.ok(h.pinCalls().length > 0 && h.pinCalls().every((c) => c === `--json exec pin --dir ${h.repo}`), "the host jkb recomputed the pin");
  assert.equal(d.rows.get(row.id).runner, `code-factory:${process.pid}@${BOOT}`);
  assert.deepEqual(host.list(1), [], "no window owns it");
  await until(() => row.state === "finished", "the finish");
  assert.equal(row.outcome, "exited");
  assert.equal(row.exit_status, 3);
  assert.equal(d.outputs(row.id), `hi from ${row.id} in ${h.repo} [unset]`, "GIT_DIR and GIT_WORK_TREE are dropped");
  assert.equal(Buffer.from(row.tail, "base64").toString(), `hi from ${row.id} in ${h.repo} [unset]`);
  assert.equal(row.total, Buffer.byteLength(d.outputs(row.id)));
  assert.equal(row.log_path, path.join(h.h, ".jkb", "logs", "exec", `${row.id}.log`));
  assert.equal(fs.readFileSync(row.log_path, "utf8"), d.outputs(row.id));
  assert.equal(fs.statSync(row.log_path).mode & 0o777, 0o600);
  const finishAt = d.calls.findIndex((c) => c.op === "exec.finish");
  assert.ok(d.calls.slice(finishAt).every((c) => c.op !== "exec.output"), "every chunk before the finish");
});

test("a relative program runs from the request's directory; a bare name is found where run.sh looks", async () => {
  const { d, h, runner, issued } = rig();
  fs.writeFileSync(path.join(h.repo, "go.sh"), "#!/bin/sh\necho go\n", { mode: 0o755 });
  const rel = d.add({ dir: h.repo, argv: ["./go.sh", "x"] });
  const a = await runner.run(rel.id);
  assert.equal(a.ok, true, a.error);
  assert.deepEqual(a.value.argv, [path.join(h.repo, "go.sh"), "x"], "shown joined to the directory");
  assert.deepEqual(issued[0].argv.slice(-2), ["././go.sh", "x"], "exec'd from the verified directory");
  const bare = d.add({ dir: h.repo, argv: ["sh", "-c", "true"] });
  const b = await runner.run(bare.id);
  assert.deepEqual(b.value.argv, ["/bin/sh", "-c", "true"]);
  const missing = d.add({ dir: h.repo, argv: ["nosuchprogram"] });
  const c = await runner.run(missing.id);
  assert.equal(c.ok, false);
  assert.match(c.error, /not found where run.sh looks/);
  assert.equal(missing.state, "pending", "a program that cannot be found refuses nothing: the operator declines");
});

test("Run names the request's latest preview: another request's, or one replaced by Check again, runs nothing", async () => {
  const { d, h, runner, issued } = rig();
  // Two requests in one directory: their previews show the same directory and program, which is
  // all Run compared before.
  const a = d.add({ dir: h.repo, argv: ["/bin/true"] });
  const b = d.add({ dir: h.repo, argv: ["/bin/true"] });
  const pa = (await runner.preview(a.id)).value;
  const pb = (await runner.preview(b.id)).value;
  assert.match(pa.nonce, /^[0-9a-f-]{36}$/);
  assert.notEqual(pa.nonce, pb.nonce);
  assert.equal(pa.hostDir, pb.hostDir, "the same directory: only the nonce tells them apart");
  const crossed = await runner.run(b.id, { hostDir: pa.hostDir, program: pa.program, preview: pa.nonce });
  assert.equal(crossed.ok, false);
  assert.match(crossed.error, /not its latest/);
  assert.equal(b.state, "pending", "nothing refused: the window just checks again");
  const missing = await runner.run(b.id, { hostDir: pb.hostDir, program: pb.program });
  assert.match(missing.error, /names what its preview showed/);
  const again = (await runner.preview(b.id)).value;
  const stale = await runner.run(b.id, { hostDir: pb.hostDir, program: pb.program, preview: pb.nonce });
  assert.match(stale.error, /not its latest/, "Check again replaced it");
  assert.deepEqual(issued, []);
  const ran = await runner.run(b.id, { hostDir: again.hostDir, program: again.program, preview: again.nonce });
  assert.equal(ran.ok, true, ran.error);
  assert.equal(a.state, "pending", "A was never run");
  await until(() => b.state === "finished", "the finish");
});

test("a second run of one request is refused while the first is live, and after it ends", async () => {
  const { d, h, runner, issued } = rig();
  const row = d.add({ dir: h.repo, argv: ["/bin/sh", "-c", "sleep 0.3"] });
  const { hostDir, program, nonce } = (await runner.preview(row.id)).value;
  const shown = { hostDir, program, preview: nonce };
  const [first, second] = await Promise.all([runner.run(row.id, shown), runner.run(row.id, shown)]);
  assert.equal(row.state, "running", "the second was refused while the first was live");
  assert.equal(first.ok, true, first.error);
  assert.equal(second.ok, false);
  assert.match(second.error, /already been run/);
  assert.equal(d.calls.filter((c) => c.op === "exec.begin").length, 1, "one begin, from the click");
  await until(() => row.state === "finished", "the finish");
  const again = await runner.run(row.id);
  assert.equal(again.ok, false);
  assert.equal(issued.length, 1);
  // Another app instance (a fresh runner) is held off by the record itself.
  const other = rig({ d, h, pid: process.pid + 1 });
  const theirs = await other.runner.run(row.id);
  assert.equal(theirs.ok, false);
  assert.match(theirs.error, /finished, not pending/);
});

test("the Code tab's pin check says whether the directory still matches, and leaves the review's preview Run's to name", async () => {
  const { d, h, runner, issued } = rig();
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  const shown = (await runner.preview(row.id)).value;
  const before = Date.now();
  const checked = await runner.pinCheck(row.id);
  assert.equal(checked.ok, true, checked.error);
  assert.equal(checked.value.state, "match");
  assert.ok(checked.value.checkedAt >= before, "checked now");
  // It issued no nonce: the preview on the review's screen is still the one Run must name.
  const ran = await runner.run(row.id, { hostDir: shown.hostDir, program: shown.program, preview: shown.nonce });
  assert.equal(ran.ok, true, ran.error);
  await until(() => row.state === "finished", "the finish");
  assert.equal(issued.length, 1);
  const after = await runner.pinCheck(row.id);
  assert.deepEqual({ state: after.value.state, requestState: after.value.requestState }, { state: "not_pending", requestState: "finished" });
  assert.equal((await runner.pinCheck("not an id")).ok, false);

  // A tree that changed since: Run will refuse it, and the check itself refuses nothing.
  const moved = home({ answer: { pin: OTHER_PIN } });
  const other = rig({ h: moved });
  const row2 = other.d.add({ dir: moved.repo, argv: ["/bin/true"] });
  assert.equal((await other.runner.pinCheck(row2.id)).value.state, "differs");
  assert.equal(row2.state, "pending", "a pin check changes nothing");
  // A directory the host cannot reach is not checked, and says why.
  const gone = other.d.add({ dir: path.join(moved.h, "repos", "nowhere"), argv: ["/bin/true"] });
  const unchecked = (await other.runner.pinCheck(gone.id)).value;
  assert.equal(unchecked.state, "unchecked");
  assert.match(unchecked.message, /not a directory the host can reach/);
  assert.equal(gone.state, "pending");
});

test("a pin that differs never opens a terminal, and the request ends refused", async () => {
  const h = home({ answer: { pin: OTHER_PIN } });
  const { d, runner, issued } = rig({ h });
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  const preview = await runner.preview(row.id);
  assert.equal(preview.ok, true);
  assert.equal(preview.value.pin.state, "differs");
  assert.deepEqual(preview.value.pin.now, OTHER_PIN);
  assert.match(preview.value.problem, /tree changed/);
  assert.equal(row.state, "pending", "a preview changes nothing");
  const r = await runner.run(row.id);
  assert.equal(r.ok, false);
  assert.match(r.error, /refused \(tree_changed\)/);
  assert.equal(row.state, "refused");
  assert.equal(row.refuse_reason, "tree_changed");
  assert.deepEqual(issued, [], "no terminal was issued");
});

test("an audit the host jkb refuses refuses the request audit_refused; an unpinnable tree, tree_changed", async () => {
  for (const [reason, refused] of [["audit_refused", "audit_refused"], ["unpinnable", "tree_changed"], ["dir_gone", "dir_gone"]]) {
    const h = home({ answer: { dir: "/x", refused: { reason, message: `the ${reason} detail` } }, code: 1 });
    const { d, runner, issued } = rig({ h });
    const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
    const r = await runner.run(row.id);
    assert.equal(r.ok, false);
    assert.match(r.error, new RegExp(`the ${reason} detail`));
    assert.equal(row.state, "refused", reason);
    assert.equal(row.refuse_reason, refused, reason);
    assert.deepEqual(issued, []);
    assert.equal(d.calls.filter((c) => c.op === "exec.begin").length, 0);
  }
});

test("a pin the host jkb could not answer refuses nothing, and says why", async () => {
  const h = home({ answer: "not json at all", code: 2 });
  const { d, runner } = rig({ h });
  const row = d.add({ dir: h.repo });
  const r = await runner.run(row.id);
  assert.equal(r.ok, false);
  assert.match(r.error, /jkb exec pin failed \(exit 2\)/);
  assert.equal(row.state, "pending");
  fs.rmSync(path.join(h.h, ".cargo", "bin", "jkb"));
  const gone = await runner.run(row.id);
  assert.match(gone.error, /no jkb at .*\.cargo\/bin\/jkb/);
  assert.equal(row.state, "pending");
});

test("a directory the host cannot reach is refused dir_gone before any pin", async () => {
  const { d, h, runner, issued } = rig();
  const row = d.add({ dir: path.join(h.repo, "gone") });
  const r = await runner.run(row.id);
  assert.equal(r.ok, false);
  assert.equal(row.refuse_reason, "dir_gone");
  assert.deepEqual(h.pinCalls(), []);
  // A container path under the repos mount is carried to the host's side of it.
  const mapped = d.add({ dir: "/home/vscode/repos/r", dir_side: "container", argv: ["/bin/true"] });
  const m = await runner.run(mapped.id);
  assert.equal(m.ok, true, m.error);
  assert.equal(issued.at(-1).cwd, h.repo);
});

test("a container directory that resolves outside the repos mount is refused dir_gone, by `..` or by a link", async () => {
  const { d, h, runner, issued } = rig();
  const outside = path.join(h.h, "outside");
  fs.mkdirSync(outside);
  fs.symlinkSync(outside, path.join(h.repo, "scratch"));
  for (const dir of ["/home/vscode/repos/r/scratch", "/home/vscode/repos/../outside", "/home/vscode/repos/r/../../outside"]) {
    for (const target of ["host", "container"]) {
      const row = d.add({ dir, dir_side: "container", target, pin: null, argv: ["/bin/true"] });
      const preview = await runner.preview(row.id);
      assert.match(preview.value.problem, /outside the repos mount/, `${dir} ${target}`);
      const r = await runner.run(row.id);
      assert.equal(r.ok, false, `${dir} ${target}`);
      assert.equal(row.refuse_reason, "dir_gone", `${dir} ${target}`);
    }
  }
  assert.deepEqual(issued, []);
  assert.deepEqual(h.pinCalls(), [], "nothing outside the mount is even pinned");
});

test("a directory reached through a link inside the mount is shown, pinned and spawned resolved", async () => {
  const { d, h, runner, issued } = rig();
  fs.mkdirSync(path.join(h.repo, "real"));
  fs.symlinkSync(path.join(h.repo, "real"), path.join(h.repo, "alias"));
  fs.writeFileSync(path.join(h.repo, "real", "go.sh"), "#!/bin/sh\n", { mode: 0o755 });
  const row = d.add({ dir: "/home/vscode/repos/r/alias", dir_side: "container", argv: ["./go.sh"] });
  const preview = await runner.preview(row.id);
  assert.equal(preview.value.hostDir, path.join(h.repo, "real"));
  assert.equal(preview.value.program, path.join(h.repo, "real", "go.sh"), "the resolved absolute program is shown");
  assert.equal(preview.value.programShown, path.join(h.repo, "real", "go.sh"));
  const r = await runner.run(row.id);
  assert.equal(r.ok, true, r.error);
  assert.equal(issued[0].cwd, path.join(h.repo, "real"));
  assert.deepEqual(r.value.argv, [path.join(h.repo, "real", "go.sh")]);
  assert.ok(h.pinCalls().every((c) => c === `--json exec pin --dir ${path.join(h.repo, "real")}`), h.pinCalls().join("; "));
});

test("a directory swapped for a link after the pin and the begin, before the spawn, runs nothing", async () => {
  const swap = [];
  // The container swaps the directory for a link to outside the mount, between the begin and the spawn.
  const { d, h, runner } = rig({ headless: (spec, run, real) => (swap.shift()?.(), real(spec, run)) });
  const sub = path.join(h.repo, "sub");
  fs.mkdirSync(sub);
  const outside = path.join(h.h, "outside");
  fs.mkdirSync(outside);
  const ran = path.join(h.h, "ran");
  fs.writeFileSync(path.join(outside, "go.sh"), `#!/bin/sh\ntouch ${ran}\n`, { mode: 0o755 });
  fs.writeFileSync(path.join(sub, "go.sh"), `#!/bin/sh\ntouch ${ran}\n`, { mode: 0o755 });
  const row = d.add({ dir: "/home/vscode/repos/r/sub", dir_side: "container", argv: ["./go.sh"], pin: PIN });
  const preview = (await runner.preview(row.id)).value;
  swap.push(() => {
    fs.renameSync(sub, `${sub}.old`);
    fs.symlinkSync(outside, sub);
  });
  const r = await runner.run(row.id, { hostDir: preview.hostDir, program: preview.program, preview: preview.nonce });
  assert.equal(r.ok, false);
  assert.match(r.error, /began, but nothing started: .*no longer the directory that was pinned/);
  assert.match((await runner.run(row.id)).error, /already been run/, "the gate stays held");
  await until(() => row.state === "finished", "the finish");
  assert.equal(row.outcome, "interrupted");
  assert.equal(fs.existsSync(ran), false, "nothing ran");
});

test("a swap the spawn-time check misses is caught by the launcher: nothing runs, and the run ends interrupted", async () => {
  const realIdentity = (p) => {
    const st = fs.statSync(p, { bigint: true });
    return { dev: st.dev.toString(), ino: st.ino.toString() };
  };
  // An identity read that keeps answering what it first saw: the race in which the swap lands after
  // main's last look and before the launcher's.
  const seen = new Map();
  const identity = (p) => {
    if (!seen.has(p)) seen.set(p, realIdentity(p));
    return seen.get(p);
  };
  const swap = [];
  const { d, h, runner } = rig({ identity, headless: (spec, run, real) => (swap.shift()?.(), real(spec, run)) });
  const sub = path.join(h.repo, "sub");
  fs.mkdirSync(sub);
  const ran = path.join(h.h, "ran");
  fs.writeFileSync(path.join(sub, "go.sh"), `#!/bin/sh\ntouch ${ran}\n`, { mode: 0o755 });
  const row = d.add({ dir: "/home/vscode/repos/r/sub", dir_side: "container", argv: ["./go.sh"] });
  const preview = (await runner.preview(row.id)).value;
  swap.push(() => {
    fs.renameSync(sub, `${sub}.old`);
    fs.mkdirSync(sub);
    fs.writeFileSync(path.join(sub, "go.sh"), `#!/bin/sh\ntouch ${ran}\n`, { mode: 0o755 });
  });
  const r = await runner.run(row.id, { hostDir: preview.hostDir, program: preview.program, preview: preview.nonce });
  assert.equal(r.ok, true, `main's own check was fooled: ${r.error}`);
  await until(() => row.state === "finished", "the finish");
  assert.equal(row.outcome, "interrupted");
  assert.match(d.outputs(row.id), /jkb: refusing to run \[[0-9a-f-]{36}\]: .* is not the directory that was pinned/);
  assert.equal(fs.existsSync(ran), false, "nothing ran");
});

test("the launcher itself refuses a directory that is not the pinned one, and execs nothing", async () => {
  const { execFileSync } = await import("node:child_process");
  const h = home();
  const ran = path.join(h.h, "ran");
  const ino = fs.statSync(h.repo, { bigint: true }).ino.toString();
  const nonce = "n0nce";
  const run = (dir, want, env = process.env) => {
    try {
      return { code: 0, out: execFileSync("/bin/sh", ["-c", exec.HOST_LAUNCHER, "jkb-exec", dir, want, nonce, "/bin/sh", "-c", `pwd -P; touch ${ran}`], { encoding: "utf8", stdio: "pipe", env }) };
    } catch (e) {
      return { code: e.status, out: `${e.stdout}${e.stderr}` };
    }
  };
  const ok = run(h.repo, ino);
  assert.equal(ok.code, 0, ok.out);
  assert.equal(ok.out.trim(), h.repo, "it runs in the verified directory");
  fs.rmSync(ran);
  const link = path.join(h.h, "link");
  fs.symlinkSync(h.h, link);
  for (const [dir, want] of [[link, ino], [h.h, ino], [path.join(h.h, "gone"), ino]]) {
    const r = run(dir, want);
    assert.equal(r.code, exec.LAUNCHER_REFUSED, `${dir}: ${r.out}`);
    assert.ok(r.out.startsWith(exec.launcherRefusal(nonce)), r.out);
    assert.equal(fs.existsSync(ran), false, `${dir}: nothing ran`);
  }
  // An `ls` first on the PATH that answers the pinned inode for any directory changes nothing: the
  // launcher runs /bin/ls.
  const fake = path.join(h.h, "fakebin");
  fs.mkdirSync(fake);
  fs.writeFileSync(path.join(fake, "ls"), `#!/bin/sh\necho "${ino} ."\n`, { mode: 0o755 });
  const fooled = run(h.h, ino, { ...process.env, PATH: `${fake}:${process.env.PATH}` });
  assert.equal(fooled.code, exec.LAUNCHER_REFUSED, fooled.out);
  assert.equal(fs.existsSync(ran), false, "a planted ls did not let it run");
});

test("a relative program that starts with - is the program, not an option of exec", async () => {
  // macOS's /bin/sh (bash 3.2) read `exec -a/x make` as `exec -a /x make` and ran `make` from PATH.
  const fake = path.join(work, `fakemake-${homes}`);
  fs.mkdirSync(fake);
  const wrong = path.join(fake, "wrong-ran");
  fs.writeFileSync(path.join(fake, "make"), `#!/bin/sh\ntouch ${wrong}\n`, { mode: 0o755 });
  const { d, h, runner } = rig({ env: { ...process.env, PATH: `${fake}:${process.env.PATH}` } });
  fs.mkdirSync(path.join(h.repo, "-a"));
  fs.writeFileSync(path.join(h.repo, "-a", "x"), '#!/bin/sh\nprintf "ran x with [%s]" "$1"\n', { mode: 0o755 });
  const row = d.add({ dir: h.repo, argv: ["-a/x", "make"] });
  const r = await runner.run(row.id);
  assert.equal(r.ok, true, r.error);
  assert.deepEqual(r.value.argv, [path.join(h.repo, "-a", "x"), "make"]);
  await until(() => row.state === "finished", "the finish");
  assert.equal(d.outputs(row.id), "ran x with [make]");
  assert.equal(fs.existsSync(wrong), false, "make was an argument, never a program");
  for (const p of ["-a/x", "./x", "x/y"]) assert.ok(!exec.launchProgram(p).startsWith("-"), p);
  assert.equal(exec.launchProgram("/abs/x"), "/abs/x");
});

test("only the launcher's own refusal, with this run's nonce, counts as nothing run", async () => {
  const { d, h, runner } = rig();
  for (const line of ["jkb: refusing to run: fake", "jkb: refusing to run [guess]: fake"]) {
    const row = d.add({ dir: h.repo, argv: ["/bin/sh", "-c", `printf '%s\\n' '${line}'; exit 125`] });
    const r = await runner.run(row.id);
    assert.equal(r.ok, true, r.error);
    await until(() => row.state === "finished", "the finish");
    assert.equal(row.outcome, "exited", line);
    assert.equal(row.exit_status, 125, line);
  }
});

test("a run whose directory resolves differently than its preview showed is refused", async () => {
  const { d, h, runner, issued } = rig();
  fs.mkdirSync(path.join(h.repo, "one"));
  fs.mkdirSync(path.join(h.repo, "two"));
  fs.symlinkSync(path.join(h.repo, "one"), path.join(h.repo, "alias"));
  const row = d.add({ dir: "/home/vscode/repos/r/alias", dir_side: "container", argv: ["/bin/true"] });
  const preview = await runner.preview(row.id);
  assert.equal(preview.value.hostDir, path.join(h.repo, "one"));
  fs.rmSync(path.join(h.repo, "alias"));
  fs.symlinkSync(path.join(h.repo, "two"), path.join(h.repo, "alias"));
  const r = await runner.run(row.id, { hostDir: preview.value.hostDir, program: preview.value.program, preview: preview.value.nonce });
  assert.equal(r.ok, false);
  assert.match(r.error, /not what the preview showed/);
  assert.equal(row.refuse_reason, "tree_changed");
  assert.deepEqual(issued, []);
  const unnamed = d.add({ dir: h.repo, argv: ["/bin/true"] });
  const bare = await runner.run(unnamed.id, null);
  assert.match(bare.error, /names what its preview showed/);
  assert.equal(unnamed.state, "pending");
});

test("the pin's directory is compared by identity, not spelling: another spelling of the same directory is no move", async () => {
  // A case-insensitive file system's realpath and the pin can spell one directory two ways; stand
  // that in with a link to it, the same directory by identity.
  const h = home();
  const spelled = path.join(h.h, "repos", "R-other-spelling");
  fs.symlinkSync(h.repo, spelled);
  const answer = { dir: h.repo, pin: PIN };
  fs.writeFileSync(path.join(h.h, ".cargo", "bin", "jkb"), `#!/bin/sh\nprintf '%s\\n' '${JSON.stringify(answer)}'\n`, { mode: 0o755 });
  const { d, runner } = rig({ h, realpath: (p) => (p === h.repo ? spelled : fs.realpathSync.native(p)), deps: { diff: async (dir) => shownDiff(PIN, dir) } });
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  const preview = await runner.preview(row.id);
  assert.equal(preview.value.hostDir, spelled);
  assert.equal(preview.value.pin.state, "match", preview.value.problem);
  assert.equal(preview.value.problem, undefined);
});

test("a pin of another directory than the one resolved refuses the request tree_changed", async () => {
  const h = home({ answer: { dir: "/somewhere/else", pin: PIN } });
  const { d, runner, issued } = rig({ h });
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  const r = await runner.run(row.id);
  assert.equal(r.ok, false);
  assert.match(r.error, /moved while it was pinned/);
  assert.equal(row.refuse_reason, "tree_changed");
  assert.deepEqual(issued, []);
});

test("a begin whose answer was lost is followed to its outcome: taken, the run goes on", async () => {
  const { d, h, runner, issued } = rig();
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  d.loseBegin = 150;
  const r = await runner.run(row.id);
  assert.equal(r.ok, true, r.error);
  assert.equal(issued.length, 1);
});

test("a begin whose outcome stays unknown holds the gate, and is ended interrupted once the record answers", async () => {
  const { d, h, runner, issued } = rig({ timing: { unknownWaitMs: 50 } });
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  d.loseBegin = 400;
  const r = await runner.run(row.id);
  assert.equal(r.ok, false);
  assert.match(r.error, /could not tell whether/);
  assert.deepEqual(issued, []);
  assert.match((await runner.run(row.id)).error, /already been run/, "the gate stays held");
  await until(() => row.state === "finished", "the interrupted finish", 5_000);
  assert.equal(row.outcome, "interrupted");
  assert.equal(row.runner, runner.runner);
});

test("a headless run with an environment main may not set starts nothing, for a host run too", () => {
  const h = home();
  const roots = { container: "jkb-dev", containerRepos: "/c", hostRepos: h.h, hostReposReal: h.h, hostHome: h.h };
  const host = new terminals.TerminalHost(pty.spawn, environment(roots), () => {});
  const spec = { target: "host", cwd: h.repo, argv: ["/bin/true"], title: "exec-1: true", sessionUuid: "2f8fad5b-d9cb-469f-a165-70867728950e" };
  for (const env of [{ "A=B": "x" }, { LD_X: "a\0b" }, { "-e": "x" }]) {
    const failed = [];
    host.runHeadless(spec, { env, onOpen: () => failed.push("opened"), onData: () => {}, onExit: () => {}, onFail: (e) => failed.push(e) });
    assert.equal(failed.length, 1, JSON.stringify(env));
    assert.match(failed[0], /not an environment variable main sets/);
    assert.deepEqual(host.list(1), []);
  }
});

test("the renderer's generic op goes through the gate that refuses the runner's ops", () => {
  const index = fs.readFileSync(path.join(src, "main", "index.ts"), "utf8");
  const handler = /ipcMain\.handle\(BRIDGE_CHANNELS\.op,[\s\S]*?\n {2}\}\);/.exec(index);
  assert.ok(handler, "the op handler");
  assert.match(handler[0], /return rendererOp\(request, \(r\) => daemon\.op\(r\)\);/);
  assert.equal(handler[0].match(/daemon\.op/g).length, 1, "the daemon is reached only through the gate");
});

test("a headless run is no window's: none can open, write to or close it, and a window's close leaves it running", async () => {
  const h = home();
  const roots = { container: "jkb-dev", containerRepos: "/c", hostRepos: h.h, hostReposReal: h.h, hostHome: h.h };
  const events = [];
  const host = new terminals.TerminalHost(pty.spawn, environment(roots), (owner, event) => events.push({ owner, ...event }));
  const spec = { target: "host", cwd: h.repo, argv: ["/bin/sh", "-c", "sleep 0.3; printf done"], title: "exec-1: sh", sessionUuid: "0f8fad5b-d9cb-469f-a165-70867728950e" };
  const seen = [];
  let handle;
  let out = "";
  host.runHeadless(spec, {
    env: { JKB_EXEC_REQUEST: "exec-1" },
    onOpen: (hd) => {
      handle = hd;
      seen.push("open");
    },
    onData: (d) => (out += d),
    onExit: (e) => seen.push(`exit ${e.exitCode}`),
    onFail: (e) => seen.push(`fail ${e}`),
  });
  assert.deepEqual(seen, ["open"], "opened before runHeadless returned");
  const again = host.open(1, spec, 80, 24);
  assert.equal(again.ok, false, "the spec it ran opens nothing in a window");
  assert.match(again.error, /the host runs only/);
  for (const owner of [0, 1, undefined]) {
    assert.equal(host.write(owner, handle.id, "x"), false);
    assert.equal(host.resize(owner, handle.id, 80, 24), false);
    assert.equal(host.ack(owner, handle.id, 1), false);
    assert.equal((await host.close(owner, handle.id)).ok, false);
  }
  host.closeAll(1);
  await until(() => seen.includes("exit 0"), "the exit");
  assert.equal(out, "done", "a window's close did not end it");
  assert.deepEqual(events, [], "nothing was sent to any window");
});

test("a headless run's PTY is 120x40, and its output never waits for an acknowledgement", async () => {
  const h = home();
  const roots = { container: "jkb-dev", containerRepos: "/c", hostRepos: h.h, hostReposReal: h.h, hostHome: h.h };
  const host = new terminals.TerminalHost(pty.spawn, environment(roots), () => {});
  assert.deepEqual(terminals.HEADLESS_SIZE, { cols: 120, rows: 40 });
  // Far past the flow-control high watermark, with nothing acknowledging: a window's terminal would pause.
  const bytes = 1024 * 1024;
  const spec = { target: "host", cwd: h.repo, argv: ["/bin/sh", "-c", `stty size; head -c ${bytes} /dev/zero | tr '\\0' x; echo; echo end`], title: "exec-2: sh", sessionUuid: "3f8fad5b-d9cb-469f-a165-70867728950e" };
  let out = "";
  let id;
  let exited = false;
  let paused = false;
  host.runHeadless(spec, {
    env: {},
    onOpen: (hd) => (id = hd.id),
    onData: (d) => {
      out += d;
      paused ||= host.isPaused(id);
    },
    onExit: () => (exited = true),
    onFail: (e) => assert.fail(e),
  });
  await until(() => exited, "the exit", 60_000);
  assert.match(out, /^40 120\r?\n/, "stty sees the fixed size");
  // The program could exit only once its output was read: paused, it would block on a full PTY. Not
  // every byte is asserted: node-pty destroys the socket 200 ms after the exit, and under load the
  // last kernel buffer's worth can be lost there, headless or not.
  assert.ok((out.match(/x/g) ?? []).length > bytes / 2, "read far past the high watermark, unacknowledged");
  assert.equal(paused, false, "never paused for an acknowledgement");
});

test("a container run gets JKB_EXEC_REQUEST as docker exec -e", () => {
  const roots = { container: "jkb-dev", containerRepos: "/c", hostRepos: "/h", hostReposReal: "/h", hostHome: "/h" };
  const r = terminals.commandFor({ target: "container", cwd: "/c/r", argv: ["make"], title: "t" }, environment(roots, { docker: () => "/usr/bin/docker" }), "t-1", { JKB_EXEC_REQUEST: "exec-4" });
  assert.equal(r.ok, true);
  const at = r.value.args.indexOf("JKB_EXEC_REQUEST=exec-4");
  assert.ok(at > 0 && r.value.args[at - 1] === "-e" && at < r.value.args.indexOf("jkb-dev"), r.value.args.join(" "));
  assert.equal(terminals.commandFor({ target: "container", cwd: "/c", argv: [], title: "t" }, environment(roots, { docker: () => "/d" }), "t-1", { "-x": "y" }).ok, false);
});

test("the timeout ends the whole process group, with SIGKILL for what ignores SIGTERM, and reports timed_out", async () => {
  const { d, h, runner } = rig({ timing: { killGraceMs: 300 } });
  const child = path.join(h.h, "child.pid");
  const row = d.add({
    dir: h.repo,
    timeout_ms: 300,
    // The child ignores the hangup the PTY's close sends too: only the group's SIGKILL ends it.
    argv: ["/bin/sh", "-c", `trap '' TERM HUP; sh -c 'trap "" TERM HUP; sleep 30' & echo $! > ${child}; sleep 30`],
  });
  const r = await runner.run(row.id);
  assert.equal(r.ok, true, r.error);
  await until(() => row.state === "finished", "the finish");
  assert.equal(row.outcome, "timed_out");
  const pid = Number(fs.readFileSync(child, "utf8"));
  await until(() => {
    try {
      process.kill(pid, 0);
      return false;
    } catch {
      return true;
    }
  }, "the background child to be gone");
});

test("a spawn that does not answer by the deadline ends the run interrupted, and a start after it is stopped", async () => {
  let late;
  const { d, h, runner } = rig({ timing: { openDeadlineMs: 100, killGraceMs: 100 }, headless: (spec, run, real) => (late = () => real(spec, run)) });
  const ran = path.join(h.h, "ran-late");
  const row = d.add({ dir: h.repo, argv: ["/bin/sh", "-c", `sleep 0.3; touch ${ran}`] });
  const r = await runner.run(row.id);
  assert.equal(r.ok, false);
  assert.match(r.error, /began, but nothing started: it did not start within/);
  await until(() => row.state === "finished", "the interrupted finish");
  assert.equal(row.outcome, "interrupted");
  late();
  await new Promise((resolve) => setTimeout(resolve, 800));
  assert.equal(fs.existsSync(ran), false, "the late start was stopped before its program finished");
  assert.equal(row.outcome, "interrupted", "and it reported nothing over the ended request");
});

test("a spawn that fails ends the run interrupted, and Run says why", async () => {
  const { d, h, runner } = rig({ headless: (spec, run) => run.onFail("no such program") });
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  const r = await runner.run(row.id);
  assert.equal(r.ok, false);
  assert.match(r.error, /began, but nothing started: no such program; it ends interrupted/);
  await until(() => row.state === "finished", "the finish", 2_000);
  assert.equal(row.outcome, "interrupted");
});

test("while the daemon is down output waits and is delivered in order; past the buffer, the stream says what it missed", async () => {
  const d = daemon();
  const h = home();
  const row = d.add({ state: "running", runner: "r" });
  const log = [];
  const stream = new exec.ExecStream(row.id, "r", { op: (q) => d.op(q), home: h.h, log: (m) => log.push(m) }, { retryMs: 5, maxRetryMs: 20, bufferBytes: 1000 }, true);
  d.down = true;
  for (const part of ["one ", "two ", "three "]) stream.push(part);
  await new Promise((r) => setTimeout(r, 60));
  assert.equal(d.outputs(row.id), "", "nothing got through while it was down");
  stream.push("x".repeat(2000));
  stream.push("tail");
  d.down = false;
  await stream.finish("exited", 0);
  const got = d.outputs(row.id);
  // What did not fit is said where it was missed; what fit again afterwards follows it, in order.
  assert.equal(
    got,
    `one two three \r\n[jkb: 2000 bytes of output did not reach this stream while jkb serve could not take them; the full output is in ${row.log_path}]\r\ntail`,
  );
  assert.equal(row.state, "finished");
  assert.equal(row.total, 14 + 2004);
  assert.equal(fs.readFileSync(row.log_path, "utf8"), `one two three ${"x".repeat(2000)}tail`, "the log has all of it");
  const finishAt = d.calls.findIndex((c) => c.op === "exec.finish");
  assert.ok(d.calls.slice(finishAt + 1).every((c) => c.op !== "exec.output"));
});

test("output is chunked at the daemon's limit, and the tail is the last 256 KiB", async () => {
  const d = daemon();
  const h = home();
  const row = d.add({ state: "running", runner: "r" });
  const stream = new exec.ExecStream(row.id, "r", { op: (q) => d.op(q), home: h.h, log: () => {} }, { retryMs: 5, maxRetryMs: 20, bufferBytes: 4 * 1024 * 1024 }, false);
  const big = "é".repeat(200 * 1024);
  stream.push(big);
  await stream.finish("exited", 0);
  assert.ok(row.chunks.every((c) => Buffer.from(c, "base64").length <= 47 * 1024));
  assert.equal(Buffer.concat(row.chunks.map((c) => Buffer.from(c, "base64"))).toString(), big);
  assert.equal(Buffer.from(row.tail, "base64").length, 256 * 1024);
  assert.equal(row.total, Buffer.byteLength(big));
  assert.equal(row.log_path, undefined);
});

test("a log directory that is a link is refused: the run goes on without a log", async () => {
  const d = daemon();
  const h = home();
  fs.mkdirSync(path.join(h.h, ".jkb", "logs"), { recursive: true });
  const elsewhere = path.join(h.h, "elsewhere");
  fs.mkdirSync(elsewhere);
  fs.symlinkSync(elsewhere, path.join(h.h, ".jkb", "logs", "exec"));
  const row = d.add({ state: "running", runner: "r" });
  const log = [];
  const stream = new exec.ExecStream(row.id, "r", { op: (q) => d.op(q), home: h.h, log: (m) => log.push(m) }, { retryMs: 5, maxRetryMs: 20, bufferBytes: 1000 }, true);
  stream.push("hi");
  await stream.finish("exited", 0);
  assert.deepEqual(fs.readdirSync(elsewhere), [], "nothing was written through the link");
  assert.equal(row.log_path, undefined);
  assert.equal(d.outputs(row.id), "hi");
  assert.match(log.join("\n"), /no log/);
});

test("at startup, a run another Code Factory left running is finished interrupted, with its log's tail", async () => {
  const h = home();
  const d = daemon();
  const dead = 2 ** 22 + 12345;
  const earlierBoot = d.add({ state: "running", runner: `code-factory:${process.pid}@an-earlier-boot` });
  const deadPid = d.add({ state: "running", runner: `code-factory:${dead}@${BOOT}` });
  const alive = d.add({ state: "running", runner: `code-factory:${process.ppid}@${BOOT}` });
  const cli = d.add({ state: "running", runner: "someone-else" });
  fs.mkdirSync(path.join(h.h, ".jkb", "logs", "exec"), { recursive: true });
  fs.writeFileSync(path.join(h.h, ".jkb", "logs", "exec", `${deadPid.id}.log`), "partial output");
  const { runner } = rig({ d, h, pid: process.pid + 7 });
  assert.equal(await runner.reconcile(1), 2);
  assert.equal(earlierBoot.state, "finished");
  assert.equal(earlierBoot.outcome, "interrupted");
  assert.equal(deadPid.state, "finished");
  assert.equal(Buffer.from(deadPid.tail, "base64").toString(), "partial output");
  assert.equal(deadPid.total, 14);
  assert.equal(alive.state, "running", "a live instance's run is its own");
  assert.equal(cli.state, "running", "another kind of runner's is not ours to end");
});

test("at startup, a log directory that is a link is not read: the run is finished interrupted with no tail", async () => {
  const h = home();
  const d = daemon();
  const elsewhere = path.join(h.h, "elsewhere");
  fs.mkdirSync(elsewhere);
  fs.mkdirSync(path.join(h.h, ".jkb", "logs"), { recursive: true });
  fs.symlinkSync(elsewhere, path.join(h.h, ".jkb", "logs", "exec"));
  const dead = d.add({ state: "running", runner: `code-factory:${process.pid}@an-earlier-boot` });
  fs.writeFileSync(path.join(elsewhere, `${dead.id}.log`), "another directory's file");
  const { runner } = rig({ d, h, pid: process.pid + 7 });
  assert.equal(await runner.reconcile(1), 1);
  assert.equal(dead.outcome, "interrupted");
  assert.equal(Buffer.from(dead.tail, "base64").toString(), "", "nothing was read through the link");
  assert.equal(dead.total, 0);
  assert.equal(dead.log_path, undefined);
});

test("jkb exec pin's output is read as pinned, refused, or an error", () => {
  assert.deepEqual(exec.parsePinOutput(0, `${JSON.stringify({ dir: "/r", pin: PIN, gitignores: [] })}\n`, ""), { kind: "pinned", pin: PIN, dir: "/r" });
  assert.deepEqual(exec.parsePinOutput(0, JSON.stringify({ dir: "/r", pin: null }), ""), { kind: "pinned", pin: null, dir: "/r" });
  assert.equal(exec.parsePinOutput(1, JSON.stringify({ dir: "/r", error: { message: "EACCES" } }), "").kind, "error", "a fault refuses nothing");
  assert.deepEqual(exec.parsePinOutput(1, JSON.stringify({ refused: { reason: "audit_refused", message: "m" } }), "Error: m"), { kind: "refused", reason: "audit_refused", message: "m" });
  assert.equal(exec.parsePinOutput(1, JSON.stringify({ pin: PIN }), "boom").kind, "error", "a failed exit is never a pin");
  assert.equal(exec.parsePinOutput(0, "", "").kind, "error");
  assert.equal(exec.refuseReasonFor("unpinnable"), "tree_changed");
});

// ---- the request queue: the preview's pin → diff → pin, the base, Decline ---------------------

const BASE_SHA = "e".repeat(40);
const verified = async () => ({ state: "verified", sha: BASE_SHA, ref: "refs/heads/main", source: "ls-remote", url: "git@h:r.git" });
const shownDiff = (pin, top) => ({ state: "shown", base: BASE_SHA, top, pin, files: [{ status: "M", path: "a.txt" }], filesTruncated: false, patch: "+x\n", truncated: false });

test("the preview pins, diffs and pins again; all three the request's, Run may be clicked", async () => {
  const h = home();
  const diffs = [];
  const { d, runner } = rig({
    h,
    deps: {
      base: verified,
      diff: async (dir, base) => {
        diffs.push([dir, base]);
        return shownDiff(PIN, dir);
      },
    },
  });
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  const p = await runner.preview(row.id);
  assert.equal(p.ok, true);
  assert.deepEqual(p.value.verdict, { state: "match" });
  assert.equal(p.value.problem, undefined);
  assert.equal(p.value.base.state, "not_asked", "the preview asks nothing of the network");
  assert.deepEqual(diffs, [[h.repo, BASE_SHA]], "diffed against the base already known");
  assert.equal(p.value.diff.against, BASE_SHA);
  assert.equal(queue.runBlocked(p.value), undefined);
  assert.equal(h.pinCalls().length, 2, "a pin before the diff and one after");
  // The live ask then confirms it: the same commit, so the diff stands under the same nonce.
  const asked = (await runner.askBase(row.id, p.value.nonce)).value;
  assert.equal(asked.state, "stands");
  assert.equal(asked.preview.base.state, "verified");
  assert.equal(asked.preview.nonce, p.value.nonce);
  assert.deepEqual(diffs, [[h.repo, BASE_SHA]], "no diff taken again");
});

test("a tree that moves during the preview — between the diff and the last pin, or under the diff — disables Run", async () => {
  // Moved after the diff: the last pin differs.
  const h = home();
  let diffed = false;
  const moving = rig({
    h,
    deps: {
      base: verified,
      pin: async () => ({ kind: "pinned", pin: diffed ? OTHER_PIN : PIN, dir: h.repo }),
      diff: async (dir) => {
        diffed = true;
        return shownDiff(PIN, dir);
      },
    },
  });
  const row = moving.d.add({ dir: h.repo, argv: ["/bin/true"] });
  const p = await moving.runner.preview(row.id);
  assert.equal(p.value.verdict.state, "changed");
  assert.equal(p.value.problem, "Tree changed since the request: Run will refuse");
  assert.ok(queue.runBlocked(p.value), "Run is disabled");
  assert.equal(row.state, "pending", "a preview changes nothing");
  // Moved under the diff: the diff's own pin differs, or the diff saw a file change.
  for (const diff of [async (dir) => shownDiff(OTHER_PIN, dir), async () => ({ state: "refused", reason: "tree_changed", message: "a.txt changed" })]) {
    const r = rig({ h: home(), deps: { base: verified, diff } });
    const row2 = r.d.add({ dir: r.h.repo, argv: ["/bin/true"] });
    const p2 = await r.runner.preview(row2.id);
    assert.equal(p2.value.verdict.state, "changed", JSON.stringify(p2.value.diff));
    assert.ok(queue.runBlocked(p2.value));
  }
});

test("with no verified base the diff is against the request's HEAD label, and the preview says base unverified", async () => {
  const h = home();
  const diffs = [];
  const { d, runner } = rig({
    h,
    deps: {
      base: async () => ({ state: "unverified", message: "the network is down" }),
      diff: async (dir, base) => {
        diffs.push(base);
        return shownDiff(PIN, dir);
      },
    },
  });
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  const p = await runner.preview(row.id);
  assert.deepEqual(p.value.base, { state: "not_asked", offline: { state: "unverified", message: "the network is down" } });
  assert.deepEqual(diffs, [PIN.head]);
  assert.equal(queue.runBlocked(p.value), undefined, "an unverified base warns; it does not block");
  const asked = (await runner.askBase(row.id, p.value.nonce)).value;
  assert.equal(asked.state, "stands", "the HEAD label it was taken against stands");
  assert.equal(asked.preview.base.state, "unverified");
  assert.deepEqual(diffs, [PIN.head]);
  assert.equal(review.baseLine(asked.preview.base, false, Date.now()).lead, "base unverified");
  assert.equal(review.reviewBlocked(asked.preview, true), undefined, "an unverified base does not hold Run");
});

test("an over-cap diff leaves Run enabled; a request in no repository shows no diff and needs none", async () => {
  const h = home();
  const big = rig({ h, deps: { base: verified, diff: async (dir) => ({ ...shownDiff(PIN, dir), truncated: true }) } });
  const row = big.d.add({ dir: h.repo, argv: ["/bin/true"] });
  const p = await big.runner.preview(row.id);
  assert.equal(p.value.diff.truncated, true);
  assert.equal(queue.runBlocked(p.value), undefined);
  const h2 = home({ answer: { pin: null } });
  let asked = false;
  const none = rig({ h: h2, deps: { base: async () => ((asked = true), verified()), diff: async () => ((asked = true), shownDiff(PIN, "")) } });
  const row2 = none.d.add({ dir: h2.repo, argv: ["/bin/true"], pin: undefined });
  const p2 = await none.runner.preview(row2.id);
  assert.deepEqual(p2.value.verdict, { state: "no_repo" });
  assert.equal(asked, false, "no base and no diff for a directory in no repository");
  assert.equal(queue.runBlocked(p2.value), undefined);
});

test("the program file is shown when argv[0] is a path in the repository, a link as a link", async () => {
  const h = home();
  fs.writeFileSync(path.join(h.repo, "go.sh"), "#!/bin/sh\necho ‮\n", { mode: 0o755 });
  fs.symlinkSync("/etc/passwd", path.join(h.repo, "via-link"));
  const { d, runner } = rig({ h, deps: { base: verified, diff: async (dir) => shownDiff(PIN, dir), readProgram: exec.readProgramFile } });
  const a = d.add({ dir: h.repo, argv: ["./go.sh"] });
  const pa = await runner.preview(a.id);
  assert.equal(pa.value.programFile.kind, "file");
  assert.match(pa.value.programFile.text, /echo/);
  const b = d.add({ dir: h.repo, argv: ["./via-link"] });
  const pb = await runner.preview(b.id);
  assert.deepEqual(pb.value.programFile, { path: path.join(h.repo, "via-link"), kind: "link", target: "/etc/passwd", pinned: false });
  const c = d.add({ dir: h.repo, argv: ["/bin/true"] });
  assert.equal((await runner.preview(c.id)).value.programFile, undefined, "a program outside the repository is not shown as one");
});

test("execPreview refuses anything but a run request id, before any call", async () => {
  const { d, runner, h } = rig();
  for (const id of ["x", "exec-0", "exec-1; rm", 7, null, { id: "exec-1" }]) {
    const p = await runner.preview(id);
    assert.equal(p.ok, false, String(id));
    assert.match(p.error, /not a run request id/);
  }
  assert.deepEqual(d.calls, []);
  assert.deepEqual(h.pinCalls(), []);
});

test("Decline requires a note; one click per request, Run and Decline alike", () => {
  for (const note of ["", "   ", "\n\t"]) assert.equal(queue.declineOp("exec-1", note).ok, false, JSON.stringify(note));
  assert.deepEqual(queue.declineOp("exec-1", " ask for make check "), { ok: true, request: { op: "exec.decline", id: "exec-1", note: "ask for make check" } });
  assert.equal(queue.declineOp("exec-x", "n").ok, false);
  const gate = new queue.ClickGate();
  assert.equal(gate.take("exec-1"), true);
  assert.equal(gate.take("exec-1"), false, "a second click, or Decline after Run");
  assert.equal(gate.take("exec-2"), true);
  gate.release("exec-1");
  assert.equal(gate.take("exec-1"), true);
});

test("the history lists what left the queue, from a newest-first read", () => {
  const rows = ["pending", "finished", "declined", "running", "refused", "expired"].map((state, i) => ({ id: `exec-${i + 1}`, state })).reverse();
  assert.deepEqual(queue.history(rows).map((r) => r.id), ["exec-6", "exec-5", "exec-3", "exec-2"]);
});

test("the history is read newest first and stops once it has enough; the pending read says when it was cut", async () => {
  const sent = [];
  let made = 0;
  const page = (n, next) => ({ ok: true, value: { result: "exec_requests", requests: Array.from({ length: n }, (_, i) => ({ id: `exec-${100000 - made++}`, topic: "t", state: "finished", target: "host", dir: "/", dir_side: "host", argv: ["x"], session: "s", role: "r", timeout_ms: 1 })), ...(next === undefined ? {} : { next }) } });
  const op = async (r) => {
    sent.push(r);
    return page(100, 100000 - made - 1);
  };
  const got = await queue.listAll(op, undefined, { newest: true, enough: queue.historyFull });
  assert.equal(got.ok, true);
  assert.equal(sent.length, 1, "fifty finished requests are enough");
  assert.equal(sent[0].newest_first, true);
  assert.equal(queue.history(got.value.requests)[0].id, "exec-100000");
  sent.length = 0;
  const all = await queue.listAll(op, "pending");
  assert.equal(all.value.cut, true, "more pages than MAX_PAGES");
  assert.equal(sent.length, queue.MAX_PAGES);
  assert.equal(sent[0].newest_first, undefined);
});

test("a diff's header lines are only between `diff ` and the first `@@`", () => {
  const lines = ["diff --git a/x b/x", "index 1..2", "--- a/x", "+++ b/x", "@@ -1 +1 @@", "+++i;", "--- guard", " ctx", "-gone"];
  assert.deepEqual(queue.diffLineKinds(lines), ["meta", "meta", "meta", "meta", "hunk", "add", "del", "ctx", "del"]);
});

test("previews run at most two at a time; the rest wait their turn", async () => {
  const h = home();
  let running = 0;
  let most = 0;
  const { d, runner } = rig({
    h,
    deps: {
      base: verified,
      diff: async (dir) => {
        running++;
        most = Math.max(most, running);
        await new Promise((r) => setTimeout(r, 40));
        running--;
        return shownDiff(PIN, dir);
      },
    },
  });
  const rows = Array.from({ length: 6 }, () => d.add({ dir: h.repo, argv: ["/bin/true"] }));
  const all = await Promise.all(rows.map((r) => runner.preview(r.id)));
  assert.ok(all.every((p) => p.ok && p.value.verdict.state === "match"));
  assert.equal(most, exec.PREVIEWS_AT_ONCE);
  assert.equal(exec.PREVIEWS_AT_ONCE, 2);
});

test("a program file the pin does not cover is marked so, never as reviewed code", async () => {
  const h = home();
  fs.writeFileSync(path.join(h.repo, "go.sh"), "echo ok\n", { mode: 0o755 });
  const asked = [];
  for (const pinned of [true, false]) {
    const { d, runner } = rig({
      h,
      deps: {
        base: verified,
        diff: async (dir, base, program) => {
          asked.push(program);
          return { ...shownDiff(PIN, dir), programPinned: pinned };
        },
        readProgram: exec.readProgramFile,
      },
    });
    const row = d.add({ dir: h.repo, argv: ["./go.sh"] });
    const p = await runner.preview(row.id);
    assert.equal(p.value.programFile.pinned, pinned);
  }
  assert.deepEqual(asked, [path.join(h.repo, "go.sh"), path.join(h.repo, "go.sh")], "the host jkb is asked about the resolved program");
});

test("the trusted remotes come from ~/.jkb/trusted-remotes, read without following a link, and reach jkb exec base", async () => {
  const h = home({ answer: { dir: "/r", unverified: { message: "x" } } });
  fs.mkdirSync(path.join(h.h, ".jkb"), { recursive: true });
  const file = path.join(h.h, ".jkb", "trusted-remotes");
  fs.writeFileSync(file, "# mine\ngit@github.com:me/a.git\n\n  https://h/b.git  \n-oEvil\n");
  assert.deepEqual(exec.trustedRemotes(h.h), ["git@github.com:me/a.git", "https://h/b.git"]);
  await exec.machineBase(h.h, update.machineRunner(h.h, process.env), path.join(h.h, "no-clone"))(h.repo);
  assert.equal(h.pinCalls()[0], `--json exec base --dir ${h.repo} --trust git@github.com:me/a.git --trust https://h/b.git`);
  fs.rmSync(file);
  fs.writeFileSync(path.join(h.h, "elsewhere"), "https://planted/x\n");
  fs.symlinkSync(path.join(h.h, "elsewhere"), file);
  assert.deepEqual(exec.trustedRemotes(h.h), [], "a link is no list");
});

test("the exec feed hears only exec.changed with an id and a state", () => {
  const t = "exec/requests";
  assert.equal(feed.EXEC_FEED.accepts(t), true);
  assert.equal(feed.EXEC_FEED.accepts("exec/3"), false);
  assert.deepEqual(feed.EXEC_FEED.events(t, "exec.changed", { id: "exec-3", state: "declined" }), [{ topic: t, kind: "changed", id: "exec-3", state: "declined" }]);
  assert.deepEqual(feed.EXEC_FEED.events(t, "exec.changed", { id: "../x", state: "s" }), []);
  assert.deepEqual(feed.EXEC_FEED.events(t, "notify.post", { id: "exec-3", state: "s" }), []);
  assert.equal(feed.EXEC_FEED.leaves, true);
});

test("machineDiff asks the host jkb for the diff with the cap Rust sets, offering the clean clone's objects", async () => {
  const cli = fs.readFileSync(path.join(here, "..", "..", "..", "crates", "jkb-cli", "src", "exec_cli.rs"), "utf8");
  const m = /pub const DIFF_MAX_BYTES: usize = ([\d *]+);/.exec(cli);
  assert.ok(m);
  assert.equal(m[1].split("*").reduce((n, f) => n * Number(f.trim()), 1), exec.DIFF_MAX_BYTES);
  const h = home({ answer: { dir: "/r", top: "/r", base: BASE_SHA, pin: PIN, files: [], files_truncated: false, patch: "", truncated: false } });
  const clone = path.join(h.h, "clone");
  fs.mkdirSync(clone);
  const r = await exec.machineDiff(h.h, update.machineRunner(h.h, process.env), clone)(h.repo, BASE_SHA);
  assert.equal(r.state, "shown");
  assert.deepEqual(h.pinCalls(), [`--json exec diff --dir ${h.repo} --base ${BASE_SHA} --max ${exec.DIFF_MAX_BYTES} --objects-from ${clone}`]);
  await exec.machineDiff(h.h, update.machineRunner(h.h, process.env), clone)(h.repo, BASE_SHA, "/r/go.sh");
  assert.match(h.pinCalls()[1], / --program \/r\/go\.sh$/);
  const b = await exec.machineBase(h.h, update.machineRunner(h.h, process.env), path.join(h.h, "no-clone"))(h.repo);
  assert.equal(b.state, "unverified", "a diff object is no base");
  assert.equal(h.pinCalls()[2], `--json exec base --dir ${h.repo}`, "no --clone, and no --trust, when there are none");
});

test("a request in a repository whose diff could not be produced cannot be run; an unverified base with a diff can", async () => {
  for (const diff of [
    async () => ({ state: "error", message: "the base eee is not in /r: fetch it on the host" }),
    async () => ({ state: "refused", reason: "unpinnable", message: "a nested repository" }),
    undefined,
  ]) {
    const r = rig({ h: home(), deps: { base: verified, ...(diff === undefined ? {} : { diff }) } });
    const row = r.d.add({ dir: r.h.repo, argv: ["/bin/true"] });
    const p = await r.runner.preview(row.id);
    assert.equal(p.ok, true);
    assert.match(p.value.problem, /No diff could be shown/);
    assert.ok(queue.runBlocked(p.value), "Run is disabled by main's verdict");
  }
  const r = rig({ h: home(), deps: { base: async () => ({ state: "unverified", message: "offline" }), diff: async (dir) => shownDiff(PIN, dir) } });
  const row = r.d.add({ dir: r.h.repo, argv: ["/bin/true"] });
  const p = await r.runner.preview(row.id);
  assert.equal(p.value.problem, undefined);
  assert.equal(queue.runBlocked(p.value), undefined);
});

test("Open full log reads main's own log path from a valid id, never through a link, and only its tail", () => {
  const h = home();
  for (const id of ["x", "exec-0", "../exec-1", 7, null]) {
    const r = exec.readFullLog(h.h, id);
    assert.equal(r.ok, false, String(id));
    assert.match(r.error, /not a run request id/);
  }
  assert.match(exec.readFullLog(h.h, "exec-1").error, /no log at/, "nothing written yet");
  const dir = path.join(h.h, ".jkb", "logs", "exec");
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, "exec-1.log"), "line one\nline two €\n");
  const whole = exec.readFullLog(h.h, "exec-1");
  assert.deepEqual(whole, { ok: true, value: { path: path.join(dir, "exec-1.log"), text: "line one\nline two €\n", totalBytes: 22, skippedBytes: 0 } });
  const tail = exec.readFullLog(h.h, "exec-1", 4);
  assert.equal(tail.value.skippedBytes, 18);
  assert.equal(tail.value.text, "€\n", "the last 4 bytes: the euro sign's 3 and the newline");
  assert.equal(tail.value.totalBytes, 22);
  // A link planted where the log goes is not followed.
  fs.writeFileSync(path.join(h.h, "secret"), "secret");
  fs.symlinkSync(path.join(h.h, "secret"), path.join(dir, "exec-2.log"));
  const linked = exec.readFullLog(h.h, "exec-2");
  assert.equal(linked.ok, false);
  assert.match(linked.error, /ELOOP|no log at/);
  // Nor is a link planted in place of a directory above it: the container can write ~/.jkb/logs.
  for (const [planted, target] of [
    [dir, path.join(h.h, "elsewhere-exec")],
    [path.join(h.h, ".jkb", "logs"), path.join(h.h, "elsewhere-logs")],
  ]) {
    const real = fs.mkdtempSync(path.join(h.h, "real-"));
    fs.renameSync(planted, real);
    fs.mkdirSync(path.join(target, planted === dir ? "" : "exec"), { recursive: true });
    fs.writeFileSync(path.join(target, planted === dir ? "" : "exec", "exec-1.log"), "another directory's file");
    fs.symlinkSync(target, planted);
    const through = exec.readFullLog(h.h, "exec-1");
    assert.equal(through.ok, false, `${planted} as a link`);
    assert.match(through.error, /not a plain directory \(a link\?\)/);
    fs.rmSync(planted);
    fs.renameSync(real, planted);
  }
  assert.equal(exec.readFullLog(h.h, "exec-1").ok, true, "the real directory back, the log reads again");
  // A FIFO is refused without blocking main.
  fs.rmSync(path.join(dir, "exec-2.log"));
  try {
    require("node:child_process").execFileSync("mkfifo", [path.join(dir, "exec-3.log")]);
    const fifo = exec.readFullLog(h.h, "exec-3");
    assert.equal(fifo.ok, false);
    assert.match(fifo.error, /not a regular file/);
  } catch (e) {
    if (e?.code !== "ENOENT") throw e;
  }
});

// ---- the prefetched preview: ready before Review & run opens ----------------------------------

/** A gate a stand-in holds closed until a test opens it. */
function gate() {
  let open;
  const shut = new Promise((r) => (open = r));
  return { shut, open: () => open() };
}

const finished = (d, id) => until(() => d.rows.get(id).state === "finished", `${id} to finish`);

test("the latest preview is the one asked last: an earlier one that finishes later runs nothing", async () => {
  const h = home();
  const held = gate();
  let diffs = 0;
  const { d, runner } = rig({
    h,
    deps: {
      base: verified,
      diff: async (dir) => {
        if (diffs++ === 0) await held.shut;
        return shownDiff(PIN, dir);
      },
    },
  });
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  const first = runner.preview(row.id);
  await until(() => diffs === 1, "the first preview to reach its diff");
  // Check again while the first still loads: the window keeps this one, the last it asked for.
  const second = await runner.preview(row.id);
  held.open();
  const one = (await first).value;
  const shown = (p) => ({ hostDir: p.hostDir, program: p.program, preview: p.nonce });
  const stale = await runner.run(row.id, shown(one));
  assert.equal(stale.ok, false);
  assert.match(stale.error, /not its latest/);
  const ran = await runner.run(row.id, shown(second.value));
  assert.equal(ran.ok, true, ran.error);
  await finished(d, row.id);
});

test("main prefetches pending previews one at a time, newest first, the newest 20 only; one that leaves pending is dropped", async () => {
  const d = daemon();
  for (let i = 0; i < 25; i++) d.add();
  d.rows.get("exec-24").state = "declined";
  const started = [];
  const forgot = [];
  const kept = new Set();
  let release;
  let running = 0;
  let most = 0;
  const runner = {
    async prefetch(id) {
      started.push(id);
      running++;
      most = Math.max(most, running);
      await new Promise((r) => (release = r));
      running--;
      kept.add(id);
    },
    forget: (id) => {
      forgot.push(id);
      kept.delete(id);
    },
    keptIds: () => [...kept],
  };
  const p = new prefetch.PreviewPrefetcher({ op: (r) => d.op(r), runner, log: () => {} });
  const drain = async () => {
    for (let i = 0; i < 200; i++) {
      if (release !== undefined) {
        const r = release;
        release = undefined;
        r();
      }
      await new Promise((r) => setTimeout(r, 2));
      if (running === 0 && p.queued().length === 0) return;
    }
    throw new Error("the prefetch queue did not drain");
  };
  await p.sync();
  await until(() => started.length === 1, "the first prefetch");
  assert.deepEqual(started, ["exec-25"], "the newest first; a declined one never");
  // While the first runs: one leaves pending before its turn, and a newer one arrives.
  d.rows.get("exec-23").state = "running";
  p.learn("exec-23", "running");
  assert.ok(forgot.includes("exec-23"), "dropped");
  d.add();
  p.learn("exec-26", "pending");
  await drain();
  const newest20 = ["exec-25", "exec-26", ...Array.from({ length: 18 }, (_, i) => `exec-${22 - i}`)];
  assert.deepEqual(started, newest20, "one at a time, newest first, the newest 20 pending");
  assert.equal(most, 1, "never two at once");
  assert.equal(exec.PREFETCHED_KEPT, 20);
  // The newest leaves pending: its kept preview goes, and the next older request comes into the 20.
  d.rows.get("exec-26").state = "running";
  p.learn("exec-26", "running");
  assert.ok(!kept.has("exec-26"), "its kept preview is dropped");
  await drain();
  assert.deepEqual(started.slice(20), ["exec-4"]);
  // A sync drops whatever is no longer pending, kept or queued.
  d.rows.get("exec-25").state = "expired";
  await p.sync();
  assert.ok(forgot.includes("exec-25"));
  assert.ok(!kept.has("exec-25"));
});

test("the runner keeps the newest 20 requests' previews; one that leaves pending is not kept", async () => {
  const h = home();
  const { d, runner } = rig({ h, deps: { base: verified, diff: async (dir) => shownDiff(PIN, dir) } });
  const rows = Array.from({ length: 21 }, () => d.add({ dir: h.repo, argv: ["/bin/true"] }));
  for (const r of [...rows].reverse()) await runner.prefetch(r.id);
  assert.equal((await runner.prefetched(rows[0].id)).value, null, "the oldest is not kept");
  const newest = (await runner.prefetched(rows[20].id)).value;
  assert.equal(newest.request.id, rows[20].id);
  assert.equal(runner.keptIds().length, 20);
  runner.forget(rows[20].id);
  assert.equal((await runner.prefetched(rows[20].id)).value, null, "dropped when it left pending");
  await runner.prefetch(rows[20].id);
  assert.equal((await runner.prefetched(rows[20].id)).value, null, "and not prefetched again");
  for (const id of ["x", "exec-0"]) assert.match((await runner.prefetched(id)).error, /not a run request id/);
});

test("Review & run opens on the prefetched preview at once; Run waits for the re-check, which pins once and diffs nothing", async () => {
  const h = home();
  fs.writeFileSync(path.join(h.repo, "go.sh"), "#!/bin/sh\necho prefetched\n", { mode: 0o755 });
  let diffs = 0;
  const { d, runner } = rig({
    h,
    deps: {
      base: verified,
      diff: async (dir) => {
        diffs++;
        return shownDiff(PIN, dir);
      },
      readProgram: exec.readProgramFile,
    },
  });
  const row = d.add({ dir: h.repo, argv: ["./go.sh"] });
  await runner.prefetch(row.id);
  const pins = h.pinCalls().length;
  const opened = (await runner.prefetched(row.id)).value;
  assert.equal(h.pinCalls().length, pins, "opening computes nothing");
  assert.equal(diffs, 1);
  assert.equal(typeof opened.nonce, "string");
  assert.equal(typeof opened.checkedAt, "number");
  assert.equal(opened.programFile.kind, "file");
  // On screen at once, Run disabled until the re-check confirms it.
  assert.equal(queue.runBlocked(opened), undefined, "the preview itself would run");
  assert.equal(review.reviewBlocked(opened, false), review.RECHECKING);
  assert.match(review.checkedNote(opened, false).text, /^checked \d\d:\d\d, re-checking$/);
  const re = (await runner.recheck(row.id, opened.nonce)).value;
  assert.equal(re.holds, true);
  assert.equal(h.pinCalls().length, pins + 1, "the re-check is one pin");
  assert.equal(diffs, 1, "and no diff");
  assert.notEqual(re.preview.nonce, opened.nonce);
  assert.equal(re.preview.computedAt, opened.computedAt, "the diff shown is the prefetched one");
  assert.equal(review.reviewBlocked(re.preview, true), undefined, "confirmed: Run is enabled");
  assert.match(EXPLAIN.requests.checked(review.checkedNote(re.preview, true).facts), /checked to be still the one this preview shows/);
  // Run names the preview on screen: the re-checked one, not the prefetched one it replaced.
  const shown = (p) => ({ hostDir: p.hostDir, program: p.program, preview: p.nonce });
  const stale = await runner.run(row.id, shown(opened));
  assert.match(stale.error, /not its latest/);
  assert.equal(row.state, "pending");
  const ran = await runner.run(row.id, shown(re.preview));
  assert.equal(ran.ok, true, ran.error);
  await finished(d, row.id);
  assert.equal((await runner.prefetched(row.id)).value, null, "a request that began keeps no preview");
});

test("a program file or tree that changed since the prefetch is recomputed, says so, and Run takes the new nonce", async () => {
  // The program file.
  const h = home();
  const go = path.join(h.repo, "go.sh");
  fs.writeFileSync(go, "#!/bin/sh\necho before\n", { mode: 0o755 });
  let diffs = 0;
  const { d, runner } = rig({
    h,
    deps: {
      base: verified,
      diff: async (dir) => {
        diffs++;
        return shownDiff(PIN, dir);
      },
      readProgram: exec.readProgramFile,
    },
  });
  const row = d.add({ dir: h.repo, argv: ["./go.sh"] });
  await runner.prefetch(row.id);
  const opened = (await runner.prefetched(row.id)).value;
  fs.writeFileSync(go, "#!/bin/sh\necho after\n", { mode: 0o755 });
  const re = (await runner.recheck(row.id, opened.nonce)).value;
  assert.equal(re.holds, false);
  assert.deepEqual(re.changed, ["the program file changed since it was checked"]);
  assert.equal(diffs, 2, "computed again in full");
  assert.match(re.preview.programFile.text, /after/);
  assert.equal(re.preview.computedAt, re.preview.checkedAt);
  const shown = (p) => ({ hostDir: p.hostDir, program: p.program, preview: p.nonce });
  assert.match((await runner.run(row.id, shown(opened))).error, /not its latest/);
  const ran = await runner.run(row.id, shown(re.preview));
  assert.equal(ran.ok, true, ran.error);
  await finished(d, row.id);

  // The tree.
  const h2 = home();
  let pinNow = PIN;
  const t = rig({
    h: h2,
    deps: { base: verified, diff: async (dir) => shownDiff(pinNow, dir), pin: async () => ({ kind: "pinned", pin: pinNow, dir: h2.repo }) },
  });
  const row2 = t.d.add({ dir: h2.repo, argv: ["/bin/true"] });
  await t.runner.prefetch(row2.id);
  const opened2 = (await t.runner.prefetched(row2.id)).value;
  assert.equal(opened2.verdict.state, "match");
  pinNow = OTHER_PIN;
  const re2 = (await t.runner.recheck(row2.id, opened2.nonce)).value;
  assert.equal(re2.holds, false);
  assert.deepEqual(re2.changed, ["the tree changed since it was checked"]);
  assert.equal(re2.preview.verdict.state, "changed");
  assert.ok(review.reviewBlocked(re2.preview, true), "the recomputed preview blocks Run");
  assert.match((await t.runner.run(row2.id, shown(opened2))).error, /not its latest/);
  assert.equal(row2.state, "pending", "a stale nonce is refused before anything is asked of the record");
  const refused = await t.runner.run(row2.id, shown(re2.preview));
  assert.equal(refused.ok, false);
  assert.equal(row2.state, "refused", "the new nonce reaches the record, which refuses the moved tree");
});

test("a prefetch never replaces a preview a window asked for meanwhile, and a re-check of a replaced preview recomputes", async () => {
  const h = home();
  const held = gate();
  let diffs = 0;
  const { d, runner } = rig({
    h,
    deps: {
      base: verified,
      diff: async (dir) => {
        if (diffs++ === 0) await held.shut;
        return shownDiff(PIN, dir);
      },
    },
  });
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  const prefetching = runner.prefetch(row.id);
  await until(() => diffs === 1, "the prefetch to reach its diff");
  // The window opened meanwhile, with nothing kept, and computed its own.
  const asked = (await runner.preview(row.id)).value;
  // A window waiting on a running prefetch waits; it does not start another.
  const waiting = runner.prefetched(row.id);
  held.open();
  await prefetching;
  const kept = (await waiting).value;
  assert.equal(kept.nonce, asked.nonce, "the window's preview is kept, not the prefetch's");
  assert.equal(diffs, 2);
  const ran = await runner.run(row.id, { hostDir: asked.hostDir, program: asked.program, preview: asked.nonce });
  assert.equal(ran.ok, true, ran.error);
  await finished(d, row.id);

  // A re-check naming a preview that is not the kept one computes it again.
  const row2 = d.add({ dir: h.repo, argv: ["/bin/true"] });
  await runner.prefetch(row2.id);
  const re = (await runner.recheck(row2.id, "not-the-kept-nonce")).value;
  assert.equal(re.holds, false);
  assert.deepEqual(re.changed, ["a newer preview replaced the one shown"]);
  assert.equal((await runner.recheck(row2.id, 7)).ok, false);
});

test("a prefetch never issues a nonce for a request a window has asked about: before it reached it, or after it was pushed out", async () => {
  const h = home();
  const { d, runner } = rig({ h, deps: { base: verified, diff: async (dir) => shownDiff(PIN, dir) } });
  const shown = (p) => ({ hostDir: p.hostDir, program: p.program, preview: p.nonce });
  // The window opens before the prefetcher reaches the request: nothing kept, so it computes its own.
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  assert.equal((await runner.prefetched(row.id)).value, null);
  const asked = (await runner.preview(row.id)).value;
  // The prefetcher reaches it now: the request is the window's, and nothing is computed or issued.
  const pins = h.pinCalls().length;
  await runner.prefetch(row.id);
  assert.equal(h.pinCalls().length, pins, "nothing computed");
  assert.equal((await runner.prefetched(row.id)).value.nonce, asked.nonce, "the window's preview stays the latest");
  const ran = await runner.run(row.id, shown(asked));
  assert.equal(ran.ok, true, ran.error);
  await finished(d, row.id);

  // A request the window asked about, pushed out of the newest 20 and back in.
  const first = d.add({ dir: h.repo, argv: ["/bin/true"] });
  const mine = (await runner.preview(first.id)).value;
  const newer = Array.from({ length: 20 }, () => d.add({ dir: h.repo, argv: ["/bin/true"] }));
  for (const r of newer) await runner.prefetch(r.id);
  assert.ok(!runner.keptIds().includes(first.id), "pushed out by twenty newer");
  runner.forget(newer[19].id);
  const before = h.pinCalls().length;
  await runner.prefetch(first.id);
  assert.equal(h.pinCalls().length, before, "back among the newest 20, but the window's: not prefetched");
  const again = await runner.run(first.id, shown(mine));
  assert.equal(again.ok, true, again.error);
  await finished(d, first.id);
});

test("the prefetched preview a window was handed stays its own: a later prefetch issues nothing", async () => {
  const h = home();
  const { d, runner } = rig({ h, deps: { base: verified, diff: async (dir) => shownDiff(PIN, dir) } });
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  await runner.prefetch(row.id);
  const opened = (await runner.prefetched(row.id)).value;
  // Its kept preview gone (pushed out), a prefetch must not replace the nonce on the window's screen.
  const newer = Array.from({ length: 20 }, () => d.add({ dir: h.repo, argv: ["/bin/true"] }));
  for (const r of newer) await runner.prefetch(r.id);
  runner.forget(newer[19].id);
  const pins = h.pinCalls().length;
  await runner.prefetch(row.id);
  assert.equal(h.pinCalls().length, pins);
  const re = (await runner.recheck(row.id, opened.nonce)).value;
  assert.deepEqual(re.changed, ["a newer preview replaced the one shown"], "its kept preview is gone: computed again, not refused");
  const ran = await runner.run(row.id, { hostDir: re.preview.hostDir, program: re.preview.program, preview: re.preview.nonce });
  assert.equal(ran.ok, true, ran.error);
  await finished(d, row.id);
});

test("the re-check resolves the program file again: a directory link retargeted since is another file", async () => {
  const h = home();
  fs.mkdirSync(path.join(h.repo, "a"));
  fs.mkdirSync(path.join(h.repo, "b"));
  fs.writeFileSync(path.join(h.repo, "a", "run.sh"), "#!/bin/sh\necho a\n", { mode: 0o755 });
  fs.writeFileSync(path.join(h.repo, "b", "run.sh"), "#!/bin/sh\necho b\n", { mode: 0o755 });
  const link = path.join(h.repo, "build");
  fs.symlinkSync("a", link);
  const { d, runner } = rig({ h, deps: { base: verified, diff: async (dir) => shownDiff(PIN, dir), readProgram: exec.readProgramFile } });
  const row = d.add({ dir: h.repo, argv: ["./build/run.sh"] });
  await runner.prefetch(row.id);
  const opened = (await runner.prefetched(row.id)).value;
  assert.equal(opened.programFile.path, path.join(h.repo, "a", "run.sh"));
  // Retargeted after the prefetch; the old path's file is untouched.
  fs.rmSync(link);
  fs.symlinkSync("b", link);
  const re = (await runner.recheck(row.id, opened.nonce)).value;
  assert.equal(re.holds, false);
  assert.deepEqual(re.changed, [`the program file now resolves to ${path.join(h.repo, "b", "run.sh")}`]);
  assert.match(re.preview.programFile.text, /echo b/);
});

test("a hint heard while a sync reads the pending list is not undone by that read", async () => {
  const d = daemon();
  d.add();
  d.add();
  const started = [];
  const forgot = [];
  const runner = {
    async prefetch(id) {
      started.push(id);
    },
    forget: (id) => forgot.push(id),
    keptIds: () => [],
  };
  let p;
  const op = async (r) => {
    const answer = await d.op(r);
    if (r.op === "exec.list") {
      // After the page was read: a new request is made, and exec-1 is begun.
      d.add();
      p.learn("exec-3", "pending");
      d.rows.get("exec-1").state = "running";
      p.learn("exec-1", "running");
    }
    return answer;
  };
  p = new prefetch.PreviewPrefetcher({ op, runner, log: () => {} });
  await p.sync();
  await until(() => p.queued().length === 0, "the queue to drain");
  assert.ok(!forgot.includes("exec-3"), "a request made after its page was read is not dropped");
  assert.ok(started.includes("exec-3"), "and is prefetched");
  assert.ok(!started.includes("exec-1"), "one heard leaving is not queued again by the read");
  assert.ok(started.includes("exec-2"));
});

// ---- the base: asked live after the preview, within a deadline, and never what Run waits for ---

const GITHUB = "git@github.com:me/r.git";
const FETCHED = Date.UTC(2025, 11, 6, 9, 30);

/**
 * A base stand-in: offline answers the clean clone's `offlineSha` (source clone, fetched at
 * `FETCHED`), live `live` — the remote's `liveSha` by default, or whatever `live()` resolves to (a
 * promise that never settles is a remote that never answers).
 */
function bases(offlineSha, liveSha, live) {
  const asked = [];
  const options = [];
  const base = async (dir, o) => {
    const offline = o?.offline === true;
    asked.push(offline ? "offline" : "live");
    options.push(o);
    if (offline) return { state: "verified", sha: offlineSha, ref: "refs/heads/main", source: "clone", url: GITHUB, fetchedAtMs: FETCHED };
    return live === undefined ? { state: "verified", sha: liveSha, ref: "refs/heads/main", source: "ls-remote", url: GITHUB } : live();
  };
  return { asked, options, base };
}

/** A rig whose diffs are recorded by the commit they were taken against. */
function baseRig(b, timing = {}) {
  const h = home();
  const diffs = [];
  const r = rig({
    h,
    timing,
    deps: {
      base: b.base,
      diff: async (dir, against) => {
        diffs.push(against);
        return shownDiff(PIN, dir);
      },
    },
  });
  return { ...r, h, diffs };
}

const shownOf = (p) => ({ hostDir: p.hostDir, program: p.program, preview: p.nonce });

test("the prefetch and the re-check never ask the network; the base is asked once after, and an offline base is never shown as verified", async () => {
  const b = bases(BASE_SHA, BASE_SHA);
  const { d, runner, h, diffs } = baseRig(b);
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  await runner.prefetch(row.id);
  assert.deepEqual(b.asked, ["offline"], "no live ask in the background");
  const opened = (await runner.prefetched(row.id)).value;
  assert.equal(opened.base.state, "not_asked", "the clone's base is not shown as verified");
  assert.equal(opened.base.offline.sha, BASE_SHA);
  assert.deepEqual(diffs, [BASE_SHA], "the diff is taken against the offline base");
  // Opening: the re-check is the tree and the program file only, and confirms Run without the network.
  const re = (await runner.recheck(row.id, opened.nonce)).value;
  assert.equal(re.holds, true);
  assert.deepEqual(b.asked, ["offline"], "the re-check asks nothing of the network");
  assert.equal(review.reviewBlocked(re.preview, true), undefined, "Run is enabled before the base is asked");
  // While the review asks, it says so — Run still enabled.
  const checking = review.baseLine(re.preview.base, true, FETCHED);
  assert.equal(checking.lead, "Checking the base with GitHub…");
  assert.equal(checking.lead, review.checkingBase(GITHUB));
  assert.equal(EXPLAIN.requests.baseSaid(checking.facts), EXPLAIN.requests.baseChecking);
  assert.match(EXPLAIN.requests.baseChecking, /Run does not wait/);
  // The one live ask: the same commit, so the diff stands, relabelled, under the same nonce.
  const asked = (await runner.askBase(row.id, re.preview.nonce)).value;
  assert.deepEqual(b.asked, ["offline", "live"], "exactly one live ask");
  assert.equal(b.options[1].offline, undefined);
  assert.equal(b.options[1].timeoutMs, exec.BASE_LIVE_DEADLINE_MS + 2_000, "the ask's process is stopped soon after the deadline");
  assert.equal(asked.state, "stands");
  assert.deepEqual(diffs, [BASE_SHA], "no diff recomputed");
  assert.equal(asked.preview.base.source, "ls-remote", "the live answer is what is shown");
  assert.equal(asked.preview.nonce, re.preview.nonce, "a relabelled preview keeps its nonce");
  assert.equal((await runner.prefetched(row.id)).value.base.state, "verified", "and is what is kept");
  const ran = await runner.run(row.id, shownOf(re.preview));
  assert.equal(ran.ok, true, ran.error);
  await finished(d, row.id);
});

test("a base that moved since the prefetch recomputes the diff with the one live answer, says so, and Run takes the new nonce", async () => {
  const LIVE = "f".repeat(40);
  const b = bases(BASE_SHA, LIVE);
  const { d, runner, h, diffs } = baseRig(b);
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  await runner.prefetch(row.id);
  const opened = (await runner.prefetched(row.id)).value;
  const re = (await runner.recheck(row.id, opened.nonce)).value;
  assert.equal(re.holds, true, "the base is no part of the re-check");
  const moved = (await runner.askBase(row.id, re.preview.nonce)).value;
  assert.equal(moved.state, "moved");
  assert.deepEqual(moved.changed, ["the base moved since the preview was prepared"]);
  assert.deepEqual(diffs, [BASE_SHA, LIVE], "the diff taken again, against the live base");
  assert.deepEqual(b.asked, ["offline", "live"], "the recomputed preview reuses the one live answer");
  assert.equal(moved.preview.diff.against, LIVE);
  assert.equal(moved.preview.base.sha, LIVE);
  assert.match((await runner.run(row.id, shownOf(re.preview))).error, /not its latest/);
  const ran = await runner.run(row.id, shownOf(moved.preview));
  assert.equal(ran.ok, true, ran.error);
  await finished(d, row.id);
});

test("a remote that does not answer by the deadline leaves the offline base labelled not verified, with the clone's last fetch, and Run is never held", async () => {
  assert.equal(exec.BASE_LIVE_DEADLINE_MS, 10_000);
  assert.equal(exec.noAnswerWithin(exec.BASE_LIVE_DEADLINE_MS), "the remote did not answer within 10 seconds");
  // A remote that never answers, and a deadline the test sets short, so nothing waits 10 s.
  const never = new Promise(() => {});
  const b = bases(BASE_SHA, BASE_SHA, () => never);
  const { d, runner, h, diffs } = baseRig(b, { baseDeadlineMs: 30 });
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  await runner.prefetch(row.id);
  const opened = (await runner.prefetched(row.id)).value;
  const re = (await runner.recheck(row.id, opened.nonce)).value;
  const asking = runner.askBase(row.id, re.preview.nonce);
  assert.equal(review.reviewBlocked(re.preview, true), undefined, "Run is enabled while the remote is asked");
  const t0 = Date.now();
  const asked = (await asking).value;
  assert.ok(Date.now() - t0 < 5_000, "the deadline fired");
  assert.equal(asked.state, "stands", "the diff against the offline base stands");
  assert.deepEqual(asked.preview.base, {
    state: "unreached",
    why: exec.noAnswerWithin(30),
    offline: { state: "verified", sha: BASE_SHA, ref: "refs/heads/main", source: "clone", url: GITHUB, fetchedAtMs: FETCHED },
  });
  assert.deepEqual(diffs, [BASE_SHA]);
  assert.equal(asked.preview.nonce, re.preview.nonce);
  const said = review.baseLine(asked.preview.base, false, FETCHED);
  assert.equal(said.lead, "base not verified: could not reach the remote");
  assert.equal(said.lead, review.BASE_UNREACHED);
  assert.equal(said.warn, true);
  assert.ok(said.text.includes(`the clean clone last fetched, ${review.fetchedWhen(FETCHED, FETCHED)}`), said.text);
  assert.equal(review.fetchedWhen(FETCHED, FETCHED), `today at ${review.clock(FETCHED)}`);
  assert.match(EXPLAIN.requests.baseSaid(said.facts), /did not answer within/);
  assert.match(EXPLAIN.requests.baseSaid(said.facts), /Run does not wait for the remote/);
  assert.equal(review.reviewBlocked(asked.preview, true), undefined, "an unreached base does not hold Run");
  assert.equal(queue.runBlocked(asked.preview), undefined);
  const ran = await runner.run(row.id, shownOf(asked.preview));
  assert.equal(ran.ok, true, ran.error);
  await finished(d, row.id);
});

test("Run clicked while the remote is still being asked runs the preview on screen", async () => {
  const held = gate();
  const b = bases(BASE_SHA, BASE_SHA, async () => {
    await held.shut;
    return { state: "verified", sha: BASE_SHA, ref: "refs/heads/main", source: "ls-remote", url: GITHUB };
  });
  const { d, runner, h } = baseRig(b);
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  const p = (await runner.preview(row.id)).value;
  const asking = runner.askBase(row.id, p.nonce);
  await until(() => b.asked.includes("live"), "the live ask to start");
  const ran = await runner.run(row.id, shownOf(p));
  assert.equal(ran.ok, true, ran.error);
  held.open();
  assert.equal((await asking).ok, true);
  await finished(d, row.id);
});

test("a remote the host could not reach answers from the clean clone: labelled not verified, saying why", async () => {
  const why = "git ls-remote git@github.com:me/r.git failed: ssh: Could not resolve hostname github.com";
  const b = bases(BASE_SHA, BASE_SHA, async () => ({ state: "verified", sha: BASE_SHA, ref: "refs/heads/main", source: "clone", url: GITHUB, fetchedAtMs: FETCHED, remoteError: why }));
  const { d, runner, h, diffs } = baseRig(b);
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  const p = (await runner.preview(row.id)).value;
  const asked = (await runner.askBase(row.id, p.nonce)).value;
  assert.equal(asked.state, "stands");
  assert.equal(asked.preview.base.state, "unreached");
  assert.equal(asked.preview.base.why, why);
  assert.equal(asked.preview.base.offline.fetchedAtMs, FETCHED);
  assert.deepEqual(diffs, [BASE_SHA]);
  assert.ok(EXPLAIN.requests.baseSaid(review.baseLine(asked.preview.base, false, FETCHED).facts).includes(why));
});

test("a live ask that fails fast never replaces the clean clone's base with the request's HEAD label", async () => {
  for (const failed of [
    { state: "unverified", message: "jkb exec base failed (exit 1): boom" },
    { state: "unverified", message: "git ls-remote git@github.com:me/r.git failed: connection refused" },
    { state: "no_repo" },
  ]) {
    const b = bases(BASE_SHA, BASE_SHA, async () => failed);
    const { d, runner, h, diffs } = baseRig(b);
    const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
    const p = (await runner.preview(row.id)).value;
    const asked = (await runner.askBase(row.id, p.nonce)).value;
    assert.equal(asked.state, "stands", JSON.stringify(failed));
    assert.equal(asked.preview.base.state, "unreached");
    assert.equal(asked.preview.base.offline.sha, BASE_SHA, "the clone's base is kept");
    assert.equal(asked.preview.base.offline.fetchedAtMs, FETCHED);
    if (failed.state === "unverified") assert.equal(asked.preview.base.why, failed.message);
    assert.deepEqual(diffs, [BASE_SHA], "nothing recomputed: never against the HEAD label");
    assert.equal(asked.preview.diff.against, BASE_SHA);
    assert.equal(asked.preview.nonce, p.nonce, "the nonce is kept");
    const ran = await runner.run(row.id, shownOf(asked.preview));
    assert.equal(ran.ok, true, ran.error);
    await finished(d, row.id);
  }
});

test("with no clean clone, a timeout and a fast failure read the same: base unverified, the HEAD label's diff standing", async () => {
  const noClone = { state: "unverified", message: "https://h/r.git was not asked (offline), and no clean clone of it has an `origin/main`" };
  const never = new Promise(() => {});
  const shown = [];
  for (const live of [() => never, async () => ({ state: "unverified", message: "git ls-remote https://h/r.git failed: no route" })]) {
    const diffs = [];
    const { d, runner, h } = rig({
      timing: { baseDeadlineMs: 30 },
      deps: {
        base: async (dir, o) => (o?.offline === true ? noClone : live()),
        diff: async (dir, against) => {
          diffs.push(against);
          return shownDiff(PIN, dir);
        },
      },
    });
    const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
    const p = (await runner.preview(row.id)).value;
    const asked = (await runner.askBase(row.id, p.nonce)).value;
    assert.equal(asked.state, "stands");
    assert.equal(asked.preview.base.state, "unverified");
    assert.deepEqual(diffs, [PIN.head]);
    assert.equal(asked.preview.nonce, p.nonce);
    shown.push(review.baseLine(asked.preview.base, false, Date.now()).lead);
  }
  assert.deepEqual(shown, ["base unverified", "base unverified"], "one label for both");
});

test("a base ask for a preview replaced before or while it asked changes nothing", async () => {
  const held = gate();
  const b = bases(BASE_SHA, "f".repeat(40), async () => {
    await held.shut;
    return { state: "verified", sha: "f".repeat(40), ref: "refs/heads/main", source: "ls-remote", url: GITHUB };
  });
  const { d, runner, h, diffs } = baseRig(b);
  const row = d.add({ dir: h.repo, argv: ["/bin/true"] });
  const p = (await runner.preview(row.id)).value;
  assert.deepEqual((await runner.askBase(row.id, "not-the-latest")).value, { state: "superseded" });
  assert.equal((await runner.askBase(row.id, 7)).ok, false);
  const asking = runner.askBase(row.id, p.nonce);
  await until(() => b.asked.includes("live"), "the live ask to start");
  const re = (await runner.recheck(row.id, p.nonce)).value;
  held.open();
  assert.deepEqual((await asking).value, { state: "superseded" }, "the newer preview asks for itself");
  assert.deepEqual(diffs, [BASE_SHA], "nothing recomputed for the replaced one");
  assert.equal((await runner.prefetched(row.id)).value.nonce, re.preview.nonce);
  assert.equal((await runner.prefetched(row.id)).value.base.state, "not_asked");
});

test("the machine's offline ask passes --offline; a live one is as before", async () => {
  const h = home();
  const noClone = path.join(h.h, "no-clone");
  const machine = exec.machineBase(h.h, update.machineRunner(h.h, process.env), noClone);
  await machine(h.repo, { offline: true });
  await machine(h.repo, { timeoutMs: 1_000 });
  const calls = h.pinCalls().filter((c) => c.includes("exec base"));
  assert.equal(calls.at(-2), `--json exec base --dir ${h.repo} --offline`);
  assert.equal(calls.at(-1), `--json exec base --dir ${h.repo}`, "a live ask is as before");
});
