// A smoke file whose "app" is a stand-in, for electron-death.test.mjs: it drives the harness's
// death watch through the scenario JKB_DEATH_SCENARIO names, exactly as `launch` wires it to a real
// Electron (its output, its exit, and the main process's reports of a process gone). Needs no Electron.

import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import test, { after } from "node:test";

import { errors } from "playwright-core";

import { GONE_TAG, PLAYWRIGHT_ACTION_MS, quit, SMOKE_TEST_MS, watchApp } from "../electron-harness.mjs";

/** The smokes' two bounds, scaled down together, so their order is the real one (and the test's). */
const SCALE = 100;
const TEST_MS = SMOKE_TEST_MS / SCALE;
const ACTION_MS = PLAYWRIGHT_ACTION_MS / SCALE;

const proc = Object.assign(new EventEmitter(), {
  stdout: new PassThrough(),
  stderr: new PassThrough(),
  pid: 0,
  exitCode: null,
  signalCode: null,
  kill() {},
});
const app = { process: () => proc, evaluate: async () => {}, close: async () => {} };
// The launch's crash-dump directory, when the test names one.
await watchApp(app, process.env.JKB_DEATH_DUMPS || undefined);

const tick = () => new Promise((r) => setTimeout(r, 50));
const gone = (o) => proc.stderr.write(`${GONE_TAG}${JSON.stringify(o)}\n`);
const scenario = process.env.JKB_DEATH_SCENARIO;

test("before the death", () => {});

if (scenario === "renderer") {
  test("the renderer dies", async () => {
    proc.stderr.write("[123:ERROR:render_process_host_impl.cc(1)] something went wrong\n");
    gone({ kind: "render-process-gone", reason: "crashed", exitCode: 133, url: "file:///out/renderer/index.html" });
    await tick();
    // What Playwright throws at a test whose page crashed.
    throw new Error("Target crashed");
  });
} else if (scenario === "exit") {
  // Passes on its own: the death alone fails it.
  test("Electron exits", async () => {
    proc.emit("exit", null, "SIGSEGV");
    await tick();
  });
} else if (scenario === "quiet") {
  test("a GPU process gone is said, and what follows a quit is not a death", async () => {
    gone({ kind: "child-process-gone", type: "GPU", reason: "crashed", exitCode: 139, name: "GPU" });
    gone({ kind: "child-process-gone", type: "Utility", reason: "clean-exit", exitCode: 0, name: "Network Service" });
    await tick();
    await quit(app);
    gone({ kind: "render-process-gone", reason: "killed", exitCode: 9 });
    proc.emit("exit", 0, null);
    await tick();
  });
} else if (scenario === "stall") {
  // An app that stops answering: the test waits on it forever, as on a `page.evaluate` that never
  // returns, and its own bound (a smoke's SMOKE_TEST_MS, scaled) fails it. A real app's process
  // keeps the event loop alive meanwhile, as this interval does until the file ends.
  const alive = setInterval(() => {}, 1_000);
  after(() => clearInterval(alive));
  test("the app stops answering", { timeout: TEST_MS }, () => new Promise(() => {}));
  test("a test after the stall", { timeout: TEST_MS }, () => {});
} else if (scenario === "waitfor") {
  // A `locator.waitFor` that never sees its element: Playwright's own action timeout (scaled, and
  // thrown as Playwright's own TimeoutError) runs out before the test's bound does.
  const alive = setInterval(() => {}, 1_000);
  after(() => clearInterval(alive));
  const waitFor = () =>
    new Promise((_, reject) => {
      setTimeout(() => reject(new errors.TimeoutError(`locator.waitFor: Timeout ${ACTION_MS}ms exceeded.\nCall log:\n  - waiting for locator('#never') to be visible\n`)), ACTION_MS);
    });
  test("a wait for an element that never comes", { timeout: TEST_MS }, () => waitFor());
  test("a test after the stall", { timeout: TEST_MS }, () => {});
}

test("after the death", () => {});
