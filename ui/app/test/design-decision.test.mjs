//! A design waiting on the operator, decided in its own tab (the Sessions tab design, "A design
//! waiting on you opens as a sub-tab too"), without a window: which of Approve and Reject can be
//! pressed for what jkb said the operator may fire, that Reject needs a note, that every fire names
//! the digest on screen, the "changed since you opened it" flag, and the words of an answer. Then
//! source checks that the tab draws what the design lists and fires through one gate. And the same
//! decision wherever a task opens: when the Tasks pane draws it (`decisionShown`), where *Read the
//! design* scrolls to (`lastDesignAt`), and that the pane and the sub-tab share one `DecisionBar`
//! while the Tasks tab's rows know nothing of it.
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
const read = (...p) => fs.readFileSync(path.join(renderer, ...p), "utf8");
const bar = read("sessions", "DecisionBar.tsx");
const subTab = read("sessions", "DesignDecision.tsx");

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
  const inOrder = (source, order) => {
    let at = -1;
    for (const mark of order) {
      const next = source.indexOf(mark, at + 1);
      assert.ok(next > at, `${mark} comes after the one before it`);
      at = next;
    }
  };
  // The sub-tab, top to bottom: the card, the folded design, the earlier fold (its DesignBody); then
  // its chrome: the title, the measure picker, and the bar, whose child is that DesignBody.
  inOrder(subTab.slice(subTab.indexOf("function DesignBody(")), [
    "<DesignCard",
    "<DesignFolds",
    "Earlier Design sections",
    "export function DesignDecision(",
    "design-decision-title",
    "<MeasurePicker",
    "<DecisionBar",
    'mode="always"',
    "<DesignBody",
  ]);
  // The bar: the changed mark; the Tasks pane's marks (summary, declared kinds, the decisions
  // paragraph, the changed mark); the note and the buttons; then the sub-tab's body: the changed
  // mark, the sub-tab's design (its children), the answer, and the note and buttons in the foot.
  inOrder(bar, ["changed since you opened it", "Summary: {d.summary}", "decision-kind", "design-decision-declared", "{changedMark}", "<textarea", ">\n        Approve", ">\n        Reject"]);
  inOrder(bar, ['if (mode === "always")', "{changedMark}", "{design !== null && children?.(design, shown?.operator_only ?? [])}", "{said}", '<footer className="overlay-foot design-decision-foot">{controls}</footer>']);
  assert.match(subTab, /earlier\.length > 0 &&/, "the fold only when there are earlier sections");
  assert.match(subTab, /the designer declared nothing, so it counts as touching all of them/);
  assert.match(bar, /the designer declared nothing, so it counts as touching all of them/);
  assert.doesNotMatch(subTab, /EscapedPre|<pre/, "the design is drawn by DesignText, escaped, never as a mono box");
  assert.match(subTab, /designOutline\(design\.text, design\.decisions_text\)/, "the outline is the whole text's, with jkb's decisions cut");
  assert.match(bar, /if \(design === null \|\| !GATE\.take\(uid\)\) return;/, "both buttons go through one gate");
  assert.match(bar, /GATE\.release\(uid\)/);
  assert.match(bar, /decisionOp\(uid, event, note, design\.digest\)/, "the digest on screen: the whole text's, whatever is folded");
  assert.match(bar, /if \(r\.value\.moved\) setNote\(""\);/, "only a decision that went through clears it");
  assert.match(bar, /\}, \[uid, version, reads\]\);/, "read again on every feed change and after a decision");
  for (const source of [subTab, bar]) assert.doesNotMatch(source, /op\(\{|setInterval|setTimeout/, "no new read and no polling");
});

const { render } = await (async () => {
  const outfile = path.join(work, "design-card-entry.cjs");
  await esbuild.build({
    stdin: {
      contents: `import { renderToString } from "react-dom/server";
        import { designOutline } from "@jkb/core";
        import { DesignCard, DesignFolds } from "./sessions/DesignDecision";
        export const render = (design, operatorOnly, open) => {
          const outline = designOutline(design.text, design.decisions_text);
          const folds = outline.parts.flatMap((p, n) => (p === outline.decisions || p === outline.questions ? [] : [n]));
          const card = renderToString(<DesignCard design={design} operatorOnly={operatorOnly} outline={outline} onGoTo={() => {}} />).replaceAll("<!-- -->", "");
          const parts = renderToString(<DesignFolds outline={outline} folds={folds} open={new Set(open)} onOpen={() => {}} />).replaceAll("<!-- -->", "");
          return { card, parts, outline, folds };
        };`,
      resolveDir: renderer,
      loader: "tsx",
    },
    bundle: true,
    format: "cjs",
    platform: "node",
    jsx: "automatic",
    outfile,
    logLevel: "silent",
  });
  return require(outfile);
})();

