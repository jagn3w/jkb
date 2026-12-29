//! The Electron smokes' death report (electron-harness.mjs's `AppWatch`). Measured 2026-12-21 in
//! the land gate: a renderer crash or an Electron exit surfaced as Playwright's "Target crashed" or
//! "Target page, context or browser has been closed" in the test it happened in and in every later
//! test of the file, and nothing said why. This runs fixtures/electron-death.mjs, a smoke file whose
//! app is a stand-in, through each scenario: the test the app died in names the reason and exit code,
//! and what Electron last printed; every later test fails at once naming it; a process other than the
//! renderer gone is said but fails nothing; an exit after `quit` is no death; and a death report names
//! the launch's crash dumps, which a quit with none leaves no directory for; and a test that stalls
//! fails by its own name within its bound, or by Playwright's own error when an action's shorter
//! timeout runs out first, the tests after it at once. Needs no Electron.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import { PLAYWRIGHT_ACTION_MS, SMOKE_TEST_MS } from "./electron-harness.mjs";

const FIXTURE = path.join(import.meta.dirname, "fixtures", "electron-death.mjs");
/** The fixture's bounds: the smokes' two, scaled down together (fixtures/electron-death.mjs). */
const TEST_MS = SMOKE_TEST_MS / 100;
const ACTION_MS = PLAYWRIGHT_ACTION_MS / 100;

const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-death-dumps-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));

/** Run the fixture as its own test file under `scenario`, with the TAP reporter; `dumps`, its crash-dump directory. */
function run(scenario, dumps) {
  const env = { ...process.env, JKB_DEATH_SCENARIO: scenario };
  if (dumps === undefined) delete env.JKB_DEATH_DUMPS;
  else env.JKB_DEATH_DUMPS = dumps;
  // The parent runner's context would make the child report to it rather than exit with a status.
  delete env.NODE_TEST_CONTEXT;
  return spawnSync(process.execPath, ["--test", "--test-reporter=tap", FIXTURE], { env, encoding: "utf8", timeout: 60_000 });
}

/** The TAP block of the test named `name`: its `ok`/`not ok` line through its closing `...`. */
function block(out, name) {
  const at = out.search(new RegExp(`^(not )?ok \\d+ - ${name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}$`, "m"));
  assert.notEqual(at, -1, `no result for "${name}" in:\n${out}`);
  const end = out.indexOf("\n  ...", at);
  return out.slice(at, end === -1 ? undefined : end);
}

test("a renderer gone: its test says why and what Electron printed, and every later test fails at once naming it", () => {
  const r = run("renderer");
  assert.notEqual(r.status, 0, r.stdout);
  assert.match(block(r.stdout, "before the death"), /^ok /);
  // The dying test keeps Playwright's own error; the report is printed beside it.
  assert.match(block(r.stdout, "the renderer dies"), /^not ok [\s\S]*Target crashed/);
  assert.match(r.stdout, /Electron: the renderer is gone: reason crashed, exit code 133 \(SIGTRAP\), at file:\/\/\/out\/renderer\/index\.html \(during "the renderer dies"\)/);
  assert.match(r.stdout, /Electron: the app died: the renderer is gone: reason crashed/);
  assert.match(r.stdout, /main stderr: \[123:ERROR:render_process_host_impl\.cc\(1\)\] something went wrong/);
  const later = block(r.stdout, "after the death");
  assert.match(later, /^not ok /);
  assert.match(later, /hookFailed/);
  assert.match(later, /the app died earlier \(during "the renderer dies"\), so this test cannot run against it: the renderer is gone: reason crashed, exit code 133/);
});

test("Electron exiting unasked fails the test it exited in, even one that passed, and the tests after it", () => {
  const r = run("exit");
  assert.notEqual(r.status, 0, r.stdout);
  assert.match(block(r.stdout, "before the death"), /^ok /);
  const dying = block(r.stdout, "Electron exits");
  assert.match(dying, /^not ok /);
  assert.match(dying, /the app died during this test: Electron exited unasked: exit code null, signal SIGSEGV/);
  assert.match(block(r.stdout, "after the death"), /the app died earlier \(during "Electron exits"\)/);
});

/** The tests after a stall in `out`: each fails at once, naming the stalled test `during`. */
function failAtOnce(out, during) {
  for (const name of ["a test after the stall", "after the death"]) {
    const later = block(out, name);
    assert.match(later, /^not ok /, name);
    assert.ok(later.includes(`the app died earlier (during "${during}"), so this test cannot run against it: the app stopped answering`), `${name}:\n${later}`);
    // At once: neither waits out a bound of its own.
    const ms = Number(/duration_ms: ([\d.]+)/.exec(later)?.[1]);
    assert.ok(ms < TEST_MS, `${name} took ${ms} ms:\n${later}`);
  }
}

