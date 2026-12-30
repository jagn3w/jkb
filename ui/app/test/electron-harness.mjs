//! What every Electron smoke shares (D53.2): finding the binary, the skip and where a skip is a
//! failure, the one launch (a fixed window), a death reported with its reason and crash dumps,
//! screenshots, and quitting the app within a bound. The smokes (smoke, lifecycle, requests, tasks,
//! history-lanes, layout, morph, find) use it; smoke-required.test.mjs pins the skip for each of them, that no
//! other file launches Electron, and that they run one at a time; electron-death.test.mjs pins the
//! death report.
//
// The smokes need the Electron binary. The dev container's image carries one, root-owned and
// checksum-pinned, named by JKB_ELECTRON_BINARY; elsewhere it is the one `pnpm install` downloads from
// GitHub releases — unreachable from the agent sandbox, where installs run with
// ELECTRON_SKIP_BINARY_DOWNLOAD=1. Without one, with one whose version is not the installed
// `electron` package's, or without a display on Linux, they SKIP and say why. Where a smoke must run —
// CI and the landing gate set JKB_REQUIRE_ELECTRON_SMOKE=1 — a reason to skip is a failure instead, so
// a runner that lost its binary or its display cannot pass green without having run any of it.
// They run against `out/`, so `pnpm run build` comes first (as in check.sh, ui-gate.sh and CI).

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { afterEach, beforeEach } from "node:test";

import { _electron as electron } from "playwright-core";

export const appDir = path.join(import.meta.dirname, "..");
export const mainEntry = path.join(appDir, "out", "main", "index.js");

/** The window every smoke draws in: its content size, at scale factor 1. */
export const WINDOW = { width: 1440, height: 900 };

const electronPkg = () => path.dirname(createRequire(import.meta.url).resolve("electron/package.json"));

/** The installed `electron` package's version. */
function packageVersion() {
  try {
    return JSON.parse(fs.readFileSync(path.join(electronPkg(), "package.json"), "utf8")).version;
  } catch {
    return undefined;
  }
}

/** A binary's version, from the `version` file of the dist it sits in. */
function distVersion(binary) {
  try {
    return fs.readFileSync(path.join(path.dirname(binary), "version"), "utf8").trim().replace(/^v/, "");
  } catch {
    return undefined;
  }
}

const executable = (p) => {
  try {
    fs.accessSync(p, fs.constants.X_OK);
    return fs.statSync(p).isFile();
  } catch {
    return false;
  }
};

/**
 * The Electron binary: the image's (JKB_ELECTRON_BINARY) when set and executable, else the one the
 * install script fetched, found the way the `electron` package finds it (`path.txt`, under `dist/` or
 * ELECTRON_OVERRIDE_DIST_PATH) — but without `require("electron")`, which, when the binary is
 * missing, tries to download it there and then.
 */
function electronBinary() {
  const image = process.env.JKB_ELECTRON_BINARY;
  if (image && executable(image)) return image;
  let pkg;
  try {
    pkg = electronPkg();
  } catch {
    return undefined;
  }
  const pathFile = path.join(pkg, "path.txt");
  if (!fs.existsSync(pathFile)) return undefined;
  const dist = process.env.ELECTRON_OVERRIDE_DIST_PATH || path.join(pkg, "dist");
  const binary = path.join(dist, fs.readFileSync(pathFile, "utf8"));
  return fs.existsSync(binary) ? binary : undefined;
}

export const binary = electronBinary();

/** Why the smoke cannot run here, or `undefined` when it can. */
function skipReason() {
  if (binary === undefined) {
    return "no Electron binary; install without ELECTRON_SKIP_BINARY_DOWNLOAD (or set JKB_ELECTRON_BINARY) to run the Electron smoke";
  }
  const want = packageVersion();
  const have = distVersion(binary);
  if (want !== undefined && have !== undefined && want !== have) {
    return `the Electron binary is ${have} and the installed electron package is ${want}; rebuild the container from the kit, or reinstall`;
  }
  if (process.platform === "linux" && !process.env.DISPLAY && !process.env.WAYLAND_DISPLAY) {
    return "no display on Linux; run under a display (scripts/ui-gate.sh starts one) to run the Electron smoke";
  }
  return undefined;
}

/** Set where the smoke must run (CI, the landing gate): a reason to skip is then a failure. */
export const REQUIRE_VAR = "JKB_REQUIRE_ELECTRON_SMOKE";

