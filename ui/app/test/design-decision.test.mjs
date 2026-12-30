//! A design waiting on the operator, decided in its own tab (the Sessions tab design, "A design
//! waiting on you opens as a sub-tab too"), without a window: which of Approve and Reject can be
//! pressed for what jkb said the operator may fire, that Reject needs a note, that every fire names
//! the digest on screen, the "changed since you opened it" flag, and the words of an answer. Then
//! source checks that the tab draws what the design lists and fires through one gate.
//
// Bundled with esbuild, as in session-page.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-design-decision-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const renderer = path.join(here, "..", "src", "renderer", "src");
const d = await load(path.join(renderer, "sessions", "decideDesign.ts"));
const source = fs.readFileSync(path.join(renderer, "sessions", "DesignDecision.tsx"), "utf8");

const design = { text: "Design:\nRead it once.", summary: "Read it once.", decisions_text: null, digest: "d1", earlier: [] };
const shown = (over = {}) => ({ uid: "task:a", phase: "design_review", may_fire: ["approve_design", "reject_design", "cancel"], operator_only: [], design, ...over });

test("Approve and Reject are offered only as jkb's may_fire says, in design review, with a design to read", () => {
  const open = d.decisionButtons(shown(), "", false);
  assert.equal(open.approve.enabled, true);
  assert.equal(open.blocked, undefined);
  assert.equal(d.decisionButtons(undefined, "a note", false).approve.enabled, false, "nothing read yet");
  assert.equal(d.decisionButtons(undefined, "a note", false).blocked, undefined, "and nothing said against it");
  const busy = d.decisionButtons(shown(), "a note", true);
  assert.equal(busy.approve.enabled || busy.reject.enabled, false, "one decision at a time");
  // The phase moved on: neither, and a line says where it is.
  const moved = d.decisionButtons(shown({ phase: "implement", may_fire: ["submit_work"], design: null }), "a note", false);
  assert.equal(moved.approve.enabled || moved.reject.enabled, false);
  assert.match(moved.blocked, /no longer waiting on a design approval: it is now /);
  // The session's strategy lets its coordinator decide: jkb does not offer the operator the events.
  const theirs = d.decisionButtons(shown({ may_fire: ["cancel"] }), "a note", false);
  assert.equal(theirs.approve.enabled || theirs.reject.enabled, false);
  assert.match(theirs.blocked, /coordinator/);
  assert.equal(theirs.approve.why, theirs.blocked, "the button's hover says the same");
  // Only one of the two offered: only that one.
  const onlyApprove = d.decisionButtons(shown({ may_fire: ["approve_design"] }), "a note", false);
  assert.deepEqual([onlyApprove.approve.enabled, onlyApprove.reject.enabled, onlyApprove.blocked], [true, false, undefined]);
  // No Design section to read: nothing to approve.
  assert.match(d.decisionButtons(shown({ design: null }), "", false).blocked, /no Design section/);
});

test("Reject needs a note; Approve does not", () => {
  const none = d.decisionButtons(shown(), "  \n ", false);
  assert.equal(none.reject.enabled, false);
  assert.equal(none.reject.why, d.REJECT_NEEDS_NOTE);
  assert.equal(none.approve.enabled, true);
  const noted = d.decisionButtons(shown(), "split the second step", false);
  assert.equal(noted.reject.enabled, true);
  assert.equal(noted.reject.why, undefined);
});

test("every decision names the design on screen, from design review, with the note when one was written", () => {
  assert.deepEqual(d.decisionOp("task:a", "approve_design", "  ", "d1"), {
    op: "workflow.fire",
    uid: "task:a",
    event: "approve_design",
    from: "design_review",
    design_digest: "d1",
  });
  assert.deepEqual(d.decisionOp("task:a", "reject_design", " split it \n", "d2"), {
    op: "workflow.fire",
    uid: "task:a",
    event: "reject_design",
    from: "design_review",
    reason: "split it",
    design_digest: "d2",
  });
});

test("the design is marked changed once its digest is not the one first shown", () => {
  assert.equal(d.changedSince(undefined, "d1"), false, "nothing opened yet");
  assert.equal(d.changedSince("d1", undefined), false, "nothing read now");
  assert.equal(d.changedSince("d1", "d1"), false);
  assert.equal(d.changedSince("d1", "d2"), true);
  assert.equal(d.isDesignChanged("stale"), true, "jkb's refusal of a digest it no longer has");
  assert.equal(d.isDesignChanged("invalid"), false);
});

test("an answer is drawn in place: what happened, or the refusal's own words", () => {
  const moved = (phase) => ({ moved: true, phase, event: null, refusal: null, revoked: 0 });
  assert.deepEqual(d.answerWords("approve_design", moved("implement")), { text: "Approved: the task is now waiting to be built.", ok: true });
  assert.equal(d.answerWords("reject_design", moved("design")).ok, true);
  assert.match(d.answerWords("reject_design", moved("design")).text, /^Rejected: /);
  assert.deepEqual(d.answerWords("approve_design", { moved: false, phase: "design_review", event: null, refusal: "only the operator", revoked: 0 }), { text: "only the operator", ok: false });
  assert.equal(d.answerWords("approve_design", { moved: false, phase: "implement", event: null, refusal: null, revoked: 0 }).ok, false);
});

test("the tab draws what the design lists, keeps the note across a re-read, and fires through one gate", () => {
  // Top to bottom: title, summary, declared kinds, the decisions paragraph, the text, the earlier fold, the note, the buttons.
  const order = ["design-decision-title", "Summary: {design.summary}", "decision-kind", "design-decision-declared", "design-decision-text", "Earlier Design sections", "<textarea", ">\n          Approve", ">\n          Reject"];
  let at = -1;
  for (const mark of order) {
    const next = source.indexOf(mark, at + 1);
    assert.ok(next > at, `${mark} comes after the one before it`);
    at = next;
  }
  assert.match(source, /design\.earlier\.length > 0 &&/, "the fold only when there are earlier sections");
  assert.match(source, /the designer declared nothing, so it counts as touching all of them/);
  assert.match(source, /<EscapedPre text=\{design\.text\}/, "the design is escaped, never rendered");
  assert.match(source, /if \(design === null \|\| !GATE\.take\(uid\)\) return;/, "both buttons go through one gate");
  assert.match(source, /GATE\.release\(uid\)/);
  assert.match(source, /decisionOp\(uid, event, note, design\.digest\)/, "the digest on screen");
  assert.match(source, /if \(r\.value\.moved\) setNote\(""\);/, "only a decision that went through clears it");
  assert.match(source, /\}, \[uid, version, reads\]\);/, "read again on every feed change and after a decision");
});