test("a smoke test's bound is above Playwright's action timeout, so a stalled action reports its own error first", () => {
  assert.ok(SMOKE_TEST_MS > PLAYWRIGHT_ACTION_MS, `${SMOKE_TEST_MS} <= ${PLAYWRIGHT_ACTION_MS}`);
  // Below the file's 120 s budget, with room for the setup and the quit.
  assert.ok(SMOKE_TEST_MS <= 60_000, `${SMOKE_TEST_MS}`);
});

test("a test that stalls fails by its own name within its bound, and every later test fails at once naming it", () => {
  const started = Date.now();
  const r = run("stall");
  const took = Date.now() - started;
  assert.notEqual(r.status, 0, r.stdout);
  assert.match(block(r.stdout, "before the death"), /^ok /);
  const stalled = block(r.stdout, "the app stops answering");
  assert.match(stalled, /^not ok /);
  assert.match(stalled, /failureType: 'testTimeoutFailure'/);
  assert.ok(stalled.includes(`test timed out after ${TEST_MS}ms`), stalled);
  assert.ok(r.stdout.includes(`Electron: the app stopped answering: "the app stops answering" timed out after ${TEST_MS} ms`), r.stdout);
  failAtOnce(r.stdout, "the app stops answering");
  // The stall is the test's failure, never the file's anonymous timeout.
  assert.doesNotMatch(r.stdout.replace(stalled, ""), /test timed out after/);
  assert.ok(took < 30_000, `the run took ${took} ms`);
});

test("a stalled waitFor fails with Playwright's own error and call log, not the test's timeout, and every later test fails at once", () => {
  const r = run("waitfor");
  assert.notEqual(r.status, 0, r.stdout);
  const stalled = block(r.stdout, "a wait for an element that never comes");
  assert.match(stalled, /^not ok /);
  assert.ok(stalled.includes(`locator.waitFor: Timeout ${ACTION_MS}ms exceeded.`), stalled);
  assert.match(stalled, /waiting for locator\('#never'\) to be visible/);
  assert.doesNotMatch(stalled, /testTimeoutFailure|test timed out after/);
  assert.ok(r.stdout.includes(`Electron: the app stopped answering: "a wait for an element that never comes" timed out after ${ACTION_MS} ms`), r.stdout);
  failAtOnce(r.stdout, "a wait for an element that never comes");
});

test("another process gone is said and fails nothing, and an exit after quit is no death", () => {
  const r = run("quiet");
  assert.equal(r.status, 0, r.stdout);
  assert.match(r.stdout, /Electron: a GPU process \(GPU\) is gone: reason crashed, exit code 139 \(SIGSEGV\)/);
  assert.doesNotMatch(r.stdout, /clean-exit|Network Service/);
  assert.doesNotMatch(r.stdout, /the app died|reason killed|exited unasked/);
});

test("a death report names the launch's crash dumps, or says there are none", () => {
  const dumps = path.join(work, "with-dump");
  fs.mkdirSync(path.join(dumps, "completed"), { recursive: true });
  fs.writeFileSync(path.join(dumps, "completed", "abc.dmp"), "MDMP");
  fs.writeFileSync(path.join(dumps, "settings.dat"), "");
  const r = run("exit", dumps);
  assert.notEqual(r.status, 0, r.stdout);
  const dying = block(r.stdout, "Electron exits");
  assert.match(dying, /^not ok /);
  assert.ok(dying.includes(`crash dumps: ${path.join(dumps, "completed", "abc.dmp")}`), dying);
  assert.ok(fs.existsSync(path.join(dumps, "completed", "abc.dmp")), "the dump is kept");

  const none = path.join(work, "no-dump");
  fs.mkdirSync(none);
  const r2 = run("exit", none);
  assert.match(block(r2.stdout, "Electron exits"), /no crash dump in /);
  assert.ok(r2.stdout.includes(`no crash dump in ${none}`), r2.stdout);
});

test("an app that quits leaving no dump leaves no crash-dump directory; one with a dump keeps it", () => {
  const empty = path.join(work, "quiet-empty");
  fs.mkdirSync(path.join(empty, "pending"), { recursive: true });
  fs.writeFileSync(path.join(empty, "settings.dat"), "");
  assert.equal(run("quiet", empty).status, 0);
  assert.ok(!fs.existsSync(empty), "the empty crash-dump directory is gone");

  const kept = path.join(work, "quiet-kept");
  fs.mkdirSync(path.join(kept, "pending"), { recursive: true });
  fs.writeFileSync(path.join(kept, "pending", "x.dmp"), "MDMP");
  assert.equal(run("quiet", kept).status, 0);
  assert.ok(fs.existsSync(path.join(kept, "pending", "x.dmp")), "the dump is kept");
});