/** What a smoke file prints when its tests will run: scripts/ui-gate.sh counts these lines. */
export const RUNNING_MARK = "# Electron smoke running: ";

/**
 * Why this file's smoke cannot run, or `undefined` when it can: pass it as each test's `skip`.
 * Where the smoke is required, a reason is registered as a failing test; otherwise it is said.
 * When it can run, that is said too ({@link RUNNING_MARK} and the file's name), so the gate's
 * "Electron smokes: ran" line rests on smokes that started, never on the absence of a skip.
 */
export function smokeSkip() {
  const skip = skipReason();
  if (skip === undefined) {
    console.log(`${RUNNING_MARK}${path.basename(process.argv[1] ?? "unknown")}`);
  } else {
    if (process.env[REQUIRE_VAR] === "1") {
      test(`the Electron smoke runs (${REQUIRE_VAR}=1)`, () => {
        assert.fail(`${REQUIRE_VAR}=1, but the Electron smoke cannot run here: ${skip}`);
      });
    } else {
      console.log(`# Electron smoke skipped: ${skip}`);
    }
  }
  return skip;
}

// WHEN THE APP DIES, THE TEST IT DIED IN SAYS WHY, AND NO LATER TEST RUNS AGAINST IT. Measured
// 2026-12-21 in the land gate: a renderer crash or an Electron exit surfaced only as Playwright's
// "Target crashed" or "Target page, context or browser has been closed", then the same error in every
// later test of the file, all reusing the dead app, and nothing anywhere said why it died. So every
// launch is watched: the main process reports its `render-process-gone` and `child-process-gone`
// (reason and exit code) on stderr under GONE_TAG, Playwright's page `crash` and the process's exit
// are recorded, and the last lines Electron printed are kept. A death is printed when it happens;
// the test running then fails naming it, and every later test of the file fails at once with it
// instead of waiting on a dead app. The hooks are registered here, once per file that imports the
// harness (a hook registered inside `before` never runs), and do nothing until an app has died.

// EVERY SMOKE TEST IS BOUNDED BELOW THE FILE'S BUDGET, SO A STALL FAILS BY ITS OWN NAME. A test with
// no timeout of its own that hangs fails only as the file's "test timed out after 120000ms", naming no
// test (measured with a stand-in file, node 22.23.4). Measured 2026-12-24 under Xvfb: the slowest
// smoke test took 4.9 s on a 2x-oversubscribed container (lifecycle-smoke's first "no states or labels
// overlap", which absorbs the first `show`; 11 s once under heavier load), and a whole file 6-41 s.
// The bound is 45 s: about 9x the measured slowest, and above Playwright's own per-action default
// (PLAYWRIGHT_ACTION_MS, 30 s). It must be above it, not equal: the test's timer starts before the
// action's, so with equal bounds a stalled `waitFor` fails as a bare "test timed out" and loses
// Playwright's "waiting for locator(...)" call log. Above it, a stalled action reports Playwright's
// own error, and the bound catches what Playwright does not time out (`page.evaluate`,
// `app.evaluate`, mouse and keyboard). Either way the test marks the app stopped answering
// (`AppWatch.stalled`), so every later test of the file fails at once naming it instead of stalling
// as long again each, which would run into the file's 120 s. electron-death.test.mjs pins both
// orders; smoke-required.test.mjs holds every smoke's tests to the bound.

/** Playwright's default timeout for one action (`waitFor`, `click`, ...); no smoke changes it. */
export const PLAYWRIGHT_ACTION_MS = 30_000;
/** Each smoke test's own timeout: pass it as every `test(...)`'s `timeout`. */
export const SMOKE_TEST_MS = 45_000;

/** The prefix of the main process's report of a process gone, one JSON object per line on stderr. */
export const GONE_TAG = "[jkb-smoke-gone] ";
/** How many of the last lines Electron printed a death report carries. */
const TAIL_LINES = 30;
/** How long a first death report waits for the rest of what the dying app says. */
const SETTLE_MS = 1_000;

// A MAIN-PROCESS CRASH SAYS WHY ONLY IN A MINIDUMP. Measured in the same gate: Electron exited of
// SIGTRAP (Chromium's deliberate crash: a CHECK failure, or an allocator out of memory) with no
// renderer or child process gone first, so nothing it printed said why. Every launch therefore gets
// its own crash-dump directory under CRASH_DUMPS_ROOT, named to the app in JKB_APP_CRASH_DUMPS: the
// main process starts the crash reporter there, uploads off (src/main/crashDumps.ts). A death report
// names the dumps it finds there, or that there are none; a launch that quits with no dump leaves no
// directory behind. scripts/ui-gate.sh sets JKB_SMOKE_CRASH_DUMPS beside its log, so the gate keeps them.