const LONG = [
  "Design (revised; after a note):",
  "",
  "Summary: the card first, the design folded under it.",
  "",
  "1. THE CARD",
  "- the summary, `bold`;",
  "- the chips.",
  "",
  "## The \u202efolds",
  "Each part its own fold.",
  "",
  "OPEN QUESTIONS (each with the answer assumed)",
  "1. Gate Approve on reading? Assumed no.",
  "",
  "Rejected",
  "- A Markdown renderer: it reflows `te\u200bxt`.",
  "",
  "Operator decisions:",
  "- flagged: the Decisions page.",
].join("\n");
const longDesign = { text: LONG, summary: "the card first, the design folded under it.", decisions_text: LONG.slice(LONG.indexOf("Operator decisions:")), digest: "d9", earlier: [] };

test("the card: summary, chips, your decisions, the open questions, and contents; the decisions drawn once", () => {
  const { card, parts } = render(longDesign, [{ kind: "flagged", describe: "it changes a flagged surface" }], []);
  assert.match(card, /class="review-summary design-card-summary">the card first, the design folded under it\.</);
  assert.match(card, /data-kind="flagged"/);
  const decisions = /data-card="decisions">([\s\S]*?)<\/div><div class="design-card-block" data-card="questions">/.exec(card)?.[1] ?? "";
  assert.match(decisions, /Your decisions/);
  assert.match(decisions, /flagged: the Decisions page\./);
  assert.doesNotMatch(decisions, /Operator decisions/, "the card names it; the label line is not drawn again");
  const questions = /data-card="questions">([\s\S]*?)<\/div><nav/.exec(card)?.[1] ?? "";
  assert.match(questions, /\(each with the answer assumed\)/);
  assert.match(questions, /Gate Approve on reading\? Assumed no\./);
  // Contents: every part, with its line count; a click opens it (the smoke presses one).
  const contents = [...card.matchAll(/data-goto="(\d+)">([\s\S]*?)<\/button><span class="muted"> (\d+)<\/span>/g)].map((m) => [m[1], m[2].replace(/<[^>]+>/g, ""), m[3]]);
  assert.deepEqual(
    contents.map(([n, , lines]) => [n, lines]),
    [
      ["0", "4"],
      ["1", "3"],
      ["2", "3"],
      ["3", "3"],
      ["4", "2"],
    ],
  );
  assert.match(contents[1][1], /^The /);
  // The decisions paragraph is drawn once: in the card, never again under it.
  assert.equal((card + parts).match(/flagged: the Decisions page\./g)?.length, 1);
  assert.equal((card + parts).match(/Gate Approve on reading/g)?.length, 1, "nor the questions");
  // Nothing in the card or the folds is a mono box.
  assert.doesNotMatch(card + parts, /<pre/);
});

test("the card says so when there are no decisions and no questions", () => {
  const plain = { text: "Design:\n\nSummary: x\n\nApproach\nDo it.", summary: "x", decisions_text: null, digest: "d1", earlier: [] };
  const { card } = render(plain, [], []);
  assert.match(card, /This design names none of your decisions/);
  assert.match(card, /It lists no open questions/);
  assert.doesNotMatch(card, /design-decision-kinds/, "no chips when none was declared");
});

test("the design under the card: the lead open, every other part a closed fold; Open all; escapes drawn apart", () => {
  const { parts, folds } = render(longDesign, [], []);
  assert.deepEqual(folds, [0, 1, 3], "every part but the questions and the decisions");
  assert.match(parts, /Summary: the card first, the design folded under it\./, "the lead, open");
  const details = [...parts.matchAll(/<details class="design-part" data-part="(\d+)"( open="")?>/g)].map((m) => [m[1], m[2] !== undefined]);
  assert.deepEqual(details, [
    ["0", false],
    ["1", false],
    ["3", false],
  ]);
  assert.match(parts, /data-open-all="open"[^>]*>Open all</);
  const opened = render(longDesign, [], [0, 1, 3]).parts;
  assert.equal(opened.match(/<details class="design-part" data-part="\d+" open="">/g)?.length, 3);
  assert.match(opened, /data-open-all="close"[^>]*>Close all</, "once every part is open, it closes them");
  // A code span is mono, and an escape inside a heading or a code span is still drawn apart.
  assert.match(parts, /<code class="design-code-span"><span>bold<\/span><\/code>/);
  assert.match(parts, /<summary><span class="design-heading-words"><span>The <\/span>[\s\S]*?class="esc"/);
  assert.match(parts, /<code class="design-code-span"><span>te<\/span>[\s\S]*?class="esc"[\s\S]*?<\/code>/);
  // Lines are never joined: each item is its own line.
  assert.match(parts, /design-item[^>]*><span class="design-marker">- <\/span><span>the summary, <\/span>/);
});

test("the Tasks pane draws the decision only once jkb says the task waits on the operator's design approval, and keeps it", () => {
  assert.equal(d.decisionShown(undefined, false), false, "nothing read yet");
  assert.equal(d.decisionShown(shown(), false), true, "in design review, with a design, Approve offered");
  assert.equal(d.decisionShown(shown({ may_fire: ["reject_design"] }), false), true, "Reject alone is a decision too");
  assert.equal(d.decisionShown(shown({ phase: "implement", may_fire: ["submit_work"], design: null }), false), false, "a task being built");
  assert.equal(d.decisionShown(shown({ design: null }), false), false, "no Design section");
  assert.equal(d.decisionShown(shown({ may_fire: ["cancel"] }), false), false, "its strategy lets the coordinator decide: not the operator's");
  // Once seen it stays, so the answer and the "no longer waiting" line are drawn after the decision.
  assert.equal(d.decisionShown(shown({ phase: "implement", may_fire: [], design: null }), true), true);
  assert.equal(d.decisionShown(undefined, true), true);
});

