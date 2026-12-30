//! Approved without you, and the operator-only design kinds, in the app: what the window has seen
//! (`sessions/approvalsSeen.ts`), the header's count and where it goes, the Decisions section's
//! sub-block with each Revisit wording, its empty state and a cancelled task's missing button, and the
//! exception line whose hover lists the kinds jkb serves.
//
// Bundled with esbuild and rendered to a string with react-dom/server, as in shell.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-approved-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry, contents) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({
    ...(contents === undefined ? { entryPoints: [entry] } : { stdin: { contents, resolveDir: path.dirname(entry), loader: "tsx" } }),
    bundle: true,
    format: "cjs",
    platform: "node",
    jsx: "automatic",
    outfile,
    logLevel: "silent",
  });
  return require(outfile);
}

const src = path.join(here, "..", "src", "renderer", "src");
const read = (...p) => fs.readFileSync(path.join(src, ...p), "utf8");
const seen = await load(path.join(src, "sessions", "approvalsSeen.ts"));

const T = Date.UTC(2026, 11, 19, 10);
const iso = (ms) => new Date(ms).toISOString();

test("seen: parsed or started afresh, a mark only moves forward, and what came before the record began counts as seen", () => {
  const fresh = seen.parseSeen(null, T);
  assert.deepEqual(fresh, { since: T, marks: {} });
  assert.deepEqual(seen.parseSeen("not json", T), fresh);
  assert.deepEqual(seen.parseSeen(JSON.stringify({ since: "x", marks: {} }), T), fresh);
  const kept = seen.parseSeen(JSON.stringify({ since: T - 5, marks: { s1: 9, bad: "x" } }), T);
  assert.deepEqual(kept, { since: T - 5, marks: { s1: 9 } });

  // The first launch does not flag history: an approval from before `since` is seen.
  assert.equal(seen.unseen(fresh, "s1", { row: 1, at: iso(T - 60_000) }), false);
  assert.equal(seen.unseen(fresh, "s1", { row: 1, at: iso(T + 60_000) }), true);
  // A mark is the newest row seen, per session; it never moves back.
  const marked = seen.withSeen(fresh, "s1", 7);
  assert.equal(seen.unseen(marked, "s1", { row: 7, at: iso(T + 1) }), false);
  assert.equal(seen.unseen(marked, "s1", { row: 8, at: iso(T + 1) }), true);
  assert.equal(seen.unseen(marked, "s2", { row: 7, at: iso(T + 1) }), true, "each session has its own mark");
  assert.equal(seen.withSeen(marked, "s1", 3), marked, "a mark never moves back");
  assert.equal(
    seen.unseenCount(marked, "s1", [
      { row: 9, at: iso(T + 3) },
      { row: 8, at: iso(T + 2) },
      { row: 7, at: iso(T + 1) },
    ]),
    2,
  );
});

const approval = (row, over = {}) => ({
  row,
  at: iso(T - 12 * 60_000),
  task: { uid: `task:${row}`, title: `Design ${row}` },
  actor: "session:s1",
  session: "s1",
  session_name: null,
  role: "coordinator",
  strategy: { name: "coordinated", version: null },
  design: "Design:\nRead it twice.\n\nOperator decisions:\n- none",
  earlier: "Design:\nRead it once.",
  diff: [
    { kind: "same", text: "Design:" },
    { kind: "removed", text: "Read it once." },
    { kind: "added", text: "Read it twice." },
  ],
  operator_decisions: "Operator decisions:\n- none",
  phase: "implement",
  building: false,
  building_since: null,
  revisit: { allowed: true, outcome: "returned", refusal: null },
  ...over,
});

test("what needs you: a new approval, or one sent back to you; every other one is already made, in jkb's order", () => {
  const rows = [
    approval(9, { phase: "implement" }),
    approval(8, { phase: "design_review" }),
    approval(7, { phase: "landed" }),
    approval(6, { phase: "cancelled" }),
    approval(5, { phase: "implement" }),
    approval(4, { phase: "design_review" }),
  ];
  const { attention, decided } = seen.splitApprovals(rows, (a) => a.row === 9 || a.row === 7);
  assert.deepEqual(
    attention.map((a) => a.row),
    [9, 8, 7, 4],
    "fresh, whatever its phase, and returned even when seen; newest first",
  );
  assert.deepEqual(
    decided.map((a) => a.row),
    [6, 5],
    "seen and cancelled, seen and building",
  );
  assert.deepEqual(seen.splitApprovals([], () => true), { attention: [], decided: [] });
});

