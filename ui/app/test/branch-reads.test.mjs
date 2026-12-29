//! The Work tab's staging-branch reads in main (`branchReads.ts`): the host jkb is asked again only
//! when a ref the answer depends on moved, or on Refresh, and GitHub at most once per branch per five
//! minutes — against a real `.git` directory's ref files and a stand-in for the host jkb.
//
// Bundled with esbuild, as in code.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-branches-")));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent", external: ["node-pty", "electron"] });
  return require(outfile);
}

const { BranchReads, PR_EVERY_MS, isBranchName, refsKey, machineRefFs } = await load(path.join(here, "..", "src", "main", "branchReads.ts"));

const A = "a".repeat(40);
const B = "b".repeat(40);

/** A repos directory holding `jkb`, whose `.git` holds `main` and `fleet/next` and their `origin/` copies. */
function repo() {
  const top = fs.mkdtempSync(path.join(work, "t-"));
  const repos = path.join(top, "repos");
  const dir = path.join(repos, "jkb");
  const git = path.join(dir, ".git");
  fs.mkdirSync(path.join(git, "refs", "heads", "fleet"), { recursive: true });
  fs.mkdirSync(path.join(git, "refs", "remotes", "origin", "fleet"), { recursive: true });
  fs.writeFileSync(path.join(git, "HEAD"), "ref: refs/heads/fleet/next\n");
  for (const r of ["refs/heads/main", "refs/heads/fleet/next", "refs/remotes/origin/main", "refs/remotes/origin/fleet/next"]) {
    fs.writeFileSync(path.join(git, r), `${A}\n`);
  }
  const roots = { container: "jkb-dev", containerRepos: "/home/vscode/repos", hostRepos: repos, hostReposReal: repos, hostHome: path.join(top, "home") };
  return { dir, git, roots };
}

/** A stand-in host jkb: counts its reads, and answers each branch pushed and open. */
function standIn() {
  const calls = [];
  return {
    calls,
    async read(hostDir, within, branches, prs) {
      calls.push({ branches: [...branches], prs });
      return {
        state: "read",
        top: hostDir,
        trunk: { name: "main", ref: "origin/main" },
        branches: branches.map((name) => ({
          name,
          local: A,
          remote: A,
          exists: "both",
          ahead: 1,
          unpushed: 0,
          merged: { evidence: name === "fleet/done" ? "merge_commit" : "none", commit: null, pr: null, reason: null },
          pr: prs ? { number: 7, state: "open", reason: null } : null,
        })),
      };
    },
  };
}

test("a redraw spawns nothing unless a ref the answer depends on moved, or Refresh asks", async () => {
  const { dir, git, roots } = repo();
  const host = standIn();
  let now = 1_000_000;
  const reads = new BranchReads(host, roots, machineRefFs, () => now);
  const first = await reads.read(dir, ["fleet/next"], false);
  assert.ok(first.ok, JSON.stringify(first));
  assert.equal(first.value.branches[0].pr.number, 7, "the first read asks GitHub too");
  assert.deepEqual(host.calls.map((c) => c.prs), [false, true]);
  // A database write redraws the tab: the same refs, no spawn, the pull request kept.
  const again = await reads.read(dir, ["fleet/next"], false);
  assert.equal(host.calls.length, 2);
  assert.equal(again.value.branches[0].pr.number, 7);
  // The branch moves: the facts are read again, GitHub is not (it was asked under five minutes ago).
  fs.writeFileSync(path.join(git, "refs", "heads", "fleet", "next"), `${B}\n`);
  await reads.read(dir, ["fleet/next"], false);
  assert.deepEqual(host.calls.map((c) => c.prs), [false, true, false]);
  // Trunk moving changes what "merged" means: read again.
  fs.writeFileSync(path.join(git, "refs", "remotes", "origin", "main"), `${B}\n`);
  await reads.read(dir, ["fleet/next"], false);
  assert.equal(host.calls.length, 4);
  // A packed ref moving is seen too.
  fs.writeFileSync(path.join(git, "packed-refs"), `${A} refs/heads/other\n`);
  await reads.read(dir, ["fleet/next"], false);
  assert.equal(host.calls.length, 5);
  // Refresh re-reads with nothing moved, and still does not ask GitHub inside five minutes.
  await reads.read(dir, ["fleet/next"], true);
  assert.deepEqual(host.calls.map((c) => c.prs), [false, true, false, false, false, false]);
  // Five minutes on, the next read asks GitHub again — for that branch alone.
  now += PR_EVERY_MS;
  await reads.read(dir, ["fleet/next"], false);
  assert.deepEqual(host.calls.at(-1), { branches: ["fleet/next"], prs: true });
});

