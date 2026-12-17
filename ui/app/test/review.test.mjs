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
const explainFile = path.join(work, "explain.cjs");
await esbuild.build({ entryPoints: [path.join(renderer, "explain.ts")], bundle: true, format: "cjs", platform: "node", outfile: explainFile, logLevel: "silent" });
const explain = require(explainFile);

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

test("a review hidden or shown again is unconfirmed at once: Run waits for the re-check from the first frame", () => {
  assert.equal(review.confirmedAcrossShow(true, false, true), false, "shown again: unconfirmed before prefetched answers");
  assert.equal(review.confirmedAcrossShow(true, true, false), false, "hidden: unconfirmed");
  assert.equal(review.confirmedAcrossShow(true, true, true), true, "still shown: as it was");
  assert.equal(review.confirmedAcrossShow(false, true, true), false);
  const preview = { request: { id: "exec-1", state: "pending" }, hostDir: "/r", nonce: "n" };
  assert.equal(review.reviewBlocked(preview, review.confirmedAcrossShow(true, false, true)), review.RECHECKING, "so Run is blocked");
  const pane = read("executions", "RequestsPane.tsx");
  assert.match(
    pane,
    /const \[lastShown, setLastShown\] = useState\(shown\);\s*if \(lastShown !== shown\) \{\s*setLastShown\(shown\);\s*setConfirmed\(\(c\) => confirmedAcrossShow\(c, lastShown, shown\)\);\s*\}/,
    "applied while rendering, not in an effect after the frame",
  );
  // It sits before the Run gate is computed, so the same render's gate sees it.
  assert.ok(pane.indexOf("confirmedAcrossShow(c, lastShown, shown)") < pane.indexOf("reviewBlocked(preview, confirmed)"));
});

test("an open request's facts are read again on every announced change; an ended one's never", () => {
  assert.equal(review.argvFreshness("pending", 7), 7);
  assert.equal(review.argvFreshness("running", 8), 8);
  for (const s of ["finished", "declined", "refused", "expired"]) assert.equal(review.argvFreshness(s, 9), 0, s);
});

