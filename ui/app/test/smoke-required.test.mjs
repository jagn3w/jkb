//! The Electron smokes' skip, where the smokes are required (D53.2). Each smoke skips when it has
//! no Electron binary, one whose version is not the installed package's, or no display; CI and the
//! landing gate set JKB_REQUIRE_ELECTRON_SMOKE=1 so that a skip there is a failure, never a green run
//! that exercised nothing. This runs each smoke file with its binary taken away, with a stub binary
//! and no display, and with a stub of the wrong version, with and without the flag. Needs no Electron.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

/** Every file that launches the app in Electron (they share electron-harness.mjs's `launch`). */
const SMOKES = [
  "smoke.test.mjs",
  "lifecycle-smoke.test.mjs",
  "requests-smoke.test.mjs",
  "tasks-smoke.test.mjs",
  "history-lanes-smoke.test.mjs",
  "layout-smoke.test.mjs",
  "morph-smoke.test.mjs",
  "find-smoke.test.mjs",
  "decision-smoke.test.mjs",
];

const empty = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-no-electron-"));
after(() => fs.rmSync(empty, { recursive: true, force: true }));

/** The installed electron package's version, which a stub binary claims (or does not). */
function packageVersion() {
  try {
    const pkg = createRequire(import.meta.url).resolve("electron/package.json");
    return JSON.parse(fs.readFileSync(pkg, "utf8")).version;
  } catch {
    return undefined;
  }
}