/** Where every launch's crash-dump directory goes: the gate's, else one under the temp directory. */
export const CRASH_DUMPS_ROOT = process.env.JKB_SMOKE_CRASH_DUMPS || path.join(os.tmpdir(), "jkb-smoke-crash-dumps");
/** The variable the app's main process reads its crash-dump directory from (src/main/crashDumps.ts). */
const APP_DUMPS_VAR = "JKB_APP_CRASH_DUMPS";

/** Every minidump under `dir`, by path, or `[]`. */
export function dumpsIn(dir) {
  try {
    return fs
      .readdirSync(dir, { recursive: true, withFileTypes: true })
      .filter((e) => e.isFile() && e.name.endsWith(".dmp"))
      .map((e) => path.join(e.parentPath, e.name))
      .sort();
  } catch {
    return [];
  }
}

/** A process exit code past 128 is a signal's: name it. */
function exitWord(code) {
  if (typeof code !== "number") return `exit code ${code}`;
  const sig = code > 128 ? Object.entries(os.constants.signals).find(([, n]) => n === code - 128)?.[0] : undefined;
  return sig === undefined ? `exit code ${code}` : `exit code ${code} (${sig})`;
}

/**
 * One launched app's deaths: what died (`events`), the test it died in (`dead`), and what Electron
 * last printed (`tail`). Exported for its own test, which drives it with stand-ins; a smoke never
 * makes one, {@link watchApp} does.
 */
export class AppWatch {
  /** `dumps`: the launch's crash-dump directory, when it has one. */
  constructor(dumps) {
    this.dumps = dumps;
    this.events = [];
    this.tail = [];
    this.dead = undefined;
    this.quitting = false;
  }

  /** Read `stream` (a child's stdout or stderr) line by line as `source`. */
  read(stream, source) {
    let partial = "";
    stream?.on("data", (d) => {
      const lines = (partial + String(d)).split("\n");
      partial = lines.pop() ?? "";
      for (const line of lines) this.line(source, line);
    });
  }

  /** One line Electron printed: a report of a process gone, or a line for the tail. */
  line(source, text) {
    if (text.startsWith(GONE_TAG)) {
      let e;
      try {
        e = JSON.parse(text.slice(GONE_TAG.length));
      } catch {
        e = undefined;
      }
      if (e !== null && typeof e === "object") {
        this.gone(e);
        return;
      }
    }
    this.tail.push(`${source}: ${text}`);
    if (this.tail.length > TAIL_LINES) this.tail.shift();
  }

  /** The main process's report of a process gone. A renderer gone is a death; another process is said. */
  gone(e) {
    if (this.quitting) return;
    if (e.kind === "render-process-gone") {
      this.died(`the renderer is gone: reason ${e.reason}, ${exitWord(e.exitCode)}${e.url ? `, at ${e.url}` : ""}`);
    } else if (e.kind === "child-process-gone" && e.reason !== "clean-exit") {
      const what = `a ${e.type} process${e.name ? ` (${e.name})` : ""} is gone: reason ${e.reason}, ${exitWord(e.exitCode)}`;
      this.events.push(what);
      console.log(`Electron: ${what} (during ${running === undefined ? "no test" : `"${running}"`})`);
    }
  }

  /** Playwright's page `crash`: the renderer died (the main process's report, if it comes, says why). */
  crashed() {
    if (!this.quitting) this.died("the page crashed (Playwright's crash event)");
  }

  /** Electron itself exited, not asked to. */
  exited(code, signal) {
    if (!this.quitting) this.died(`Electron exited unasked: ${exitWord(code)}, signal ${signal}`);
  }

  /** Record `what` as a death, the test running now as the one it happened in, and say it. */
  died(what) {
    this.events.push(what);
    this.dead ??= { during: running, told: false };
    console.log(`Electron: ${what} (during ${running === undefined ? "no test" : `"${running}"`})`);
  }