/** The sub-block, rendered: `fresh` lists the rows new to you. */
const renderBlock = async () =>
  (
    await load(
      path.join(src, "approved-entry.tsx"),
      `import { renderToString } from "react-dom/server";
     import { ApprovedWithoutYou } from "./sessions/ApprovedWithoutYou";
     import { splitApprovals } from "./sessions/approvalsSeen";
     export const render = (approvals, fresh) => {
       const isFresh = (a) => fresh.includes(a.row);
       return renderToString(<ApprovedWithoutYou split={splitApprovals(approvals, isFresh)} error={undefined} fresh={isFresh} now={${T}} onTask={() => {}} onRevisit={() => {}} busy={false} notice={undefined} />).replaceAll("<!-- -->", "");
     };`,
    )
  ).render;

test("the sub-block: each entry with its Revisit wording, the new mark, the folds; the empty state; no Revisit for a cancelled task", async () => {
  const render = await renderBlock();
  const html = render(
    [
      approval(3),
      approval(2, {
        building: true,
        building_since: iso(T - 5 * 60_000),
        phase: "review",
        earlier: null,
        diff: [],
        operator_decisions: null,
        strategy: { name: "mine", version: 2 },
        revisit: { allowed: true, outcome: "change_task", refusal: null },
      }),
      approval(1, { phase: "cancelled", revisit: { allowed: false, outcome: null, refusal: "the task is cancelled: there is nothing to revisit" } }),
    ],
    [3],
  );
  assert.match(html, /id="agents-rules-approved"/, "the header's count scrolls here");
  const entries = [...html.matchAll(/<li class="approved-entry" data-row="(\d+)"([^>]*)>([\s\S]*?)<\/li>/g)].map((m) => ({ row: m[1], attrs: m[2], body: m[3] }));
  assert.deepEqual(
    entries.map((e) => e.row),
    ["3", "2", "1"],
    "newest first, as jkb answered: the new one, then the two already made",
  );
  const [returned, change, cancelled] = entries;
  assert.match(returned.attrs, /data-new="true"/);
  assert.match(returned.body, />new</);
  assert.doesNotMatch(change.attrs, /data-new/);
  assert.match(returned.body, /approved 12m ago by this session \(coordinator\)/);
  assert.match(returned.body, /Now: <strong>implementing<\/strong>/);
  assert.match(returned.body, /Why without you<span[^>]*>[^<]*<\/span><\/span>: coordinated lets the coordinator approve designs/);
  assert.match(returned.body, /Send back to you: nothing is built yet, so the task waits for your approval/);
  assert.match(returned.body, /<span class="diff-line diff-removed">- Read it once\.\n<\/span>/);
  assert.match(returned.body, /<span class="diff-line diff-added">\+ Read it twice\.\n<\/span>/);
  // Its decisions, as prose: the heading, then each line its own.
  assert.match(returned.body, /<div class="approved-decisions"><div class="design-prose"><h4 class="design-heading"><span>Operator decisions<\/span><\/h4><p class="design-line design-item"[^>]*><span class="design-marker">- <\/span><span>none<\/span><\/p>/);
  assert.doesNotMatch(returned.body, /<pre class="approved-(decisions|design)"/, "neither the decisions nor the design is a mono box");
  assert.match(returned.body, /<div class="approved-design">[\s\S]*?Read it twice\./, "the design, through DesignText");
  assert.match(change.body, /File a change: building began 5m ago; it carries on, and the change comes to you/);
  assert.match(change.body, /The first design for this task/);
  assert.match(change.body, /This design did not say which of your decisions it touches/);
  assert.match(change.body, /mine · v2 lets the coordinator approve designs/);
  for (const e of [returned, change]) assert.match(e.body, /Revisit…/);
  assert.doesNotMatch(cancelled.body, /Revisit|approved-revisit/, "no Revisit for a cancelled task");
  assert.match(render([], []), /No design approved without you in this session\./);
});

