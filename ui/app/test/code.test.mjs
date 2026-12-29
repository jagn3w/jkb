//! The Code tab's reads in main (`codeReads.ts`): files read inside the chosen directory and never
//! out of it, against a real directory tree; and git asked of the host jkb, against a stand-in run.
//
// Bundled with esbuild, as in sessions.test.mjs.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-code-")));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent", external: ["node-pty", "electron"] });
  return require(outfile);
}

const src = path.join(here, "..", "src");
const { CodeReads, codeRoot, listCodeDir, machineCodeGit, readCodeFile } = await load(path.join(src, "main", "codeReads.ts"));

/** A repos directory holding `jkb` (a few files, links in and out), and a secret beside it. */
function tree() {
  const top = fs.mkdtempSync(path.join(work, "t-"));
  const repos = path.join(top, "repos");
  const repo = path.join(repos, "jkb");
  const outside = path.join(top, "home", ".ssh");
  fs.mkdirSync(path.join(repo, "src"), { recursive: true });
  fs.mkdirSync(outside, { recursive: true });
  fs.writeFileSync(path.join(outside, "id_ed25519"), "SECRET\n");
  fs.writeFileSync(path.join(repo, "src", "main.rs"), "fn main() {}\n");
  fs.writeFileSync(path.join(repo, "blob.bin"), Buffer.from([1, 0, 2]));
  fs.writeFileSync(path.join(repo, "latin1.txt"), Buffer.from([0xe9, 0x0a]));
  fs.symlinkSync("src/main.rs", path.join(repo, "inside"));
  fs.symlinkSync(path.join(outside, "id_ed25519"), path.join(repo, "key"));
  fs.symlinkSync(outside, path.join(repo, "ssh"));
  fs.symlinkSync("nowhere", path.join(repo, "dangling"));
  const roots = { container: "jkb-dev", containerRepos: "/home/vscode/repos", hostRepos: repos, hostReposReal: repos, hostHome: path.join(top, "home") };
  return { top, repos, repo, outside, roots };
}

const ok = (value) => ({ ok: true, value });

test("the directory is one under the repos directory, in either side's spelling", () => {
  const { repos, repo, roots, top } = tree();
  assert.deepEqual(codeRoot(repo, roots), ok(repo));
  assert.deepEqual(codeRoot("/home/vscode/repos/jkb", roots), ok(repo), "the container's spelling is carried across");
  assert.deepEqual(codeRoot(repos, roots), ok(repos), "the repos directory itself, to pick a repository from");
  for (const bad of ["/etc", path.join(top, "home"), `${repos}/../home`, "relative", 7, undefined, `${repo}\0`]) {
    assert.equal(codeRoot(bad, roots).ok, false, String(bad));
  }
  // A link under the repos directory that leads out of it is refused, as is a file.
  fs.symlinkSync(path.join(top, "home"), path.join(repos, "home-link"));
  assert.match(codeRoot(path.join(repos, "home-link"), roots).error, /outside the repos directory through a link/);
  assert.match(codeRoot(path.join(repo, "blob.bin"), roots).error, /not a directory/);
});

test("a directory's entries say what each link leads to, and nothing is listed through one that leads out", () => {
  const { repo, roots } = tree();
  const r = listCodeDir(repo, "", roots);
  assert.equal(r.ok, true, r.error);
  assert.deepEqual(r.value, {
    entries: [
      { name: "blob.bin", kind: "file" },
      { name: "dangling", kind: "link", leadsTo: "missing" },
      { name: "inside", kind: "link", leadsTo: "file" },
      { name: "key", kind: "link", leadsTo: "outside" },
      { name: "latin1.txt", kind: "file" },
      { name: "src", kind: "dir" },
      { name: "ssh", kind: "link", leadsTo: "outside" },
    ],
    truncated: false,
  });
  assert.deepEqual(listCodeDir(repo, "src", roots), ok({ entries: [{ name: "main.rs", kind: "file" }], truncated: false }));
  assert.match(listCodeDir(repo, "ssh", roots).error, /leads outside .* through a link/);
  for (const bad of ["..", "../jkb", "src/..", "./src", "src/", "/etc", 3]) {
    assert.equal(listCodeDir(repo, bad, roots).ok, false, String(bad));
  }
});