  /**
   * The test `name` timed out after `ms`, by its own bound or a Playwright action's: the app stopped
   * answering it. Recorded as told (the test already failed of that timeout, with its own error), so
   * every later test fails at once naming it. Nothing while
   * quitting, and a death already recorded keeps its own report.
   */
  stalled(name, ms) {
    if (this.quitting || this.dead !== undefined) return;
    const what = `the app stopped answering: "${name}" timed out after ${ms} ms`;
    this.events.push(what);
    this.dead = { during: name, told: true };
    console.log(`Electron: ${what}`);
  }

  /**
   * Every death and process gone seen, and, when `full`, the crash dumps found and what Electron last
   * printed.
   */
  why(full) {
    const said = this.events.join("; ");
    if (!full) return said;
    let dumps = "";
    if (this.dumps !== undefined) {
      const found = dumpsIn(this.dumps);
      dumps = found.length === 0 ? `\nno crash dump in ${this.dumps}` : `\ncrash dumps: ${found.join(" ")}`;
    }
    return `${said}${dumps}\nwhat Electron last printed:\n${this.tail.join("\n") || "(nothing)"}`;
  }

  /**
   * The error a test gets for a death it ran into, or `undefined`. The first test told gets the
   * full report (also printed, as its own error is hidden when it failed of the death already),
   * after {@link SETTLE_MS}: Playwright's error reaches the test over one connection, the main
   * process's reason and Electron's last lines over another, and the report should hold all three.
   */
  async failure(when) {
    if (this.dead === undefined) return undefined;
    if (when === "after" && this.dead.during !== running) return undefined;
    if (!this.dead.told) await new Promise((r) => setTimeout(r, SETTLE_MS));
    if (this.dead.told) return new Error(`the app died earlier (during ${this.dead.during === undefined ? "no test" : `"${this.dead.during}"`}), so this test cannot run against it: ${this.why(false)}`);
    this.dead.told = true;
    const report = this.why(true);
    console.log(`Electron: the app died: ${report}`);
    return new Error(when === "after" ? `the app died during this test: ${report}` : `the app died before this test: ${report}`);
  }
}

/** The test running now, by name (`undefined` between tests and in `before`/`after`). */
let running;
/** The watch of the app this file launched last. */
let watched;
/** Each launched app's watch, for `quit`. */
const watching = new WeakMap();

/**
 * How long the app went unanswered when a test failed of a stall, or `undefined` for any other
 * failure: node's own test timeout (it says the bound only in its message, "test timed out after
 * <ms>ms"), or a Playwright `TimeoutError` the test threw ("Timeout <ms>ms exceeded").
 */
function stalledFor(error) {
  if (error === undefined || error === null) return undefined;
  if (error.failureType === "testTimeoutFailure") {
    const ms = /timed out after (\d+)ms/.exec(error.message)?.[1];
    return ms === undefined ? SMOKE_TEST_MS : Number(ms);
  }
  const cause = error.cause;
  if (cause instanceof Error && cause.name === "TimeoutError") {
    const ms = /Timeout (\d+)ms exceeded/.exec(cause.message)?.[1];
    return ms === undefined ? PLAYWRIGHT_ACTION_MS : Number(ms);
  }
  return undefined;
}

beforeEach(async (t) => {
  running = t.name;
  const fail = await watched?.failure("before");
  if (fail !== undefined) throw fail;
});

afterEach(async (t) => {
  const fail = await watched?.failure("after");
  // A test that ran out of its own timeout (SMOKE_TEST_MS), or whose Playwright action did
  // (PLAYWRIGHT_ACTION_MS), left the app stalled in it.
  const ms = stalledFor(t.error);
  if (ms !== undefined) watched?.stalled(t.name, ms);
  running = undefined;
  if (fail !== undefined) throw fail;
});

/**
 * Have the main process print every `render-process-gone` and `child-process-gone` under
 * {@link GONE_TAG}. On Linux a write to a pipe is synchronous, so the line is out before an exit
 * that follows it.
 */
async function reportGone(app) {
  await app.evaluate(({ app: electronApp }, tag) => {
    const say = (o) => process.stderr.write(`${tag}${JSON.stringify(o)}\n`);
    electronApp.on("render-process-gone", (_e, wc, d) => {
      let url;
      try {
        url = wc.getURL();
      } catch {
        url = undefined;
      }
      say({ kind: "render-process-gone", reason: d.reason, exitCode: d.exitCode, url });
    });
    electronApp.on("child-process-gone", (_e, d) => {
      say({ kind: "child-process-gone", type: d.type, reason: d.reason, exitCode: d.exitCode, name: d.name ?? d.serviceName });
    });
  }, GONE_TAG);
}