test("Decided: what needs you open and on top, the rest folded under Decided (N), closed; Nothing here needs you", async () => {
  const render = await renderBlock();
  const html = render([approval(5, { phase: "design_review" }), approval(4), approval(3), approval(2, { phase: "landed" }), approval(1, { phase: "cancelled" })], [4]);
  const decided = /<details class="approved-decided"( open="")?>([\s\S]*)<\/details><\/div>$/.exec(html);
  assert.ok(decided !== null, "a Decided fold");
  assert.equal(decided[1], undefined, "closed by default");
  assert.match(decided[2], /^<summary>[\s\S]*?Decided \(3\)[\s\S]*?<\/summary>/, "its count");
  const top = html.slice(0, decided.index);
  const rows = (h) => [...h.matchAll(/<li class="approved-entry" data-row="(\d+)"[^>]*><details class="approved-entry-fold"( open="")?>/g)].map((m) => [m[1], m[2] !== undefined]);
  assert.deepEqual(
    rows(top),
    [
      ["5", true],
      ["4", true],
    ],
    "returned, then new: both open",
  );
  assert.deepEqual(
    rows(decided[2]),
    [
      ["3", false],
      ["2", false],
      ["1", false],
    ],
    "each decided entry's body is folded",
  );
  // Every entry's head line is its fold's summary: title, approved by, and what it is doing now.
  assert.match(decided[2], /<summary class="approved-head">[\s\S]*?Design 3[\s\S]*?approved 12m ago[\s\S]*?Now: <strong>implementing<\/strong><\/span><\/summary>/);
  assert.doesNotMatch(top, /Nothing here needs you/);
  // Nothing needs you: said above the fold.
  const quiet = render([approval(2), approval(1)], []);
  assert.match(quiet, /data-approved="nothing-needs-you">Nothing here needs you<\/p>[\s\S]*Decided \(2\)/);
  assert.doesNotMatch(quiet, /<ul class="approved-list"><li[^>]*><details class="approved-entry-fold" open/);
  // Nothing at all: no fold.
  assert.doesNotMatch(render([], []), /approved-decided|Nothing here needs you/);
  // All new: no fold either.
  assert.doesNotMatch(render([approval(1)], [1]), /approved-decided/);
});

