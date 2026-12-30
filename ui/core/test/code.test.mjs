//! The Code tab's host reads in `@jkb/core`: what `jkb code worktrees|changes|file --json` print,
//! parsed. The wire is `fixtures/code-wire.json`, which `the_json_is_the_wire_the_app_parses` in
//! crates/jkb-cli holds the Rust side to. Runs against the emitted `dist/`.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import test from "node:test";

import { asFileSide, parseBranchesOutput, parseChangesOutput, parseFileOutput, parseWorktreesOutput } from "../dist/index.js";

const wire = JSON.parse(fs.readFileSync(path.join(import.meta.dirname, "fixtures", "code-wire.json"), "utf8"));
const out = (v) => `${JSON.stringify(v)}\n`;
const A = "a".repeat(40);

test("the worktrees are parsed from the wire", () => {
  const r = parseWorktreesOutput(0, out(wire.worktrees), "");
  assert.deepEqual(r, {
    state: "listed",
    worktrees: [
      { path: "/r/jkb", head: A, branch: "main", detached: false, bare: false, locked: false, prunable: false, landed: true },
      { path: "/c/wt", head: null, branch: null, detached: true, bare: false, locked: true, prunable: true, landed: null },
      { path: "/r/jkb/.claude/worktrees/agent-0a1b", head: "e".repeat(40), branch: null, detached: true, bare: false, locked: false, prunable: false, landed: false },
    ],
  });
  // An older host jkb says nothing of landing, and a value that is not a boolean is not one.
  const older = { dir: "/r", worktrees: [{ path: "/r", head: A }, { path: "/s", landed: "yes" }] };
  assert.deepEqual(
    parseWorktreesOutput(0, out(older), "").worktrees.map((w) => w.landed),
    [null, null],
  );
  assert.deepEqual(parseWorktreesOutput(0, out({ dir: "/x", repo: null }), ""), { state: "no_repo" });
  const failed = parseWorktreesOutput(1, "", "error: the audit refused core.fsmonitor\n");
  assert.equal(failed.state, "error");
  assert.match(failed.message, /exit 1.*core\.fsmonitor/s);
  // A head that is not an object id is not passed on as one.
  const odd = { dir: "/r", worktrees: [{ path: "/r", head: "HEAD~1" }] };
  assert.equal(parseWorktreesOutput(0, out(odd), "").worktrees[0].head, null);
});

test("the changes are parsed from the wire, renames with their old path", () => {
  const r = parseChangesOutput(0, out(wire.changes), "");
  assert.deepEqual(r, {
    state: "listed",
    top: "/r/jkb",
    pin: wire.changes.pin,
    tip: "c".repeat(40),
    base: "d".repeat(40),
    files: [
      { status: "M", path: "a.rs" },
      { status: "R", path: "new.rs", oldPath: "old.rs" },
    ],
    filesTruncated: false,
    masks: [".bashrc", ".claude/settings.json"],
  });
  // An older host jkb lists no placeholders; a malformed list is not an answer.
  const { masks: _, ...older } = wire.changes;
  assert.deepEqual(parseChangesOutput(0, out(older), "").masks, []);
  assert.equal(parseChangesOutput(0, out({ ...wire.changes, masks: [1] }), "").state, "error");
  assert.equal(parseChangesOutput(0, out({ ...wire.changes, masks: ".bashrc" }), "").state, "error");
  // Without `--fork` there is no tip.
  const exact = parseChangesOutput(0, out({ ...wire.changes, tip: null }), "");
  assert.equal(exact.state, "listed");
  assert.equal("tip" in exact, false);
  // A refusal is printed before the command fails.
  const refused = { dir: "/r", refused: { reason: "tree_changed", message: "a.rs changed while it was diffed" } };
  assert.deepEqual(parseChangesOutput(1, out(refused), "error: …"), {
    state: "refused",
    reason: "tree_changed",
    message: "a.rs changed while it was diffed",
  });
  assert.deepEqual(parseChangesOutput(0, out({ dir: "/x", repo: null }), ""), { state: "no_repo" });
  // A base that is not an object id, or a malformed file, is not an answer.
  assert.equal(parseChangesOutput(0, out({ ...wire.changes, base: "main" }), "").state, "error");
  assert.equal(parseChangesOutput(0, out({ ...wire.changes, files: [{ status: "M" }] }), "").state, "error");
  assert.equal(parseChangesOutput(null, "", "").state, "error");
});