/**
 * Watch `app` (a Playwright `ElectronApplication`, or a stand-in with its `process()` and
 * `evaluate`) for a death, from now until {@link quit}: its output, its exit, and the main process's
 * reports of a process gone. `dumps` is the launch's crash-dump directory, if any. `launch` calls
 * it; answers the watch, for the page's `crash`.
 */
export async function watchApp(app, dumps) {
  const watch = new AppWatch(dumps);
  watched = watch;
  watching.set(app, watch);
  const proc = app.process();
  watch.read(proc.stdout, "main stdout");
  watch.read(proc.stderr, "main stderr");
  proc.once("exit", (code, signal) => watch.exited(code, signal));
  await reportGone(app);
  return watch;
}

// EVERY LAUNCH KEEPS ITS PROFILE UNDER THE HOME IT IS GIVEN. Electron puts its profile (userData:
// the window's localStorage among it) under $XDG_CONFIG_HOME when that is set, and only under
// $HOME/.config otherwise, and Chromium its cache under $XDG_CACHE_HOME. GitHub's Ubuntu runners set
// XDG_CONFIG_HOME=/home/runner/.config, so every smoke in a CI job shared one profile while each gave
// the app a fresh HOME: the requests smoke then read the `since` of the "opened" record an earlier
// smoke's launch had kept, and a failure that ended ten seconds before its own launch counted as one
// the operator had never seen (exec-9, under the chain card), so the failures list never emptied.
// Reproduced 2026-12-26 by running the requests smoke three times with one XDG_CONFIG_HOME: the first
// passed, the second and third failed exactly as CI did. So the base directories are set from HOME,
// overriding the caller's, and on Linux `launch` checks the profile the app reports is under it.

/** The XDG base directories a launch sets, each under the launch's HOME. */
export const XDG_UNDER_HOME = { XDG_CONFIG_HOME: ".config", XDG_CACHE_HOME: ".cache", XDG_DATA_HOME: ".local/share", XDG_STATE_HOME: ".local/state" };

/**
 * `env` as a launch passes it to Electron: the XDG base directories under `env.HOME`, whatever the
 * caller's environment set them to, so the app's profile is the launch's own. `env.HOME` must be set.
 */
export function appEnv(env) {
  assert.ok(typeof env.HOME === "string" && path.isAbsolute(env.HOME), `a smoke launches the app with a HOME of its own (got ${env.HOME})`);
  const out = { ...env };
  for (const [name, under] of Object.entries(XDG_UNDER_HOME)) out[name] = path.join(env.HOME, under);
  return out;
}

/** How many apps this file launched, to name each one's crash-dump directory. */
let launches = 0;

/**
 * Launch the built app with `env`, the only `electron.launch` in the tree: scale factor 1, an
 * en-US locale, and the first window's content set to {@link WINDOW}, so every smoke draws at one
 * size. The app keeps crash dumps in a directory of its own under {@link CRASH_DUMPS_ROOT}, and is
 * watched for a death from here on (see {@link AppWatch}). Its profile is under `env.HOME`
 * ({@link appEnv}), checked on Linux once it started. Answers `{ app, page }`.
 */
export async function launch(env, args = []) {
  launches += 1;
  const dumps = path.join(CRASH_DUMPS_ROOT, `${path.basename(process.argv[1] ?? "smoke", ".mjs")}-${process.pid}-${launches}`);
  fs.mkdirSync(dumps, { recursive: true });
  const app = await electron.launch({
    executablePath: binary,
    args: ["--force-device-scale-factor=1", "--lang=en-US", ...args, appDir],
    env: { ...appEnv(env), [APP_DUMPS_VAR]: dumps },
  });
  const watch = await watchApp(app, dumps);
  // Linux only: the XDG directories are where Electron looks there, and macOS keeps the profile
  // under ~/Library/Application Support, found its own way.
  if (process.platform === "linux") {
    const userData = await app.evaluate(({ app: electronApp }) => electronApp.getPath("userData"));
    if (![env.HOME, fs.realpathSync(env.HOME)].some((h) => userData.startsWith(h + path.sep))) {
      // The caller never holds this app, so it is quit here rather than left running.
      await quit(app);
      assert.fail(`the app's profile (${userData}) is not under the HOME it was launched with (${env.HOME}), so it could read an earlier launch's state`);
    }
  }
  const page = await app.firstWindow();
  page.on("crash", () => watch.crashed());
  await app.evaluate(({ BrowserWindow }, size) => {
    for (const w of BrowserWindow.getAllWindows()) w.setContentSize(size.width, size.height);
  }, WINDOW);
  return { app, page };
}