test("GitHub is asked only for branches due, and never for one a merge commit shows merged", async () => {
  const { dir, git, roots } = repo();
  fs.writeFileSync(path.join(git, "refs", "heads", "fleet", "other"), `${A}\n`);
  const host = standIn();
  let now = 5_000_000;
  const reads = new BranchReads(host, roots, machineRefFs, () => now);
  await reads.read(dir, ["fleet/next"], false);
  now += 1000;
  const r = await reads.read(dir, ["fleet/next", "fleet/other", "fleet/done"], false);
  const asked = host.calls.filter((c) => c.prs).map((c) => c.branches);
  assert.deepEqual(asked, [["fleet/next"], ["fleet/other"]], "fleet/next was asked a second ago; fleet/done is merged");
  assert.equal(r.value.branches.find((b) => b.name === "fleet/done").pr, null);
  assert.equal(r.value.branches.find((b) => b.name === "fleet/next").pr.number, 7, "kept from its last asking");
});

test("a failed read is answered once and asked again on the next, refs moved or not", async () => {
  const { dir, roots } = repo();
  let fail = true;
  const calls = [];
  const host = {
    async read(hostDir, within, branches, prs) {
      calls.push(prs);
      if (fail) return { state: "error", message: "jkb code branches failed (exit 2)" };
      return standIn().read(hostDir, within, branches, prs);
    },
  };
  const reads = new BranchReads(host, roots, machineRefFs, () => 1_000_000);
  assert.equal((await reads.read(dir, ["fleet/next"], false)).value.state, "error");
  assert.equal((await reads.read(dir, ["fleet/next"], false)).value.state, "error");
  assert.deepEqual(calls, [false, false], "the error was not kept: the second read asked again");
  fail = false;
  const ok = await reads.read(dir, ["fleet/next"], false);
  assert.equal(ok.value.state, "read");
  // A pull-request read that fails is said for that read, and asked again on the next.
  const flaky = { n: 0, async read(h, w, b, prs) { if (prs && flaky.n++ === 0) return { state: "error", message: "gh down" }; return standIn().read(h, w, b, prs); } };
  const again = new BranchReads(flaky, roots, machineRefFs, () => 2_000_000);
  const first = await again.read(dir, ["fleet/next"], false);
  assert.deepEqual(first.value.branches[0].pr, { number: null, state: "unknown", reason: "gh down" });
  const second = await again.read(dir, ["fleet/next"], false);
  assert.equal(second.value.branches[0].pr.number, 7, "asked again, not held for five minutes");
});

test("only plain branch names under the repos directory are read", async () => {
  const { dir, roots } = repo();
  const host = standIn();
  const reads = new BranchReads(host, roots);
  for (const bad of ["-D", "../x", "a..b", "refs/heads/x/", "x.lock", "", 3]) {
    assert.equal(isBranchName(bad), false, String(bad));
    assert.equal((await reads.read(dir, [bad], false)).ok, false, String(bad));
  }
  assert.equal((await reads.read(dir, "fleet/next", false)).ok, false, "a list");
  assert.equal((await reads.read("/etc", ["main"], false)).ok, false, "outside the repos directory");
  assert.equal((await reads.read(dir, Array.from({ length: 65 }, (_, i) => `b${i}`), false)).ok, false, "too many");
  assert.equal(host.calls.length, 0, "nothing reached the host jkb");
});

test("the key names every ref it depends on, and nothing but refs", () => {
  const { git } = repo();
  const k = refsKey(git, ["fleet/next"], machineRefFs);
  assert.match(k, new RegExp(`refs/heads/fleet/next=${A}`));
  assert.match(k, /refs\/remotes\/origin\/HEAD=/);
  assert.match(k, /refs\/heads\/master=/, "every default trunk's refs, whichever this repository has");
  assert.match(k, /packed-refs=/);
});