/** A stub Electron claiming `version`: a script beside a `version` file, as a dist has. */
function stubBinary(version) {
  const dir = fs.mkdtempSync(path.join(empty, "stub-"));
  const bin = path.join(dir, "electron");
  fs.writeFileSync(bin, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  fs.writeFileSync(path.join(dir, "version"), `${version}\n`);
  return bin;
}

/** Run a smoke with `extra` over an environment with no Electron to be found and no display. */
function runSmoke(file, extra) {
  const env = { ...process.env, ELECTRON_OVERRIDE_DIST_PATH: empty, JKB_ELECTRON_BINARY: "", ...extra };
  // The parent runner's context would make the child report to it rather than exit with a status.
  delete env.NODE_TEST_CONTEXT;
  if (extra.JKB_REQUIRE_ELECTRON_SMOKE === undefined) delete env.JKB_REQUIRE_ELECTRON_SMOKE;
  if (extra.DISPLAY === undefined) delete env.DISPLAY;
  delete env.WAYLAND_DISPLAY;
  return spawnSync(process.execPath, ["--test", path.join(import.meta.dirname, file)], { env, encoding: "utf8", timeout: 60_000 });
}

test("every file that launches Electron is one this test covers, and only the harness calls electron.launch", () => {
  const dir = import.meta.dirname;
  const files = fs.readdirSync(dir).filter((f) => f.endsWith(".mjs"));
  const launching = files.filter(
    (f) => f.endsWith(".test.mjs") && f !== path.basename(import.meta.filename) && /\blaunch\b[^\n]*from "\.\/electron-harness\.mjs"|_electron\b/.test(fs.readFileSync(path.join(dir, f), "utf8")),
  );
  assert.deepEqual(launching.sort(), [...SMOKES].sort());
  // One launch path: the window size and scale are the harness's, so no smoke can draw at another.
  const direct = files.filter((f) => f !== "electron-harness.mjs" && /\belectron\.launch\(/.test(fs.readFileSync(path.join(dir, f), "utf8")));
  assert.deepEqual(direct, [], "only electron-harness.mjs calls electron.launch");
});

// THE SMOKES RUN ONE AT A TIME. Measured 2026-12-21 in the land gate: a renderer died of SIGTRAP and
// another file's Electron main process did too, with no GPU or utility process gone, while every
// smoke file ran at once under node --test's default concurrency (one per core) in a container whose
// build pool was warm. SIGTRAP is Chromium's deliberate crash, an allocator out of memory among its
// causes, so `pnpm run test` runs every other test file in parallel and then the smokes alone, with
// --test-concurrency=1. The split is by name: a file launches Electron exactly when it ends in
// `smoke.test.mjs`, so no smoke can join the parallel half and no other file the serial one.
test("the smokes are the files named *smoke.test.mjs, and the test script runs them one at a time, after the rest", () => {
  const dir = import.meta.dirname;
  const named = fs.readdirSync(dir).filter((f) => f.endsWith("smoke.test.mjs"));
  assert.deepEqual(named.sort(), [...SMOKES].sort());
  const script = JSON.parse(fs.readFileSync(path.join(dir, "..", "package.json"), "utf8")).scripts.test;
  const runs = script.split(";").map((s) => s.trim());
  assert.match(runs[0], /^node --test --test-timeout=120000 "test\/!\(\*smoke\)\.test\.mjs"$/);
  assert.equal(runs[1], "rest=$?");
  assert.match(runs[2], /^node --test --test-timeout=120000 --test-concurrency=1 "test\/\*smoke\.test\.mjs" && exit \$rest$/);
  // The two globs part the test files exactly.
  const all = fs.globSync("test/*.test.mjs", { cwd: path.join(dir, "..") }).sort();
  const parallel = fs.globSync("test/!(*smoke).test.mjs", { cwd: path.join(dir, "..") });
  const serial = fs.globSync("test/*smoke.test.mjs", { cwd: path.join(dir, "..") });
  assert.deepEqual([...parallel, ...serial].sort(), all);
  assert.deepEqual(serial.map((f) => path.basename(f)).sort(), [...SMOKES].sort());
});

// EVERY SMOKE TEST HAS ITS OWN BOUND (electron-harness.mjs's SMOKE_TEST_MS), so a stall fails as that
// test, by name, and the tests after it fail at once; one without it hangs into the file's 120 s,
// which names no test. Read from each file's text, like the launch check above: every `test(` call
// outside a comment passes `opts` (the file's `{ skip, timeout: SMOKE_TEST_MS }`) or a `timeout:`
// before its body.
/** Each `test(` call in `text` whose options before the body carry no bound, by its first line. */
function unboundedTests(text) {
  const code = text
    .split("\n")
    .map((l) => (/^\s*\/\//.test(l) ? "" : l))
    .join("\n");
  const missing = [];
  for (const m of code.matchAll(/(?<![\w.$])test\(/g)) {
    const head = code.slice(m.index, code.indexOf("=>", m.index));
    if (!/(?<![\w.$])opts\b|\btimeout:/.test(head)) missing.push(code.slice(m.index, code.indexOf("\n", m.index)).trim());
  }
  return missing;
}

test("every test in every smoke passes a bound of its own", () => {
  for (const file of SMOKES) {
    const text = fs.readFileSync(path.join(import.meta.dirname, file), "utf8");
    assert.ok(/const opts = \{ skip, timeout: SMOKE_TEST_MS \};/.test(text), `${file}: no \`const opts = { skip, timeout: SMOKE_TEST_MS };\``);
    assert.deepEqual(unboundedTests(text), [], `${file}: a test with no timeout of its own`);
  }
  // The check fires: a test passing only its skip, or nothing, is caught, and a bound is not.
  assert.deepEqual(unboundedTests('test("a", { skip }, async () => {});\ntest("b", () => {});\n// test("c", () => {});\n'), ['test("a", { skip }, async () => {});', 'test("b", () => {});']);
  assert.deepEqual(unboundedTests('test("a", opts, () => {});\ntest(`b`, { timeout: SMOKE_TEST_MS }, () =>\n  x);\nassert.ok(/m/.test(s));\n'), []);
});

for (const file of SMOKES) {
  test(`${file}: with JKB_REQUIRE_ELECTRON_SMOKE=1, a smoke that cannot run fails, saying why`, () => {
    const r = runSmoke(file, { JKB_REQUIRE_ELECTRON_SMOKE: "1" });
    assert.notEqual(r.status, 0, `the smoke passed with nothing run:\n${r.stdout}`);
    assert.match(r.stdout, /JKB_REQUIRE_ELECTRON_SMOKE=1, but the Electron smoke cannot run here: no Electron binary/);
  });

  test(`${file}: without it, the same smoke skips and passes, saying why`, () => {
    const r = runSmoke(file, {});
    assert.equal(r.status, 0, `exit ${r.status}:\n${r.stdout}\n${r.stderr}`);
    assert.match(r.stdout, /Electron smoke skipped: no Electron binary/);
  });
}

const want = packageVersion();

test("on Linux with a binary but no display: required, every smoke fails saying so; not, each skips", { skip: process.platform !== "linux" || want === undefined ? "Linux, with the electron package installed" : undefined }, () => {
  const bin = stubBinary(want);
  for (const file of SMOKES) {
    const req = runSmoke(file, { JKB_REQUIRE_ELECTRON_SMOKE: "1", JKB_ELECTRON_BINARY: bin });
    assert.notEqual(req.status, 0, `${file}: passed with no display:\n${req.stdout}`);
    assert.match(req.stdout, /cannot run here: no display on Linux/, file);
    const opt = runSmoke(file, { JKB_ELECTRON_BINARY: bin });
    assert.equal(opt.status, 0, `${file}: exit ${opt.status}:\n${opt.stdout}\n${opt.stderr}`);
    assert.match(opt.stdout, /Electron smoke skipped: no display on Linux/, file);
  }
});

// THE GATE SAYS "ran" ONLY ON A SMOKE THAT STARTED: scripts/ui-gate.sh counts the running mark, so a
// smoke that can run prints it, naming its file, and one that skips does not.
test("a smoke that can run says so, naming its file; one that skips does not", { skip: want === undefined ? "the electron package is not installed" : undefined }, () => {
  const bin = stubBinary(want);
  const r = runSmoke("requests-smoke.test.mjs", { JKB_ELECTRON_BINARY: bin, DISPLAY: ":99" });
  assert.match(r.stdout, /# Electron smoke running: requests-smoke\.test\.mjs/, r.stdout);
  const skipped = runSmoke("requests-smoke.test.mjs", {});
  assert.doesNotMatch(skipped.stdout, /Electron smoke running/, skipped.stdout);
});

test("a binary whose version is not the installed package's fails where required, naming both", { skip: want === undefined ? "the electron package is not installed" : undefined }, () => {
  const bin = stubBinary("1.2.3");
  const r = runSmoke("smoke.test.mjs", { JKB_REQUIRE_ELECTRON_SMOKE: "1", JKB_ELECTRON_BINARY: bin, DISPLAY: ":99" });
  assert.notEqual(r.status, 0, `passed with a mismatched binary:\n${r.stdout}`);
  assert.match(r.stdout, new RegExp(`the Electron binary is 1\\.2\\.3 and the installed electron package is ${want.replace(/\./g, "\\.")}`));
});