test("Read the design goes to the last Design heading, as jkb finds the design it governs by", () => {
  const text = "Title\n\nDesign: first try\nold\n\nDesign (revised; split): second\nnew text\n";
  const at = d.lastDesignAt(text);
  assert.deepEqual(at, { from: text.indexOf("Design (revised"), to: text.indexOf("\nnew text") });
  assert.deepEqual(d.lastDesignAt("Design: only\nbody"), { from: 0, to: "Design: only".length });
  assert.equal(d.lastDesignAt("No design here.\n  Design: indented is not a heading"), undefined);
  assert.equal(d.lastDesignAt("Designs: not one"), undefined);
});

test("one DecisionBar: the Tasks pane mounts it when waiting, the sub-tab wraps it, and the rows know nothing of it", () => {
  const pane = read("design", "TaskPane.tsx");
  assert.match(pane, /<DecisionBar\s+uid=\{task\.uid\}\s+version=\{version\}\s+mode="when-waiting"/);
  assert.match(pane, /setVersion\(\(v\) => v \+ 1\)/, "each read of the task bumps the version the bar re-reads on");
  assert.match(pane, /onDecided=\{\(\) => \{\s+void load\(\);\s+onChanged\(\);/, "a decision re-reads the pane and the plans");
  assert.match(subTab, /import \{ DecisionBar \} from "\.\/DecisionBar";/);
  // One implementation, one gate: the sub-tab neither fires nor gates on its own.
  assert.doesNotMatch(subTab, /ClickGate|decisionOp|boardOps|decodeWorkflow|decideDesign/);
  assert.equal((bar.match(/new ClickGate\(\)/g) ?? []).length, 1);
  assert.match(bar, /if \(!decisionShown\(shown, seenWaiting\)\) return null;/, "when-waiting draws nothing until it waits");
  // The rows that open a task stay ignorant: the rule is the pane's.
  const rows = [path.join("tabs", "TasksTab.tsx"), ...fs.readdirSync(path.join(renderer, "queue")).map((f) => path.join("queue", f))];
  for (const f of rows) assert.doesNotMatch(read(f), /decideDesign|DecisionBar/, `${f} decides nothing`);
});

test("the pane holds the decision until the design its text governs by is jkb's, word for word", () => {
  const body = "Title\n\nDesign: first\nold\n\nDesign (revised): second\nnew text\n\n";
  assert.equal(d.governingSection(body), "Design (revised): second\nnew text", "the last section, trimmed at its end, as jkb's governing()");
  assert.equal(d.governingSection("no design"), undefined);
  const jkbHas = { text: "Design (revised): second\nnew text" };
  assert.equal(d.screenHeld({ text: body, draft: false }, jkbHas), undefined, "the text on screen is jkb's design");
  assert.equal(d.screenHeld({ text: "Title\n\nDesign: first\nold\n", draft: false }, jkbHas), d.READING_NEW_TEXT, "the pane read the task before the design changed");
  assert.equal(d.screenHeld({ text: `${body}typed`, draft: true }, jkbHas), d.DRAFT_ON_SCREEN, "the operator's own edit is on screen");
  assert.equal(d.screenHeld(undefined, jkbHas), d.READING_NEW_TEXT, "the pane has not read the task yet");
  // Held: neither button, each saying why, while the design still waits (no blocked line).
  const held = d.decisionButtons(shown(), "a note", false, d.READING_NEW_TEXT);
  assert.deepEqual([held.approve.enabled, held.reject.enabled, held.approve.why, held.blocked], [false, false, d.READING_NEW_TEXT, undefined]);
  // A design no longer waiting says so whatever is held.
  assert.match(d.decisionButtons(shown({ phase: "implement", design: null }), "", false, d.READING_NEW_TEXT).blocked, /no longer waiting/);
});

test("a stale refusal in the pane reads the pane's text again, and the bar reads the design after it", () => {
  const pane = read("design", "TaskPane.tsx");
  assert.match(pane, /screen=\{loaded === undefined \? undefined : \{ text, draft: draft !== undefined \}\}/, "the text on screen, the draft included");
  assert.match(pane, /onStale=\{\(\) => void load\(\)\}/, "a re-read of the task, which bumps the version");
  assert.match(bar, /const held = mode === "when-waiting" && design !== null \? screenHeld\(screen, design\) : undefined;/, "only the pane holds: the sub-tab shows jkb's own text");
  assert.match(bar, /decisionButtons\(shown, note, busy, held\)/);
  assert.match(bar, /if \(!r\.ok\) onStale\?\.\(\);/, "a stale refusal asks the pane to read the task again");
  assert.match(bar, /if \(stale === undefined \|\| asked\.current === stale\) return;/, "once per digest, never a loop");
});
