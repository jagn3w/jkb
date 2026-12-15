//! *Review changes*: the changes `design.cat` answers, laid out as diffs in their sentences, and the
//! text no approval covers. Runs against `dist/`.

import assert from "node:assert/strict";
import test from "node:test";

import { decodeDesignDoc, decodeDesignPushed, decodeDesignSettled, designOps, pushTarget, reviewItems, sentenceAround } from "../dist/index.js";

/** An approved span over `start`..`end` of `text`, its pieces given or one APPROVED piece. */
const span = (uid, text, start, end, over = {}) => ({
  uid,
  reviewer: "operator",
  anchored: true,
  start,
  end,
  text: text.slice(start, end),
  state: "APPROVED",
  demoted: false,
  pieces: [{ start, end, state: "APPROVED", removed: false, added: false, text: text.slice(start, end) }],
  approved_by: "operator",
  approved_at: null,
  steps: [],
  changes: [],
  ...over,
});

const piece = (text, start, end, state, how = {}) => ({ start, end, state, removed: false, added: false, text: text.slice(start, end), ...how });

/** `text` with the words `added` at `at` replacing approved `removed`: the span's pieces and change. */
function replaced(uid, text, at, removed, added, over = {}) {
  const end = at + added.length;
  const change = { handle: `${uid.slice(5)}.7.${at}`, span: uid, word: `7.${at}`, start: at, end, removed, added };
  return span(uid, text, 0, text.length, {
    pieces: [
      piece(text, 0, at, "APPROVED"),
      ...(removed === "" ? [] : [{ start: at, end: at, state: "PROPOSED", removed: true, added: false, text: removed }]),
      ...(added === "" ? [] : [piece(text, at, end, "PROPOSED", { added: true })]),
      piece(text, end, text.length, "APPROVED"),
    ],
    changes: [change],
    ...over,
  });
}

test("a replacement is one diff in its sentence: the removed words struck, the added words added", () => {
  const text = "First one. It writes via the daemon today. Last one.";
  const at = text.indexOf("the daemon");
  const items = reviewItems(text, [replaced("span:a1", text, at, "ops", "the daemon")]);
  assert.equal(items.length, 1);
  const [item] = items;
  assert.equal(item.kind, "change");
  assert.equal(item.key, "a1.7." + at);
  assert.equal(item.before, "It writes via ");
  assert.equal(item.removed, "ops");
  assert.equal(item.added, "the daemon");
  assert.equal(item.after, " today.");
  assert.equal(item.staged, false);
  // What approving or sending it back names comes from the answer, never built here.
  assert.equal(item.change.handle, "a1.7." + at);
  assert.equal(item.change.span, "span:a1");
});

test("a removal alone is struck through at its place, and adds nothing", () => {
  const text = "It reads rows. Done.";
  const at = text.indexOf(" rows");
  const [item] = reviewItems(text, [replaced("span:b2", text, at, " quickly", "")]);
  assert.equal(item.removed, " quickly");
  assert.equal(item.added, "");
  assert.equal(item.from, item.to);
  assert.equal(item.before, "It reads");
  assert.equal(item.after, " rows.");
});

test("a change in staged text says so: approving it reaches the plan", () => {
  const text = "It writes via the daemon.";
  const at = text.indexOf("the daemon");
  const [item] = reviewItems(text, [replaced("span:c3", text, at, "ops", "the daemon", { state: "STAGED", steps: ["step:x"] })]);
  assert.equal(item.staged, true);
});

test("text no approval covers is listed as jkb says it: new text, or a passage edited since approved", () => {
  const head = "It writes via the daemon.";
  const text = `${head}\n\nA new paragraph.\n\nOld words.`;
  const at = head.indexOf("the daemon");
  const s = replaced("span:d4", head, at, "ops", "the daemon");
  const fresh = text.indexOf("A new");
  const old = text.indexOf("Old");
  const unapproved = [
    { start: fresh, end: fresh + 16, text: "A new paragraph.", edited: false },
    { start: old, end: text.length, text: "Old words.", edited: true, span: "span:o1" },
  ];
  const items = reviewItems(text, [s], unapproved);
  assert.deepEqual(
    items.map((i) => [i.kind, i.added, i.key]),
    [
      ["change", "the daemon", s.changes[0].handle],
      ["new", "A new paragraph.", `new:${fresh}`],
      ["edited", "Old words.", `edited:${old}`],
    ],
  );
  // What approving the edited passage whole names, never shown; new text names no span.
  assert.equal(items[2].span, "span:o1");
  assert.equal(items[1].span, undefined);
  assert.equal(items[1].removed, "");
});