test("the header counts unseen approvals and opens Decisions at them; none, no count", async () => {
  const { render } = await load(
    path.join(src, "approved-header-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { SessionHeader } from "./tabs/SessionsTab";
     export const render = (f, n) => renderToString(<SessionHeader row={f.row} card={f.card} name="Parser work" need={undefined} count={0} onRole={() => {}} approvedUnseen={n} onApproved={() => {}} />).replaceAll("<!-- -->", "");`,
  );
  const S = "5b0a2f3e-0000-4000-8000-000000000009";
  const f = {
    row: { session: S, live: true, holders: [], cwd: "/w", startedAt: 1, seenAt: 2, endedAt: null, endReason: null, notify: null, needsInput: false, prompt: null },
    card: {
      summary: { session: S, state: "live", cwd: "/w", started_at_ms: 1, ended_at_ms: null, claims: 0, last_event_ms: null, stalled: false, stalled_for_ms: null },
      name: { rung: "operator", name: "Parser work" },
      branch: null,
      repo: "jkb",
      prompt: null,
      strategy: null,
      process_started_ms: 1,
      holds: [],
      agents: [],
      approved: [],
    },
  };
  globalThis.window = { jkb: {}, localStorage: { getItem: () => null, setItem: () => {} } };
  try {
    assert.match(render(f, 3), /<button type="button" class="link" data-approved="3"[^>]*>3 approved without you<\/button>/);
    assert.doesNotMatch(render(f, 0), /approved without you/);
  } finally {
    delete globalThis.window;
  }
  // Its click opens the session's Decisions and scrolls to the sub-block, the other-rules count's path.
  const tab = read("tabs", "SessionsTab.tsx");
  const wiring = /onApproved=\{\(\) => \{([\s\S]*?)\}\}/.exec(tab)?.[1] ?? "";
  assert.match(wiring, /nav\.openSession\(row\.session, \{ sub: "decisions" \}\)/);
  assert.match(wiring, /SECTION_APPROVED/);
  assert.match(tab, /const approvedUnseen = row === undefined \|\| card === undefined \? 0 : unseenCount\(seenApprovals, row\.session, card\.approved\);/);
  assert.match(tab, /approvedUnseen=\{approvedUnseen\}/);
  // The same count is the Decisions sub-tab's badge.
  assert.match(tab, /subTabBadges\(rail, \{ approvedUnseen, settingsDirty \}\)/);
  // Opening the page marks what it read seen; the rows new at opening keep their mark.
  const rules = read("sessions", "DecisionsPage.tsx");
  assert.match(rules, /markSeen\(s, newest\.row\)/);
  assert.match(rules, /const fresh = \(a: Approval\): boolean => unseen\(seenAtOpen, session, a\);/);
  assert.match(rules, /split=\{approvals === undefined \? undefined : splitApprovals\(approvals, fresh\)\}/, "the split reads the same unseen as the mark and the count");
  assert.match(rules, /fresh=\{fresh\}/);
});

test("Decisions: the exception waits for you only where the role may approve designs, and its hover lists jkb's kinds", async () => {
  const { render } = await load(
    path.join(src, "approved-rules-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { DecisionsPage } from "./sessions/DecisionsPage";
     export const render = (card, listing) => renderToString(<DecisionsPage card={card} onTask={() => {}} onChanged={async () => {}} onSettings={() => {}} strategies={listing} />).replaceAll("<!-- -->", "");`,
  );
  const S = "5b0a2f3e-0000-4000-8000-00000000000a";
  const toggles = (approves) => [
    { name: "approves_design", label: "approves designs", roles: approves, phases: [] },
    { name: "lands", label: "lands", roles: ["operator"], phases: [] },
    { name: "edits_design", label: "edits designs", roles: ["operator"], phases: [] },
  ];
  const listing = {
    default: "design-reviewed",
    strategies: [
      { name: "design-reviewed", preset: true, describe: "The operator approves each design and lands each task.", toggles: toggles(["operator"]) },
      { name: "coordinated", preset: true, describe: "The coordinator may approve designs; the operator lands each task.", toggles: toggles(["operator", "coordinator"]) },
    ],
    operator_kinds: [
      { kind: "security", describe: "it touches security boundaries (the test's words)" },
      { kind: "flagged", describe: "it changes a surface the operator has flagged (the test's words)" },
    ],
  };
  const card = (strategy) => ({
    summary: { session: S, state: "live", cwd: "/w", started_at_ms: 1, ended_at_ms: null, claims: 0, last_event_ms: null, stalled: false, stalled_for_ms: null },
    name: { rung: "operator", name: "Parser work" },
    branch: null,
    repo: "jkb",
    prompt: null,
    strategy,
    process_started_ms: 1,
    holds: [],
    agents: [{ agent_id: null, agent_type: null, role: "coordinator", role_from: "credential", grant: null, task: null, task_title: null, live: false, last_event_ms: null, started_ms: null, last_active_ms: null, ended_ms: null }],
    approved: [],
  });
  globalThis.window = { jkb: {}, localStorage: { getItem: () => null, setItem: () => {} } };
  try {
    const coordinated = render(card("coordinated"), listing);
    const may = /data-group="may"[\s\S]*?<\/div>/.exec(coordinated)[0];
    const waits = /data-group="waits"[\s\S]*?<\/div>/.exec(coordinated)[0];
    assert.match(may, /approve designs, except those that touch your decisions/);
    const exception = /<li data-decision="approve_operator_design">([\s\S]*?)<\/li>/.exec(waits)?.[1];
    assert.ok(exception !== undefined, "the exception waits for you");
    assert.match(exception, /approve designs that touch your decisions/);
    assert.match(exception, /it touches security boundaries \(the test&#x27;s words\)/, "its hover is jkb's sentences");
    assert.match(exception, /it changes a surface the operator has flagged/);
    assert.match(exception, /· always/);
    // Not an exception where the coordinator may not approve designs.
    const reviewed = render(card("design-reviewed"), listing);
    assert.doesNotMatch(reviewed, /approve_operator_design|except those that touch your decisions/);
    // The sub-block is drawn, reading what this session approved.
    assert.match(coordinated, /Approved without you/);
    assert.match(coordinated, /Reading what this session approved…/);
  } finally {
    delete globalThis.window;
  }
});