test("a file is read inside the directory, named when it is not drawn, and never read through a link out", () => {
  const { repo, roots } = tree();
  assert.deepEqual(readCodeFile(repo, "src/main.rs", roots), ok({ kind: "text", text: "fn main() {}\n", size: 13 }));
  assert.deepEqual(readCodeFile(repo, "inside", roots), ok({ kind: "text", text: "fn main() {}\n", size: 13 }), "a link inside is read through");
  assert.deepEqual(readCodeFile(repo, "blob.bin", roots), ok({ kind: "binary", size: 3 }));
  assert.deepEqual(readCodeFile(repo, "latin1.txt", roots), ok({ kind: "binary", size: 2 }));
  assert.deepEqual(readCodeFile(repo, "src/main.rs", roots, 5), ok({ kind: "too_large", size: 13 }));
  assert.deepEqual(readCodeFile(repo, "src", roots), ok({ kind: "other" }));
  for (const out of ["key", "ssh/id_ed25519"]) {
    const r = readCodeFile(repo, out, roots);
    assert.equal(r.ok, false, out);
    assert.match(r.error, /leads outside .* through a link/, out);
    assert.doesNotMatch(JSON.stringify(r), /SECRET/, out);
  }
  assert.equal(readCodeFile(repo, "dangling", roots).ok, false);
  assert.equal(readCodeFile(repo, "", roots).ok, false);
  assert.equal(readCodeFile(repo, "../jkb/src/main.rs", roots).ok, false);
  // A FIFO is not a file, and reading it does not wait for a writer.
  execFileSync("mkfifo", [path.join(repo, "pipe")]);
  assert.deepEqual(readCodeFile(repo, "pipe", roots), ok({ kind: "other" }));
});

/** A stand-in for the machine's git: what each call was asked, and canned answers. */
function standIn(answers = {}) {
  const asked = [];
  return {
    asked,
    git: {
      worktrees: async (dir, within) => (asked.push(["worktrees", dir, within]), { state: "listed", worktrees: [] }),
      changes: async (dir, within, base) => (asked.push(["changes", dir, within, base]), answers.changes ?? { state: "no_repo" }),
      file: async (dir, within, p, old, base) => (asked.push(["file", dir, within, p, old, base]), answers.file ?? { state: "no_repo" }),
    },
  };
}

test("what the window asks of git is checked before the host jkb sees it", async () => {
  const { repo, repos, roots } = tree();
  const s = standIn();
  const reads = new CodeReads(s.git, roots);
  const sha = "a".repeat(40);
  assert.deepEqual(await reads.worktrees("/home/vscode/repos/jkb"), ok({ state: "listed", worktrees: [] }));
  assert.deepEqual(await reads.changes(repo, undefined), ok({ state: "no_repo" }));
  assert.equal((await reads.changes(repo, sha)).ok, true);
  assert.equal((await reads.file(repo, "src/main.rs", undefined, sha)).ok, true);
  assert.equal((await reads.file(repo, "new.rs", "old.rs", undefined)).ok, true);
  // Every read is held to the repos directory.
  assert.deepEqual(s.asked, [
    ["worktrees", repo, repos],
    ["changes", repo, repos, undefined],
    ["changes", repo, repos, sha],
    ["file", repo, repos, "src/main.rs", undefined, sha],
    ["file", repo, repos, "new.rs", "old.rs", undefined],
  ]);
  s.asked.length = 0;
  for (const bad of [
    () => reads.worktrees("/etc"),
    () => reads.changes(repo, "main"),
    () => reads.changes(repo, `--output=/tmp/x`),
    () => reads.file(repo, "../x", undefined, undefined),
    () => reads.file(repo, "--max=1", undefined, undefined).then((r) => (r.ok ? { ok: false } : r)),
    () => reads.file(repo, "a", "/etc/passwd", undefined),
    () => reads.file(repo, "a", undefined, "HEAD"),
  ]) {
    assert.equal((await bad()).ok, false, String(bad));
  }
  // `--max=1` is a name (passed as `--path=--max=1`), so it is not refused here: only the traversal
  // and malformed bases are.
  assert.deepEqual(s.asked, [["file", repo, repos, "--max=1", undefined, undefined]]);
});