test("a prefetched preview is shown at once with Run disabled until its re-check confirms it", () => {
  const preview = { request: { id: "exec-1", state: "pending" }, hostDir: "/r", nonce: "n", checkedAt: Date.UTC(2026, 11, 10, 14, 2), computedAt: Date.UTC(2026, 11, 10, 14, 2) };
  assert.equal(review.reviewBlocked(preview, false), review.RECHECKING);
  assert.equal(review.reviewBlocked(preview, true), undefined);
  assert.equal(review.reviewBlocked(undefined, false), "Reading what would run…", "nothing shown yet: runBlocked's reason");
  assert.equal(review.reviewBlocked({ ...preview, problem: "moved" }, true), "moved");
  const clock = review.clock(preview.checkedAt);
  assert.match(clock, /^\d\d:\d\d$/);
  assert.equal(review.checkedNote(preview, false).text, `checked ${clock}, re-checking`);
  assert.equal(review.checkedNote(preview, true).text, `checked ${clock}`);
  // What the check covered is said by `explain.ts`, from the note's facts.
  const said = (p, confirmed) => explain.EXPLAIN.requests.checked(review.checkedNote(p, confirmed).facts);
  assert.match(said(preview, true), /pinned and compared with the request's pin, the program file read, and the diff/);
  assert.match(said(preview, false), new RegExp(`^Computed ahead, at ${clock}`));
  const rechecked = { ...preview, checkedAt: preview.checkedAt + 5 * 60_000 };
  assert.match(said(rechecked, true), new RegExp(`computed at ${clock}`), "a re-check says when the diff shown was taken");
  assert.equal(review.checkedNote({ ...preview, checkedAt: undefined }, true), undefined);
});

test("the overlay opens on main's prefetched preview, re-checks it, and says it as an explanation", () => {
  const pane = read("executions", "RequestsPane.tsx");
  assert.match(pane, /const kept = await window\.jkb\.exec\.prefetched\(request\.id\);/);
  assert.match(pane, /const r = await window\.jkb\.exec\.recheck\(request\.id, kept\.value\.nonce\);/, "the re-check names the preview on screen");
  assert.match(pane, /setPreview\(kept\.value\);\n\s+setConfirmed\(false\);/, "shown at once, unconfirmed");
  assert.match(pane, /setPreview\(r\.value\.preview\);\n\s+setChanged\(r\.value\.holds \? undefined : r\.value\.changed\);\n\s+setConfirmed\(true\);/);
  assert.match(pane, /const blocked = request\.state === "pending" \? reviewBlocked\(preview, confirmed\) :/);
  assert.match(pane, /<Explained text=\{EXPLAIN\.requests\.checked\(checked\.facts\)\}>\{checked\.text\}<\/Explained>/, "dotted, help cursor, says what was checked");
  assert.match(pane, /if \(request\.state === "pending"\) void open\(\);/);
  assert.match(pane, /if \(shown && !wasShown\.current && request\.state === "pending"\) void open\(\);/, "shown again: the same opening, Run waiting for the re-check");
});

test("the base line: checking while the remote is asked, then its answer or why there was none — and Run never waits for it", () => {
  const now = Date.UTC(2026, 11, 13, 15, 0);
  const sha = "e".repeat(40);
  const clone = { state: "verified", sha, ref: "refs/heads/main", source: "clone", url: "https://github.com/me/r.git", fetchedAtMs: now - 3 * 86_400_000 };
  const preview = (base) => ({ request: { id: "exec-1", state: "pending" }, hostDir: "/r", nonce: "n", base });
  // The remote's name, as the operator knows it.
  assert.equal(review.remoteName("git@github.com:me/r.git"), "GitHub");
  assert.equal(review.remoteName("https://github.com/me/r.git"), "GitHub");
  assert.equal(review.remoteName("ssh://git@gitlab.example:2222/me/r.git"), "gitlab.example");
  assert.equal(review.remoteName(undefined), "the remote");
  assert.equal(review.remoteName("/local/path"), "the remote");
  // When the clean clone last fetched.
  assert.equal(review.fetchedWhen(now, now), `today at ${review.clock(now)}`);
  assert.match(review.fetchedWhen(clone.fetchedAtMs, now), /^on \d{4}-\d\d-\d\d at \d\d:\d\d$/);
  assert.equal(review.fetchedWhen(undefined, now), "when, it cannot tell");
  // Checking: said while asking, whatever the base shown before.
  const notAsked = { state: "not_asked", offline: clone };
  const checking = review.baseLine(notAsked, true, now);
  assert.equal(checking.lead, "Checking the base with GitHub…");
  assert.equal(checking.warn, false);
  assert.match(checking.text, /the clean clone last fetched, on \d{4}-\d\d-\d\d at \d\d:\d\d\./);
  assert.equal(explain.EXPLAIN.requests.baseSaid(checking.facts), explain.EXPLAIN.requests.baseChecking);
  // Unreached: labelled, with the clone's last fetch time, and why in the explanation.
  const unreached = review.baseLine({ state: "unreached", why: "the remote did not answer within 10 seconds", offline: clone }, false, now);
  assert.equal(unreached.lead, "base not verified: could not reach the remote");
  assert.equal(unreached.warn, true);
  assert.ok(unreached.text.includes(review.fetchedWhen(clone.fetchedAtMs, now)), unreached.text);
  assert.match(explain.EXPLAIN.requests.baseSaid(unreached.facts), /\(the remote did not answer within 10 seconds\)/);
  // Without a clean clone, the HEAD label is what the diff is against, and it says so.
  const bare = review.baseLine({ state: "unreached", why: "x", offline: { state: "unverified", message: "no clone" } }, false, now);
  assert.match(bare.text, /request's own HEAD label/);
  // The remote's answer, and a remote the repository chose.
  assert.equal(review.baseLine({ ...clone, source: "ls-remote" }, false, now).lead, "Base");
  assert.equal(review.baseLine({ state: "unverified", message: "remote chosen by the repository: u" }, false, now).lead, "base unverified");
  assert.equal(review.baseLine({ state: "no_repo" }, true, now), undefined);
  assert.equal(review.baseLine(undefined, true, now), undefined);
  // Control characters from the remote's answer are escaped.
  assert.match(review.baseLine({ state: "unverified", message: "a\nb" }, false, now).text, /a\\nb/);
  // Run: confirmed by the re-check alone, whatever the base says.
  for (const base of [notAsked, { state: "unreached", why: "x", offline: clone }, { state: "unverified", message: "m" }]) {
    assert.equal(review.reviewBlocked(preview(base), true), undefined, JSON.stringify(base));
  }
});

test("the review asks the base after the preview is confirmed, says it is checking, and Run's gate ignores it", () => {
  const pane = read("executions", "RequestsPane.tsx");
  assert.match(pane, /const r = await window\.jkb\.exec\.askBase\(request\.id, p\.nonce\);/, "the ask names the preview on screen");
  assert.match(pane, /setConfirmed\(true\);\n\s+void askBase\(mine, p\.value\);/, "Check again: confirmed first, then asked");
  assert.match(pane, /setConfirmed\(true\);\n\s+void askBase\(mine, r\.value\.preview\);/, "opening: confirmed by the re-check, then asked");
  assert.match(pane, /const said = baseLine\(preview\.base, askingBase, Date\.now\(\)\);/);
  assert.match(pane, /const blocked = request\.state === "pending" \? reviewBlocked\(preview, confirmed\) :/, "Run's gate has no base in it");
  assert.doesNotMatch(pane, /askingBase[^;\n]*blocked|blocked[^;\n]*askingBase/, "and never the ask");
});

test("a request tab mounts each review and output by its request, and moves on after a run or a decline", () => {
  const tab = read("tabs", "SessionsTab.tsx");
  assert.match(tab, /<ReviewRun\s+key=\{reviewKey\(tab\)\}/, "a review is keyed by its request");
  assert.match(tab, /<OutputView key=\{reviewKey\(tab\)\}/, "an output is keyed by its request");
  assert.match(tab, /onStarted=\{\(id\) => onShows\(afterRun\(id\)\)\}/);
  assert.match(tab, /onDeclined=\{\(v\) => onShows\(afterDecline\(v\)\)\}/);
  assert.match(tab, /onShows=\{\(shows\) => setView\(\(v\) => withRequestTab\(v, row\.session, shows\)\)\}/, "what the tab shows next is the tab's");
  assert.match(tab, /const reviewed = tab\.kind === "review" \? reviewTarget\(open, tab\) : undefined;/);
  // Kept mounted while hidden, a review re-checks its preview each time it is shown again.
  assert.match(tab, /request=\{reviewed\}\s*shown=\{!hidden\}/);
  const pane = read("executions", "RequestsPane.tsx");
  assert.match(pane, /if \(preview === undefined \|\| preview\.request\.id !== request\.id \|\| preview\.nonce === undefined\) return;/, "Run acts on this request's own preview only");
  assert.match(pane, /preview: preview\.nonce as string,/, "and names it to main");
  assert.match(pane, /onStarted\?\.\(r\.value\.id\);/);
  assert.match(pane, /onDeclined\?\.\(answered\.value\);/);
  assert.match(pane, /const fresh = argvFreshness\(request\.state, version\);/);
  assert.match(pane, /\}, \[parsed, key, request\.id, request\.state, fresh\]\);/, "the card's summary re-reads on the feed's changes");
});
