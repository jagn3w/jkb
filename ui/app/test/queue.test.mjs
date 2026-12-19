//! The Queue tab without a window: what moved and by how much, a proposal's diff rows, the stale
//! banner's words, a plan's progress bar, what Execute starts, and the terminal Re-rank opens — run for
//! real against a stand-in `claude`. Execute is today's *Play*: it pins nothing unless a strategy was
//! picked.
//
// Bundled with esbuild, as in plan.test.mjs.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-queue-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const src = path.join(here, "..", "src");
const renderer = path.join(src, "renderer", "src");
const view = await load(path.join(renderer, "queue", "queueView.ts"));
const { rerankSpec, RERANK_SCRIPT } = await load(path.join(renderer, "queue", "rerank.ts"));
const { parseSpec } = await load(path.join(src, "shared", "terminal.ts"));

const ROOTS = { container: "jkb-dev", containerRepos: "/home/vscode/repos", hostRepos: "/Users/me/repos", hostReposReal: "/Users/me/repos", hostHome: "/Users/me" };
const UUID = "0f8fad5b-d9cb-469f-a165-70867728950e";

const entry = (over = {}) => ({
  uid: "plan:a",
  kind: "plan",
  title: "Ship it",
  design: "design:d",
  repo: "jkb",
  remote: null,
  position: 0,
  pinned: false,
  unranked: false,
  here: true,
  reason: "",
  moved_from: null,
  state: "1 of 3 steps done",
  facts: {
    steps_total: 3,
    steps_done: 1,
    open: 2,
    in_progress: 0,
    needs_review: 0,
    must_fix: 1,
    unblocks: 2,
    unblocks_entries: [],
    best_priority: null,
    created_at: "2026-12-01T00:00:00.000Z",
    changed_since_staged: false,
  },
  ...over,
});

test("what moved: up or down by its distance, new for an unranked entry, nothing for one that stayed", () => {
  assert.deepEqual(view.movedMark(entry({ position: 1, moved_from: 4 })), { dir: "up", by: 3, text: "↑3" });
  assert.deepEqual(view.movedMark(entry({ position: 3, moved_from: 1 })), { dir: "down", by: 2, text: "↓2" });
  assert.deepEqual(view.movedMark(entry({ unranked: true })), { dir: "new", by: 0, text: "new" });
  assert.equal(view.movedMark(entry({ position: 2, moved_from: 2 })), undefined);
  assert.equal(view.movedMark(entry({ moved_from: null })), undefined);
});

test("a proposal's diff rows: positions from 1, the direction and distance of each change", () => {
  const rows = view.diffRows({
    proposal: {
      seq: 3,
      at: "t",
      by: "claude",
      against: 2,
      entries: [
        { uid: "b", title: "B", reason: "unblocks A", proposed: true, pinned: false, position_now: 1, position_proposed: 0 },
        { uid: "a", title: "A", reason: "smaller", proposed: true, pinned: false, position_now: 0, position_proposed: 1 },
        { uid: "c", title: "C", reason: "", proposed: false, pinned: true, position_now: 2, position_proposed: 2 },
      ],
    },
  });
  assert.deepEqual(
    rows.map((r) => [r.uid, r.now, r.to, r.change, r.by, r.pinned, r.proposed]),
    [
      ["b", 2, 1, "up", 1, false, true],
      ["a", 1, 2, "down", 1, false, true],
      ["c", 3, 3, "same", 0, true, false],
    ],
  );
  assert.deepEqual(view.diffRows({ proposal: null }), []);
});

test("the stale banner names what changed, grouped by why", () => {
  const words = view.staleWords([
    { uid: "a", title: "Ship it", why: "added" },
    { uid: "b", title: "Fix it", why: "changed" },
    { uid: "c", title: "Old plan", why: "gone" },
    { uid: "d", title: "Two", why: "added" },
  ]);
  assert.equal(words, "New: Ship it, Two. Work added or landed: Fix it. Finished or archived: Old plan.");
  assert.equal(view.staleWords([]), "");
});