test("an answer whose top is not a repository inside the repos directory is refused, its contents unshown", async () => {
  const { top, repo, repos, roots } = tree();
  const plain = path.join(repos, "plain");
  fs.mkdirSync(plain);
  const home = path.join(top, "home");
  const sha = "a".repeat(40);
  const listed = (at) => ({ state: "listed", top: at, pin: { head: sha, changes: "b".repeat(64) }, base: sha, files: [{ status: "A", path: ".ssh/id_ed25519" }], filesTruncated: false });
  const read = (at) => ({ state: "read", top: at, new: { kind: "text", text: "SECRET\n", size: 7 } });
  // A link under the repos directory that leads out is outside too, by its real path.
  fs.symlinkSync(home, path.join(repos, "home-link"));
  for (const outside of [home, path.join(repos, "home-link"), "/", path.join(top, "missing")]) {
    const reads = new CodeReads(standIn({ changes: listed(outside), file: read(outside) }).git, roots);
    for (const r of [await reads.changes(plain, undefined), await reads.file(plain, ".ssh/id_ed25519", undefined, undefined)]) {
      assert.equal(r.ok, false, outside);
      assert.match(r.error, /not a repository inside the repos directory/, outside);
      assert.doesNotMatch(JSON.stringify(r), /SECRET|id_ed25519"/, outside);
    }
  }
  // A top inside the repos directory that does not contain the chosen directory is refused as well.
  const sibling = new CodeReads(standIn({ changes: listed(repo), file: read(repo) }).git, roots);
  assert.equal((await sibling.changes(plain, undefined)).ok, false);
  assert.equal((await sibling.file(plain, "x", undefined, undefined)).ok, false);
  // The chosen directory's own repository, or one above it inside the repos directory, is shown.
  const own = new CodeReads(standIn({ changes: listed(repo), file: read(repo) }).git, roots);
  assert.deepEqual(await own.changes(repo, undefined), ok(listed(repo)));
  assert.deepEqual(await own.file(path.join(repo, "src"), "x", undefined, undefined), ok(read(repo)));
});

test("the host jkb is asked for the changes against where HEAD left the verified tip, or the review's base", async () => {
  const { top, repo, repos } = tree();
  const home = path.join(top, "acct");
  fs.mkdirSync(path.join(home, ".cargo", "bin"), { recursive: true });
  const jkb = path.join(home, ".cargo", "bin", "jkb");
  fs.writeFileSync(jkb, "#!/bin/sh\n");
  fs.chmodSync(jkb, 0o755);
  const clone = path.join(top, "clone");
  fs.mkdirSync(clone);
  const ran = [];
  const tip = "c".repeat(40);
  const wire = JSON.parse(fs.readFileSync(path.join(here, "..", "..", "core", "test", "fixtures", "code-wire.json"), "utf8"));
  const run = async (file, args) => {
    ran.push([file, ...args]);
    const verb = args[2];
    return { code: 0, stdout: `${JSON.stringify(wire[verb === "file" ? "file" : verb])}\n`, stderr: "" };
  };
  let baseAnswer = { state: "verified", sha: tip, ref: "refs/heads/main", source: "clone", url: "u" };
  const git = machineCodeGit(home, run, clone, async () => baseAnswer);
  const r = await git.changes(repo, repos);
  assert.equal(r.state, "listed");
  assert.deepEqual(ran.pop(), [jkb, "--json", "code", "changes", "--dir", repo, "--within", repos, "--base", tip, "--fork", "--objects-from", clone]);
  const d = "d".repeat(40);
  await git.changes(repo, repos, d);
  assert.deepEqual(ran.pop(), [jkb, "--json", "code", "changes", "--dir", repo, "--within", repos, "--base", d, "--objects-from", clone]);
  const f = await git.file(repo, repos, "new.rs", "old.rs", d);
  assert.equal(f.state, "read");
  assert.deepEqual(ran.pop(), [jkb, "--json", "code", "file", "--dir", repo, "--within", repos, "--path=new.rs", "--max", String(1024 * 1024), "--old-path=old.rs", "--base", d, "--objects-from", clone]);
  // The checkouts are marked landed against the same verified base the changes are read against.
  await git.worktrees(repo, repos);
  assert.deepEqual(ran.pop(), [jkb, "--json", "code", "worktrees", "--dir", repo, "--within", repos, "--base", tip, "--objects-from", clone]);
  // No verified base: said so, and nothing is diffed against an unverified one.
  baseAnswer = { state: "unverified", message: "remote chosen by the repository" };
  assert.deepEqual(await git.changes(repo, repos), { state: "unverified", message: "remote chosen by the repository" });
  assert.equal(ran.length, 0);
  // Nor is any checkout called landed against one: the list is asked without a base.
  await git.worktrees(repo, repos);
  assert.deepEqual(ran.pop(), [jkb, "--json", "code", "worktrees", "--dir", repo, "--within", repos]);
  // No host jkb: said so, nothing run.
  fs.rmSync(jkb);
  assert.match((await git.worktrees(repo, repos)).message, /no jkb at/);
  assert.equal(ran.length, 0);
});
