//! The main process's crash reporter for the Electron smokes (src/main/crashDumps.ts): started only
//! in an unpackaged app whose environment names a directory, with uploads off, after removing the
//! `--disable-breakpad` Playwright's loader appends; a reporter that throws costs the dumps, never
//! the app. Needs no Electron.
//
// Bundled with esbuild, as in shell.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-crash-dumps-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

const outfile = path.join(work, "crashDumps.cjs");
await esbuild.build({
  entryPoints: [path.join(import.meta.dirname, "..", "src", "main", "crashDumps.ts")],
  bundle: true,
  format: "cjs",
  platform: "node",
  outfile,
  logLevel: "silent",
});
const { CRASH_DUMPS_VAR, crashDumpsDir, startCrashDumps } = require(outfile);

test("a directory is honoured only when named, and never in a packaged app", () => {
  assert.equal(CRASH_DUMPS_VAR, "JKB_APP_CRASH_DUMPS");
  assert.equal(crashDumpsDir(false, { JKB_APP_CRASH_DUMPS: "/tmp/d" }), "/tmp/d");
  assert.equal(crashDumpsDir(false, { JKB_APP_CRASH_DUMPS: "  /tmp/d \n" }), "/tmp/d");
  assert.equal(crashDumpsDir(true, { JKB_APP_CRASH_DUMPS: "/tmp/d" }), undefined);
  assert.equal(crashDumpsDir(false, {}), undefined);
  assert.equal(crashDumpsDir(false, { JKB_APP_CRASH_DUMPS: " " }), undefined);
});

/** A stand-in for Electron's `app` and `crashReporter`, recording what was called, in order. */
function standins(fail) {
  const calls = [];
  const app = {
    setPath: (name, p) => calls.push(["setPath", name, p]),
    commandLine: { removeSwitch: (name) => calls.push(["removeSwitch", name]) },
  };
  const reporter = {
    start: (o) => {
      if (fail) throw new Error("no crashpad handler");
      calls.push(["start", o]);
    },
  };
  return { app, reporter, calls };
}

test("the reporter starts in the directory with uploads off, after the breakpad switch is removed", () => {
  const { app, reporter, calls } = standins(false);
  const said = [];
  assert.equal(startCrashDumps(app, reporter, "/tmp/d", (l) => said.push(l)), true);
  assert.deepEqual(calls, [
    ["removeSwitch", "disable-breakpad"],
    ["setPath", "crashDumps", "/tmp/d"],
    ["start", { submitURL: "", uploadToServer: false, compress: false }],
  ]);
  assert.deepEqual(said, ["code-factory: crash dumps go to /tmp/d (uploads off)"]);
});

test("a reporter that cannot start is said, and does not throw", () => {
  const { app, reporter } = standins(true);
  const said = [];
  assert.equal(startCrashDumps(app, reporter, "/tmp/d", (l) => said.push(l)), false);
  assert.deepEqual(said, ["code-factory: could not start the crash reporter in /tmp/d: no crashpad handler"]);
});