test("nothing is listed as new text that jkb did not say is: the screen derives none of it", () => {
  // A span whose pieces all read PROPOSED (a demoted span) is not new text by itself here.
  const text = "Demoted words.";
  const demoted = span("span:x1", text, 0, text.length, { state: "PROPOSED", demoted: true, pieces: [piece(text, 0, text.length, "PROPOSED")] });
  assert.deepEqual(reviewItems(text, [demoted]), []);
});

test("a move is listed once, with its other half: either handle settles both", () => {
  const text = "Alpha beta. Gamma delta beta.";
  const removedAt = text.indexOf(" beta.");
  const addedAt = text.lastIndexOf("beta");
  const removal = {
    handle: "f6.7.1",
    span: "span:f6",
    word: "7.1",
    start: removedAt,
    end: removedAt,
    removed: " beta",
    added: "",
    moved: { span: "span:g7", word: "8.2", start: addedAt, end: addedAt + 4 },
  };
  const insertion = {
    handle: "g7.8.2",
    span: "span:g7",
    word: "8.2",
    start: addedAt,
    end: addedAt + 4,
    removed: "",
    added: "beta",
    moved: { span: "span:f6", word: "7.1", start: removedAt, end: removedAt },
  };
  const first = span("span:f6", text, 0, 11, { changes: [removal] });
  const second = span("span:g7", text, 12, text.length, {
    pieces: [piece(text, 12, addedAt, "APPROVED"), piece(text, addedAt, addedAt + 4, "PROPOSED", { added: true }), piece(text, addedAt + 4, text.length, "APPROVED")],
    changes: [insertion],
  });
  const items = reviewItems(text, [first, second]);
  assert.equal(items.length, 1, JSON.stringify(items));
  const [item] = items;
  assert.equal(item.key, "f6.7.1");
  assert.equal(item.removed, " beta");
  assert.deepEqual(item.moved, { before: "Gamma delta ", words: "beta", after: ".", removal: false });
});

test("a move into text no span covers lists its insertion with the move", () => {
  const text = "Alpha. Moved words";
  const at = text.indexOf("Moved");
  const removal = {
    handle: "h8.7.1",
    span: "span:h8",
    word: "7.1",
    start: 5,
    end: 5,
    removed: " gone",
    added: "",
    moved: { word: "9.3", start: at, end: text.length },
  };
  // jkb leaves a move's insertion out of `unapproved`: its move's approval gives it a span.
  const items = reviewItems(text, [span("span:h8", text, 0, 6, { changes: [removal] })], []);
  assert.deepEqual(
    items.map((i) => i.kind),
    ["change"],
  );
  assert.equal(items[0].moved.words, "Moved words");
});

test("a sentence is cut at its ends, at a line break, and a long one is shortened at a word", () => {
  const text = "One. Two three four. Five.";
  const at = text.indexOf("three");
  assert.deepEqual(sentenceAround(text, at, at + 5), { start: 5, end: 20 });
  const lines = "# Heading\nbody words here\nnext line";
  const b = lines.indexOf("words");
  assert.deepEqual(sentenceAround(lines, b, b + 5), { start: 10, end: 25 });
  // A change that ends its sentence ends the context too.
  const done = text.indexOf("four.");
  assert.equal(sentenceAround(text, done, done + 5).end, done + 5);
  const long = `${"word ".repeat(60)}target ${"more ".repeat(60)}.`;
  const t = long.indexOf("target");
  const [item] = reviewItems(long, [replaced("span:i9", long, t, "x", "target")]);
  assert.ok(item.before.startsWith("…") && item.before.length <= 121, item.before);
  assert.ok(item.after.endsWith("…") && item.after.length <= 121, item.after);
});

