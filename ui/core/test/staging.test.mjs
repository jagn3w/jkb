//! The In Flight view's staging rows as `@jkb/core` formats them (D38.8). Runs against `dist/`.

import assert from "node:assert/strict";
import test from "node:test";

import { formatBranchCi, formatBranchSummary, formatTaskSummary } from "../dist/index.js";

/** A staged task as `jkb staging ls --json` writes it, landable and with nothing to say. */
const staged = (extra = {}) => ({
  uid: "task:t",
  title: "T",
  status: "in_progress",
  state: "review",
  branch: "task/t",
  worktree: null,
  dirty: "no",
  commits: 2,
  reviewed: "abc123",
  review_nss: ["repos/proj/codereviews/r1"],
  review_waived: null,
  open_must_fix: 0,
  review_ok: true,
  land_blocked: null,
  ...extra,
});

test("formatTaskSummary: a land note is said last, and a row without one says nothing of it", () => {
  const note = "1 other unplanned task(s) in proj";
  assert.equal(
    formatTaskSummary(staged({ land_note: note })),
    `review · 2 commits · reviewed · ${note}`,
  );
  // Beside a hold, the note is still only a note: the hold is said first.
  assert.equal(
    formatTaskSummary(staged({ land_note: note, open_must_fix: 1, review_waived: "operator" })),
    `review · 2 commits · 1 must-fix open · review waived · ${note}`,
  );
  // Absent (a CLI that predates it) and null both say nothing.
  assert.equal(formatTaskSummary(staged()), "review · 2 commits · reviewed");
  assert.equal(formatTaskSummary(staged({ land_note: null })), "review · 2 commits · reviewed");
});

test("a staging branch's CI line: red first, then what CI has not checked, and nothing from an older CLI", () => {
  const branch = (ci) => ({ branch: "fleet/x", merged: false, ahead: 7, checkout: null, tasks: [], ...(ci === undefined ? {} : { ci }) });
  assert.equal(formatBranchCi(branch()), null);
  assert.equal(formatBranchSummary(branch()), "0 tasks · 7 commits");
  assert.equal(formatBranchCi(branch({ unverified: 0, verified_post: null, red: null })), null);
  assert.equal(formatBranchCi(branch({ unverified: 2, verified_post: null, red: null })), "2 landings not yet checked by CI");
  assert.equal(
    formatBranchCi(branch({ unverified: 0, verified_post: "1111111111111111111111111111111111111111", red: null })),
    "checked by CI through 111111111111",
  );
  const red = { seq: 5, post: "2222222222222222222222222222222222222222", failing: [{ job: "CI/ui", url: null, excerpt: "x" }] };
  assert.equal(
    formatBranchSummary(branch({ unverified: 3, verified_post: null, red })),
    "0 tasks · 7 commits · CI failed in CI/ui at 222222222222; fast landings paused",
  );
});

test("a task or branch that shares no history is said so, never counted", () => {
  assert.equal(formatTaskSummary(staged({ commits: null, unrelated_history: true })), "review · no shared history · reviewed");
  const branch = { branch: "fleet/old", merged: false, ahead: null, unrelated_history: true, checkout: null, tasks: [] };
  assert.equal(formatBranchSummary(branch), "0 tasks · shares no history with trunk");
});