/**
 * How many elements `locator` matches once that number is `want`, or the last count seen after
 * `timeoutMs`. A view drawn from more than one answer passes through partial counts on the way (the
 * Lanes view draws one lane per task until `session.summary` groups them), so a count read the moment
 * the first element appears is a race; the caller asserts the answer equals `want`.
 */
export async function countOnce(locator, want, timeoutMs = 10_000) {
  const until = Date.now() + timeoutMs;
  for (;;) {
    const n = await locator.count();
    if (n === want || Date.now() >= until) return n;
    await new Promise((r) => setTimeout(r, 100));
  }
}

let shots = 0;

/** The commit a screenshot is of: the gate's graft when it says so, else the checkout's head. */
function commit() {
  if (process.env.JKB_GATE_COMMIT) return process.env.JKB_GATE_COMMIT;
  const r = spawnSync("git", ["-C", appDir, "rev-parse", "HEAD"], { encoding: "utf8" });
  return r.status === 0 ? r.stdout.trim() : "unknown";
}

/**
 * Save `page` as `<JKB_SMOKE_SHOTS>/<nn>-<name>.png`, animations off and the caret hidden, and list
 * it in that directory's `index.json`. Nothing when JKB_SMOKE_SHOTS is unset.
 */
export async function shoot(page, name) {
  const dir = process.env.JKB_SMOKE_SHOTS;
  if (!dir) return;
  fs.mkdirSync(dir, { recursive: true });
  shots += 1;
  const file = `${String(shots).padStart(2, "0")}-${name}.png`;
  await page.screenshot({ path: path.join(dir, file), animations: "disabled", caret: "hide" });
  const index = path.join(dir, "index.json");
  let list = [];
  try {
    list = JSON.parse(fs.readFileSync(index, "utf8"));
  } catch {
    list = [];
  }
  list.push({ file, name, window: WINDOW, electron: distVersion(binary) ?? null, commit: commit() });
  fs.writeFileSync(index, `${JSON.stringify(list, null, 2)}\n`);
}

// How long the app may take to quit once asked. Its will-quit holds the first quit for at most
// LEAVE_WAIT_MS (1.5 s) to leave claude/notify, then quits again, so this is generous. Bounded
// because Playwright's close() waits for the process to exit with no limit of its own: an app that
// never re-quits would otherwise hold the test file open until CI's job timeout.
const QUIT_WAIT_MS = 20_000;

/** Close a launched app, failing (after killing it) when it does not quit within the bound. */
export async function quit(app) {
  // An exit or a process gone from here on is the quit's, not a death.
  const watch = watching.get(app);
  if (watch !== undefined) watch.quitting = true;
  const proc = app.process();
  let timer;
  const quitted = await Promise.race([
    app.close().then(() => true),
    new Promise((resolve) => {
      timer = setTimeout(() => resolve(false), QUIT_WAIT_MS);
    }),
  ]);
  clearTimeout(timer);
  // A launch that quit leaving no dump leaves no directory (the crash reporter's database is all it
  // holds). One that would not quit keeps it: the reporter may still be writing.
  if (quitted && watch?.dumps !== undefined && dumpsIn(watch.dumps).length === 0) fs.rmSync(watch.dumps, { recursive: true, force: true });
  if (!quitted) {
    // Say what was still running before killing it: whether Electron itself is alive (the quit
    // hold never re-quit) or has exited while something it started holds the pipes Playwright
    // waits on, and which processes those are.
    const exited = proc.exitCode !== null || proc.signalCode !== null;
    const tree = spawnSync("ps", ["-eo", "pid,ppid,pgid,stat,args", "--forest"], { encoding: "utf8" }).stdout;
    // Playwright starts Electron as its own process group: kill the group, so a child holding the
    // pipes goes too and the test file can exit, then Electron itself if the group kill failed.
    try {
      process.kill(-proc.pid, "SIGKILL");
    } catch {
      proc.kill("SIGKILL");
    }
    assert.fail(
      `the app did not quit within ${QUIT_WAIT_MS} ms of being asked to: killed it. ` +
        `Electron pid ${proc.pid} ${exited ? `had exited (code ${proc.exitCode}, signal ${proc.signalCode})` : "was still running"}.\n${tree}`,
    );
  }
}