test("a design with nothing proposed has nothing to review", () => {
  const text = "All approved.";
  assert.deepEqual(reviewItems(text, [span("span:j0", text, 0, text.length)]), []);
});

test("changes and their handles decode from design.cat, and a daemon older than them still reads", () => {
  const text = "It writes via the daemon.";
  const at = text.indexOf("the daemon");
  const s = replaced("span:k1", text, at, "ops", "the daemon");
  const doc = { uid: "design:x", title: "X", text, marked: text, version: "1.v", seq: 1, topic: "design/x", spans: [s] };
  const withNew = decodeDesignDoc({ ok: true, value: { result: "design_text", design: { ...doc, unapproved: [{ start: 0, end: 2, text: "It", edited: false }] } } });
  assert.ok(withNew.ok && withNew.value.unapproved[0].edited === false);
  assert.ok(!decodeDesignDoc({ ok: true, value: { result: "design_text", design: { ...doc, unapproved: [{ start: 0 }] } } }).ok);
  const read = decodeDesignDoc({ ok: true, value: { result: "design_text", design: doc } });
  assert.ok(read.ok);
  assert.equal(read.value.spans[0].changes[0].handle, s.changes[0].handle);
  const { changes: _, ...older } = s;
  assert.ok(decodeDesignDoc({ ok: true, value: { result: "design_text", design: { ...doc, spans: [older] } } }).ok);
  const bad = { ...s, changes: [{ ...s.changes[0], handle: 7 }] };
  assert.ok(!decodeDesignDoc({ ok: true, value: { result: "design_text", design: { ...doc, spans: [bad] } } }).ok);
});

test("approving, requesting changes and undoing are the change ops, by handle or by new text's range", () => {
  assert.deepEqual(designOps.approveChanges("design:x", "1.v", "k1.7.3"), { op: "design.approve_changes", uid: "design:x", base: "1.v", change: "k1.7.3" });
  assert.deepEqual(designOps.approveChanges("design:x", "1.v"), { op: "design.approve_changes", uid: "design:x", base: "1.v" });
  assert.deepEqual(designOps.requestChanges("design:x", "1.v", { change: "k1.7.3" }, "Why?"), {
    op: "design.request_changes",
    uid: "design:x",
    base: "1.v",
    change: "k1.7.3",
    note: "Why?",
  });
  // On all of them, and a blank note is no note: the thread then says changes were requested.
  assert.deepEqual(designOps.requestChanges("design:x", "1.v", undefined, "  "), { op: "design.request_changes", uid: "design:x", base: "1.v" });
  assert.deepEqual(designOps.undoChange("design:x", "1.v", { start: 4, end: 9 }), { op: "design.undo_change", uid: "design:x", base: "1.v", start: 4, end: 9 });
  const text = "It writes via the daemon.\n\nNew.";
  const at = text.indexOf("the daemon");
  const n = text.indexOf("New.");
  const items = reviewItems(text, [replaced("span:k1", text.slice(0, 25), at, "ops", "the daemon")], [{ start: n, end: text.length, text: "New.", edited: false }]);
  assert.deepEqual(items.map(pushTarget), [{ change: `k1.7.${at}` }, { start: n, end: text.length }]);
  const pushed = decodeDesignPushed({ ok: true, value: { result: "design_pushed", pushed: { already: false, threads: ["thread:a"] } } });
  assert.ok(pushed.ok && pushed.value.threads[0] === "thread:a");
  assert.ok(!decodeDesignPushed({ ok: true, value: { result: "design_settled", settled: { already: true } } }).ok);
  const settled = decodeDesignSettled({ ok: true, value: { result: "design_settled", settled: { already: true } } });
  assert.ok(settled.ok && settled.value.already);
  assert.ok(!decodeDesignSettled({ ok: true, value: { result: "design_span", span: {} } }).ok);
});
