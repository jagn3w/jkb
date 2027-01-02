//! A Design section's outline (`designOutline`): nothing is lost (the head, the lead and every
//! part's source, concatenated, are the text, over fixtures and 200 seeded random texts), each heading
//! rule fires and each near miss does not, the questions part is the last one, and the decisions part
//! is exactly jkb's `decisions_text` or nothing. The real long design (fixtures/long-design.txt, the
//! scrub design's governing section) outlines to its own sections. Runs against `dist/`.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import test from "node:test";

import { designOutline, designPart, headText, partLineCount } from "../dist/index.js";

const LONG = fs.readFileSync(path.join(import.meta.dirname, "fixtures", "long-design.txt"), "utf8");

/** jkb's `approvals::operator_decisions`: from the first line starting "Operator decisions:", trimmed at its end. */
function decisionsOf(text) {
  let offset = 0;
  for (const line of text.match(/[^\n]*\n|[^\n]+$/g) ?? []) {
    if (line.trimStart().startsWith("Operator decisions:")) return text.slice(offset).trimEnd();
    offset += line.length;
  }
  return null;
}

const whole = (o) => o.head + (o.lead?.source ?? "") + o.parts.map((p) => p.source).join("");
const headings = (o) => o.parts.map((p) => p.heading);

test("the real long design outlines to its own sections, with nothing lost", () => {
  const o = designOutline(LONG, decisionsOf(LONG));
  assert.equal(whole(o), LONG);
  assert.equal(o.head, "Design (revised; it replaces every earlier Design section above):\n");
  assert.deepEqual(headings(o), [
    "What changes from revision 2",
    "What still holds from revisions 1 and 2",
    "SUMMARY",
    "1. THE PUSH: WHAT IS SCANNED, AND WHERE EACH INPUT COMES FROM",
    "2. HOW A HOST RUN-REQUEST PUSH IS COVERED",
    "3. THE VIEW",
    "4. THE LAND-TIME SCAN: ADVISORY",
    "5. `scripts/scrub-scan.sh`",
    "6. THE HOOK",
    "FILES",
    "TESTS",
    "RECORD EDITS",
    "OPEN QUESTIONS",
    "FOLLOW-UPS",
    "Rejected",
    "Operator decisions",
  ]);
  assert.equal(o.questions?.heading, "OPEN QUESTIONS");
  assert.equal(o.decisions?.source, decisionsOf(LONG));
  assert.equal(o.parts.at(-1), o.decisions, "the decisions are the last part");
  assert.ok(o.lead !== null && o.lead.lines.some((l) => l.kind === "text" && l.text.startsWith("Operator feedback answered")));
  // The words after a heading are its part's first line.
  const view = o.parts.find((p) => p.heading === "3. THE VIEW");
  assert.deepEqual(view.lines[0], { kind: "text", text: "(kept from revision 2)", indent: 0 });
  assert.equal(
    o.parts.reduce((n, p) => n + partLineCount(p), 0) + (o.lead === null ? 0 : partLineCount(o.lead)) + 1,
    LONG.split("\n").length,
    "every line is in one part",
  );
});

test("each heading rule fires", () => {
  const cases = [
    ["# Markdown heading", "Markdown heading", ""],
    ["### Three deep", "Three deep", ""],
    ["SUMMARY. Extend the tab.", "SUMMARY", "Extend the tab."],
    ["1. WHERE IT RUNS, AND WHY", "1. WHERE IT RUNS, AND WHY", ""],
    ["FILES", "FILES", ""],
    ["RECORD EDITS (the implementer reports these)", "RECORD EDITS", "(the implementer reports these)"],
    ["OPEN QUESTIONS (each with the answer assumed)", "OPEN QUESTIONS", "(each with the answer assumed)"],
    ["TODO: the rest", "TODO", "the rest"],
    ["2) THE PUSH: WHAT IS SCANNED", "2) THE PUSH: WHAT IS SCANNED", ""],
    ["Operator decisions:", "Operator decisions", ""],
    ["Shell:", "Shell", ""],
    ["Record edits:", "Record edits", ""],
    ["Rejected", "Rejected", ""],
    ["Files and tests", "Files and tests", ""],
    ["5. `scripts/x.sh` (kept)", "5. `scripts/x.sh`", "(kept)"],
  ];
  for (const [line, heading, rest] of cases) {
    const text = `Design:\nLead line.\n\n${line}\nbody line\n`;
    const o = designOutline(text, null);
    assert.equal(whole(o), text);
    assert.deepEqual(headings(o), [heading], line);
    const first = o.parts[0].lines[0];
    if (rest === "") assert.deepEqual(first, { kind: "text", text: "body line", indent: 0 }, line);
    else assert.deepEqual(first, { kind: "text", text: rest, indent: 0 }, line);
  }
});

test("near misses are not headings", () => {
  const misses = [
    "CSS is how it is styled",
    "A six word line is plain text",
    "A short line ending in a stop.",
    "Has a `code` span",
    "Summary: one line",
    "API is short of four capitals",
    "- A list item",
    "  Indented title",
    "- R1, view neutrality",
  ];
  for (const line of misses) {
    const text = `Design:\nLead line.\n\n${line}\nbody line\n`;
    const o = designOutline(text, null);
    assert.equal(whole(o), text);
    assert.deepEqual(headings(o), [], line);
  }
  // A bare title needs a blank line before it and a non-blank one after.
  assert.deepEqual(headings(designOutline("Design:\nLead line.\nRejected\nbody\n", null)), []);
  assert.deepEqual(headings(designOutline("Design:\nLead line.\n\nRejected\n\nbody\n", null)), []);
  // Nothing inside a fence heads a part, and fenced lines are code, verbatim.
  const fenced = "Design:\nLead.\n```\n# x\nFILES\n  indented\n```\nafter\n";
  const o = designOutline(fenced, null);
  assert.deepEqual(headings(o), []);
  assert.equal(whole(o), fenced);
  assert.deepEqual(
    o.lead.lines.filter((l) => l.kind === "code"),
    [
      { kind: "code", text: "# x" },
      { kind: "code", text: "FILES" },
      { kind: "code", text: "  indented" },
    ],
  );
});

