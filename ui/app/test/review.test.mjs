//! The *Review & run* overlay is one request's (the Sessions tab design, "A request is shown by its
//! command"): another request's review starts from nothing, a request it acted on stays shown, a run
//! that began shows its output, and an open request's argv facts are read again on every change.
//
// The rules are `executions/review.ts`, bundled with esbuild as in sessions-workspace.test.mjs. That
// the overlay is mounted by them is checked in the source: this suite has no DOM to mount it in.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-review-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);
const renderer = path.join(here, "..", "src", "renderer", "src");
const read = (...p) => fs.readFileSync(path.join(renderer, ...p), "utf8");

const outfile = path.join(work, "review.cjs");
await esbuild.build({ entryPoints: [path.join(renderer, "executions", "review.ts")], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
const review = require(outfile);

const A = { id: "exec-1", state: "pending", session: "s" };
const B = { id: "exec-2", state: "pending", session: "s" };

test("each request's review is mounted under its own key, and an output under another", () => {
  assert.notEqual(review.reviewKey({ kind: "review", id: A.id }), review.reviewKey({ kind: "review", id: B.id }));
  assert.equal(review.reviewKey({ kind: "review", id: A.id }), review.reviewKey({ kind: "review", id: A.id, held: A }), "holding it keeps the same review");
  assert.notEqual(review.reviewKey({ kind: "review", id: A.id }), review.reviewKey({ kind: "output", id: A.id }));
});

test("the review shows the open request, or the one it acted on once it left the list", () => {
  assert.equal(review.reviewTarget([A, B], { kind: "review", id: B.id }), B);
  assert.equal(review.reviewTarget([B], { kind: "review", id: A.id }), undefined, "gone, and nothing acted on it");
  const declined = { ...A, state: "declined" };
  const after = review.afterDecline(declined);
  assert.deepEqual(after, { kind: "review", id: A.id, held: declined });
  assert.equal(review.reviewTarget([B], after), declined, "a decline that went through says so, not 'no longer waiting'");
  assert.equal(review.reviewTarget([{ ...A, state: "pending" }], after).state, "pending", "while it is open, the live row wins");
  assert.equal(review.reviewTarget([B], { kind: "review", id: B.id, held: A }), B, "a held row of another id is never shown");
  assert.equal(review.reviewTarget([A], { kind: "output", id: A.id }), undefined);
});

test("a run that began shows its output, so a fast finish never reads as 'no longer waiting'", () => {
  assert.deepEqual(review.afterRun(A.id), { kind: "output", id: A.id });
});

test("an open request's facts are read again on every announced change; an ended one's never", () => {
  assert.equal(review.argvFreshness("pending", 7), 7);
  assert.equal(review.argvFreshness("running", 8), 8);
  for (const s of ["finished", "declined", "refused", "expired"]) assert.equal(review.argvFreshness(s, 9), 0, s);
});

test("the overlay mounts each review and output by its request, and moves on after a run or a decline", () => {
  const tab = read("tabs", "SessionsTab.tsx");
  assert.match(tab, /<ReviewRun\s+key=\{reviewKey\(overlay\)\}/, "a review is keyed by its request");
  assert.match(tab, /<OutputView key=\{reviewKey\(overlay\)\}/, "an output is keyed by its request");
  assert.match(tab, /onStarted=\{\(id\) => setOverlay\(afterRun\(id\)\)\}/);
  assert.match(tab, /onDeclined=\{\(v\) => setOverlay\(afterDecline\(v\)\)\}/);
  assert.match(tab, /const reviewed = overlay\?\.kind === "review" \? reviewTarget\(requests\.open, overlay\) : undefined;/);
  const pane = read("executions", "RequestsPane.tsx");
  assert.match(pane, /if \(preview === undefined \|\| preview\.request\.id !== request\.id \|\| preview\.nonce === undefined\) return;/, "Run acts on this request's own preview only");
  assert.match(pane, /preview: preview\.nonce as string,/, "and names it to main");
  assert.match(pane, /onStarted\?\.\(r\.value\.id\);/);
  assert.match(pane, /onDeclined\?\.\(answered\.value\);/);
  assert.match(pane, /const fresh = argvFreshness\(request\.state, version\);/);
  assert.match(pane, /\}, \[parsed, key, request\.id, request\.state, fresh\]\);/, "the card's summary re-reads on the feed's changes");
});