test("each side of a file is parsed, and only text carries bytes", () => {
  assert.deepEqual(
    wire.sides.map((s) => asFileSide(s)),
    [
      { kind: "text", text: "x\n", size: 2 },
      { kind: "binary", size: 3 },
      { kind: "too_large", size: 9 },
      { kind: "link", target: "../t" },
      { kind: "absent" },
      { kind: "other" },
    ],
  );
  for (const bad of [null, {}, { kind: "text", size: 1 }, { kind: "binary" }, { kind: "binary", size: -1 }, { kind: "exe" }]) {
    assert.equal(asFileSide(bad), undefined, JSON.stringify(bad));
  }
  assert.deepEqual(parseFileOutput(0, out(wire.file), ""), {
    state: "read",
    top: "/r/jkb",
    base: "d".repeat(40),
    old: { kind: "text", text: "x\n", size: 2 },
    new: { kind: "binary", size: 3 },
  });
  // No base asked: the work tree's side alone.
  const now = parseFileOutput(0, out({ ...wire.file, base: null, old: null }), "");
  assert.deepEqual(now, { state: "read", top: "/r/jkb", new: { kind: "binary", size: 3 } });
  // A base without its side is not an answer.
  assert.equal(parseFileOutput(0, out({ ...wire.file, old: null }), "").state, "error");
  assert.deepEqual(parseFileOutput(0, out({ dir: "/x", repo: null }), ""), { state: "no_repo" });
});

test("the staging branches' facts are parsed from the wire, and nothing half-read passes", () => {
  const r = parseBranchesOutput(0, out(wire.branches), "");
  assert.equal(r.state, "read");
  assert.deepEqual(r.trunk, { name: "main", ref: "origin/main" });
  assert.deepEqual(r.branches[0], {
    name: "fleet/merged",
    local: A,
    remote: "c".repeat(40),
    exists: "both",
    ahead: 0,
    history: "shared",
    unpushed: 1,
    merged: { evidence: "merge_commit", commit: "d".repeat(40), pr: 84, reason: null },
    pr: null,
  });
  assert.deepEqual(r.branches[1].pr, { number: 91, state: "open", reason: null });
  assert.deepEqual(r.branches[2].pr, { number: null, state: "unknown", reason: "`gh` is not installed" });
  assert.equal(r.branches[2].merged.reason, "the branch's refs could not be read");
  // No trunk is an answer; a word this app does not know, or a count that is not one, is not.
  assert.equal(parseBranchesOutput(0, out({ ...wire.branches, trunk: null }), "").trunk, null);
  const bent = (f) => ({ ...wire.branches, branches: [f(structuredClone(wire.branches.branches[0]))] });
  for (const bad of [
    (b) => ({ ...b, exists: "maybe" }),
    (b) => ({ ...b, ahead: -1 }),
    (b) => ({ ...b, history: "forked" }),
    (b) => ({ ...b, local: "HEAD" }),
    (b) => ({ ...b, merged: { ...b.merged, evidence: "squashed" } }),
    (b) => ({ ...b, pr: { number: 1, state: "draft", reason: null } }),
  ]) {
    assert.equal(parseBranchesOutput(0, out(bent(bad)), "").state, "error");
  }
  // An older jkb sends no history: read as not known, never refused.
  const older = bent((b) => {
    delete b.history;
    return b;
  });
  assert.equal(parseBranchesOutput(0, out(older), "").branches[0].history, undefined);
  assert.deepEqual(parseBranchesOutput(0, out({ dir: "/x", repo: null }), ""), { state: "no_repo" });
  const failed = parseBranchesOutput(1, "", "error: the audit refused core.pager\n");
  assert.match(failed.message, /jkb code branches failed \(exit 1\).*core\.pager/s);
});