test("lines: items keep their marker and indent, text its indent, blanks are blank", () => {
  const p = designPart("- one\n  * two\n1. three\na) four\n   plain\n\nend");
  assert.deepEqual(p.lines, [
    { kind: "item", marker: "- ", text: "one", indent: 0 },
    { kind: "item", marker: "* ", text: "two", indent: 2 },
    { kind: "item", marker: "1. ", text: "three", indent: 0 },
    { kind: "item", marker: "a) ", text: "four", indent: 0 },
    { kind: "text", text: "plain", indent: 3 },
    { kind: "blank" },
    { kind: "text", text: "end", indent: 0 },
  ]);
});

test("questions is the last open-questions part; decisions is jkb's suffix exactly, or nothing", () => {
  const text = "Design: x\n\nOpen questions:\n1. a\n\nOPEN QUESTIONS (again)\n2. b\n\nOperator decisions:\n- none";
  const o = designOutline(text, "Operator decisions:\n- none");
  assert.equal(o.questions?.heading, "OPEN QUESTIONS");
  assert.equal(o.decisions?.source, "Operator decisions:\n- none");
  assert.deepEqual(o.decisions?.lines, [{ kind: "item", marker: "- ", text: "none", indent: 0 }]);
  assert.equal(whole(o), text);
  // Not a suffix: no decisions part, and the text is whole.
  const stray = designOutline(text, "Operator decisions:\n- something else");
  assert.equal(stray.decisions, null);
  assert.equal(whole(stray), text);
  // Not starting a line: no decisions part either.
  assert.equal(designOutline(text, "decisions:\n- none").decisions, null);
  assert.equal(designOutline(text, null).decisions, null);
  // The label line carrying words: they are the part's first line.
  const inline = "Design:\nLead.\nOperator decisions: none, it moves nothing.";
  const d = designOutline(inline, "Operator decisions: none, it moves nothing.").decisions;
  assert.deepEqual(d?.lines, [{ kind: "text", text: "none, it moves nothing.", indent: 0 }]);
});

/**
 * The decision brief's labels, in order, then the build detail's: jkb's `approvals::BRIEF` and
 * `approvals::BUILD`, which `submit_design` holds a design the operator decides to.
 */
const BRIEF = ["Background:", "Goals and non-goals:", "What changes for you:", "Options considered:", "Risks, security and cost:", "Open questions:"];
const BUILD = "How it is built:";

test("a briefed design outlines to its brief's parts in order, the questions its own part", () => {
  const [brief, build] = [BRIEF, BUILD];
  const text =
    "Design: Approve: read the config once.\n\n" +
    brief.map((label) => `${label}\nWhat the part says, in plain words.\n- a point\n\n`).join("") +
    `${build}\nThe files and the tests.\n\nOperator decisions:\n- flagged: x`;
  const o = designOutline(text, decisionsOf(text));
  assert.equal(whole(o), text);
  assert.equal(headText(o.head), "Approve: read the config once.");
  assert.deepEqual(headings(o), [...brief, build, "Operator decisions"].map((l) => l.replace(/:$/, "")));
  assert.equal(o.questions?.heading, "Open questions");
  assert.ok(o.questions?.source.startsWith("Open questions:\n"));
});

test("the head line: kept, and its words read; a text without one has an empty head", () => {
  assert.equal(headText("Design: do the thing\n"), "do the thing");
  assert.equal(headText("Design (revised; after a note): the rest\n"), "the rest");
  assert.equal(headText("Design:\n"), "");
  const o = designOutline("No heading line\nbody", null);
  assert.equal(o.head, "");
  assert.equal(whole(o), "No heading line\nbody");
  assert.equal(whole(designOutline("Design: only", null)), "Design: only");
  assert.equal(whole(designOutline("", null)), "");
});

test("200 seeded random texts: nothing lost, nothing reordered", () => {
  // A small deterministic generator (mulberry32), so a failure names its seed.
  const rng = (seed) => () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = seed;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  const shapes = [
    () => "",
    () => "   ",
    () => "# A heading",
    () => "SUMMARY. Words after it.",
    () => "1. THE PART: AND MORE",
    () => "Open questions:",
    () => "OPEN QUESTIONS (assumed)",
    () => "Rejected",
    () => "- an item with `code`",
    () => "  1. a nested item",
    () => "```",
    () => "plain prose that runs on for a while, as designs do.",
    () => "Operator decisions:",
    () => "\tTabbed\r",
    () => "ünïcödé — “quoted” ‮bidi",
  ];
  for (let seed = 1; seed <= 200; seed += 1) {
    const r = rng(seed);
    const n = Math.floor(r() * 40);
    const lines = [r() < 0.8 ? "Design: seeded" : "not a head"];
    for (let i = 0; i < n; i += 1) lines.push(shapes[Math.floor(r() * shapes.length)]());
    let text = lines.join("\n");
    if (r() < 0.3) text += "\n";
    const decisions = decisionsOf(text);
    const o = designOutline(text, decisions);
    assert.equal(whole(o), text, `seed ${seed}`);
    if (decisions !== null && o.decisions !== null) assert.equal(o.decisions.source, decisions, `seed ${seed}`);
    for (const p of o.parts) assert.ok(p.source.length > 0, `seed ${seed}: no empty part`);
  }
});