test("a plan's steps are the shared progress bar; a task, a stub and an empty plan have none", () => {
  assert.deepEqual(view.stepsBar(entry()), { steps: ["step 1", "step 2", "step 3"], done: 1, current: null });
  assert.equal(view.stepsBar(entry({ kind: "task" })), undefined);
  assert.equal(view.stepsBar(entry({ facts: null })), undefined);
  assert.equal(view.stepsBar(entry({ facts: { ...entry().facts, steps_total: 0 } })), undefined);
});

test("Execute starts a plan's Play or a task's, on its design, and nothing for a stub", () => {
  assert.deepEqual(view.executeAsk(entry()), { kind: "plan", design: "design:d", plan: "plan:a", repo: "jkb" });
  assert.deepEqual(view.executeAsk(entry({ kind: "task", uid: "task:t" })), { kind: "task", design: "design:d", uid: "task:t", repo: "jkb" });
  assert.equal(view.executeAsk(entry({ here: false })), undefined);
  assert.equal(view.executeAsk(entry({ design: null })), undefined);
});

test("the tab's Execute passes the strategy picked, undefined until one is: no pin without a pick", () => {
  // `pinThenPrompt` pins nothing for `undefined` (plan.test.mjs); the tab must hand it the pick, and
  // start with none.
  const tab = fs.readFileSync(path.join(renderer, "tabs", "QueueTab.tsx"), "utf8");
  assert.match(tab, /const \[strategy, setStrategy\] = useState<string \| undefined>\(undefined\);/);
  assert.match(tab, /pinThenPrompt\(op, planTarget\(ask\.design, ask\.plan\), strategy, planOps\.play\(ask\.plan, strategy\)\)/);
  assert.match(tab, /pinThenPrompt\(op, taskTarget\(ask\.design, ask\.uid\), strategy, planOps\.playTask\(ask\.uid\)\)/);
  assert.match(tab, /playPlanSpec\(/);
  assert.match(tab, /playTaskSpec\(/);
});

test("moving up or down stops at the ends; the facts read short", () => {
  const v = { entries: [entry({ uid: "a" }), entry({ uid: "b" }), entry({ uid: "c" })] };
  assert.equal(view.nudged(v, "a", -1), undefined);
  assert.equal(view.nudged(v, "a", 1), 1);
  assert.equal(view.nudged(v, "c", 1), undefined);
  assert.equal(view.nudged(v, "z", 1), undefined);
  const now = Date.parse("2026-12-11T00:00:00.000Z");
  assert.equal(view.factsShort(entry().facts, now), "unblocks 2 · 1 must-fix · 10d old");
  assert.equal(view.createdWords("2026-12-01T00:00:00.000Z"), "on 2026-12-01");
  assert.equal(view.createdWords(""), "at an unknown time");
});

test("Re-rank opens Claude in the queue's repo with jkb's prompt, as positional parameters", () => {
  const prompt = "Rank the work queue of repo jkb: `x`; $(rm -rf /)";
  const spec = rerankSpec(prompt, "jkb", ROOTS, UUID);
  assert.deepEqual(spec, {
    target: "container",
    cwd: "/home/vscode/repos/jkb",
    argv: ["/bin/bash", "-lc", RERANK_SCRIPT, "claude", UUID, prompt],
    title: "Re-rank · jkb",
    sessionUuid: UUID,
  });
  assert.equal(parseSpec(spec).ok ?? true, true);
  assert.equal(rerankSpec(prompt, null, ROOTS, UUID).cwd, "/home/vscode/repos", "the global queue starts in the repos folder");

  // Run for real: the stand-in claude records what it was started with.
  const bin = path.join(work, "bin");
  fs.mkdirSync(bin, { recursive: true });
  const seen = path.join(work, "claude-args");
  fs.writeFileSync(path.join(bin, "claude"), `#!/bin/sh\nprintf '%s\\n' "$@" > ${JSON.stringify(seen)}\n`, { mode: 0o755 });
  // `-c`, not the login `-lc` the spec runs: a login profile would put its own PATH first.
  const run = spawnSync("/bin/bash", ["-c", ...spec.argv.slice(2)], { env: { ...process.env, PATH: `${bin}:${process.env.PATH}` }, encoding: "utf8" });
  assert.equal(run.status, 0, run.stderr);
  assert.equal(fs.readFileSync(seen, "utf8"), `--session-id\n${UUID}\n${prompt}\n`);
});
