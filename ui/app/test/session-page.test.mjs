//! A selected session as a page of sub-tabs, without a window (the Sessions tab design, "A session is
//! a page of sub-tabs, and a rail keeps what needs you beside the terminal"): a task row's anatomy
//! (plain phase words, the phase bar, "waiting on you" only for a decision no role but the operator's
//! can make), the Work tree (landing branches, groups, landed folding, what a task waits on), the
//! rail's contents (pending requests, tasks waiting on you, unseen failures — nothing else), the
//! sub-tab each session remembers, and the header's branch. Then source checks that the terminal
//! pane is never unmounted by a sub-tab switch and that the rail keeps its width when empty.
//
// Bundled with esbuild, as in sessions-workspace.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-session-page-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const renderer = path.join(here, "..", "src", "renderer", "src");
const w = await load(path.join(renderer, "sessions", "work.ts"));
const nav = await load(path.join(renderer, "navigation.ts"));
const ex = await load(path.join(renderer, "explain.ts"));
const places = await load(path.join(renderer, "sessions", "places.ts"));
const review = await load(path.join(renderer, "executions", "review.ts"));
const read = (...p) => fs.readFileSync(path.join(renderer, ...p), "utf8");

const PHASES = ["design", "design_review", "implement", "review", "landable", "landed"];
const strategy = (name, approves = ["operator"], lands = ["operator"]) => ({
  name,
  pinned: true,
  describe: "d",
  graph: "design-gate",
  phases: PHASES,
  toggles: [
    { name: "approves_design", label: "approves designs", roles: approves },
    { name: "lands", label: "lands", roles: lands },
  ],
  repeated_rounds: 2,
  repeated_scope: "file",
  from: "default",
  from_session: null,
});
const hold = (uid, over = {}) => ({
  uid,
  title: `Task ${uid}`,
  status: "in_progress",
  phase: "implement",
  claimed: true,
  claimed_at_ms: 1,
  bound_agents: [],
  strategy: strategy("design-reviewed"),
  unreadable: null,
  branch: null,
  onto: null,
  lead: null,
  pr: null,
  waits_on: [],
  review_rounds: 0,
  ...over,
});
const agent = (over = {}) => ({
  agent_id: null,
  agent_type: null,
  role: "coordinator",
  role_from: "credential",
  assumed: false,
  grant: null,
  task: null,
  task_title: null,
  live: false,
  last_event_ms: null,
  ...over,
});
const MAIN = agent();

// ---- a task row ----------------------------------------------------------------------------------

test("a phase is said in plain words; the raw phase is kept for the explanation", () => {
  assert.equal(w.phaseWords("design", null), "designing");
  assert.equal(w.phaseWords("design_review", null), "awaiting design approval");
  assert.equal(w.phaseWords("implement", null), "implementing");
  assert.equal(w.phaseWords("review", null), "in review");
  assert.equal(w.phaseWords("landable", null), "ready to land");
  assert.equal(w.phaseWords("landed", null), "landed");
  assert.equal(w.phaseWords("from_the_future", null), "from the future", "a phase this app does not know, spaced, never dropped");
  assert.equal(w.phaseWords(null, "needs_review"), "needs review");
  assert.equal(w.phaseWords(null, null), "no phase");
  // A row says whose approval a design waits on, from its strategy's toggle: here the operator's alone.
  const row = w.taskRow(hold("a", { phase: "design_review" }), [MAIN]);
  assert.equal(row.phase, "awaiting your design approval");
  assert.equal(row.rawPhase, "design_review");
});

test("the bar has a step per phase before landed — five for the default graph — and marks how far it is", () => {
  assert.deepEqual(w.phaseBar(PHASES, "design"), { steps: PHASES.slice(0, 5), done: 0, current: 0 });
  assert.deepEqual(w.phaseBar(PHASES, "review"), { steps: PHASES.slice(0, 5), done: 3, current: 3 });
  assert.deepEqual(w.phaseBar(PHASES, "landed"), { steps: PHASES.slice(0, 5), done: 5, current: null }, "landed: every step done");
  assert.equal(w.phaseBar(PHASES, "systemic_review").current, 3, "the systemic review is drawn as the review it came from");
  assert.deepEqual(w.phaseBar(PHASES, "cancelled"), { steps: PHASES.slice(0, 5), done: 0, current: null });
  const short = ["implement", "review", "landable", "landed"];
  assert.equal(w.phaseBar(short, "review").steps.length, 3, "the strategy's own phases, not a fixed five");
  assert.equal(w.phaseBar(undefined, "implement").steps.length, 5, "an unreadable strategy is drawn against the default graph");
});

test("waiting on you only when the step's decision is the operator's alone — never guessed", () => {
  assert.equal(w.waitingOnYou(hold("a", { phase: "design_review" })), "approve its design");
  assert.equal(w.waitingOnYou(hold("a", { phase: "landable" })), "land it");
  assert.equal(w.waitingOnYou(hold("a", { phase: "implement" })), undefined, "an agent's step");
  assert.equal(
    w.waitingOnYou(hold("a", { phase: "landable", strategy: strategy("autonomous", ["operator"], ["operator", "coordinator"]) })),
    undefined,
    "a coordinator may land: not the operator's alone",
  );
  assert.equal(w.waitingOnYou(hold("a", { phase: "design_review", strategy: null, unreadable: "newer" })), undefined, "unreadable: not guessed");
  assert.equal(w.waitingOnYou(hold("a", { phase: null })), undefined);
});

test("a task the session's strategy applies to waits on you only where the widened toggles name you alone", () => {
  const wide = [
    { name: "approves_design", label: "approves designs", roles: ["operator", "coordinator"] },
    { name: "lands", label: "lands", roles: ["operator", "coordinator"] },
  ];
  const applies = { applies: true, why: null, describe: null, toggles: wide };
  const outside = { applies: false, why: "out_of_scope", describe: "it is in other, outside the scope", toggles: [] };
  assert.equal(w.waitingOnYou(hold("a", { phase: "design_review", grant: applies })), undefined, "the session may approve it now");
  assert.equal(w.waitingOnYou(hold("a", { phase: "landable", grant: applies })), undefined, "the session may land it now");
  assert.equal(w.waitingOnYou(hold("a", { phase: "landable", grant: outside })), "land it", "outside the scope: still yours");
  assert.equal(w.grantWords(hold("a", { grant: outside })), "outside this session's strategy's repositories");
  assert.equal(w.grantWords(hold("a", { grant: applies })), "this session's strategy applies");
  assert.equal(w.grantWords(hold("a", { grant: { ...outside, why: "operator_decisions" } })), "needs you for an operator decision");
  assert.equal(w.grantWords(hold("a", { grant: { ...outside, why: "from_the_future", describe: "a newer reason" } })), "a newer reason", "a reason this app does not know is jkb's words");
  assert.equal(w.grantWords(hold("a", { grant: null })), undefined, "no strategy on the session: no line");
});

test("a rail row waiting on your design approval opens the design; one waiting on a landing opens the task", () => {
  const design = w.taskRow(hold("a", { phase: "design_review" }), [MAIN]);
  assert.deepEqual(design.right, { kind: "you", what: "approve its design", key: "approve_design" });
  assert.equal(w.railOpens(design), "design");
  const land = w.taskRow(hold("b", { phase: "landable" }), [MAIN]);
  assert.equal(w.railOpens(land), "task", "a landing keeps the Work sub-tab");
  assert.equal(w.railOpens(w.taskRow(hold("c", { phase: "implement" }), [MAIN])), "task");
  // The key decides, never the words: a row whose words changed still opens the design.
  assert.equal(w.railOpens({ right: { kind: "you", what: "something else", key: "approve_design" } }), "design");
  assert.equal(w.railOpens({ right: { kind: "you", what: "approve its design", key: "land" } }), "task");
  assert.deepEqual(w.decisionOf(hold("a", { phase: "design_review" })), { key: "approve_design", what: "approve its design" });
  // The rail's task rows open through openRow; its designs are Read & decide's rows, which carry *Read & decide*.
  const pane = fs.readFileSync(path.join(renderer, "executions", "RequestsPane.tsx"), "utf8");
  assert.match(pane, /const open = \(\): void => openRow\(t, \{ onDesign, onTask \}\);/);
  assert.match(pane, /<WaitingRow key=\{d\.task\.uid\} design=\{d\}/);
  assert.match(read("sessions", "WaitingForYou.tsx"), /aria-description=\{EXPLAIN\.sessions\.decideDesign\} onClick=\{open\}>\s*Read &amp; decide/);
  const tab = read("tabs", "SessionsTab.tsx");
  assert.match(tab, /onDesign=\{openDesign\}/);
  assert.match(tab, /nav\.openSession\(row\.session, \{ request: \{ kind: "design", id: uid, title \} \}\)/, "opening a design is a jump through navigation.ts");
  assert.match(read("sessions", "WorkPage.tsx"), /hold\.phase === "design_review" && onDecide !== undefined/, "the Work page links to the same tab");
  assert.equal(
    ex.EXPLAIN.sessions.decideDesign,
    "Opens this task's design. Approving it moves the task to implement, so a builder can start. Rejecting sends it back to the designer with your note.",
  );
});

test("openRow opens a design waiting on you in its tab and anything else in Work; the rail and the terminal area's open work both go through it", async () => {
  const design = w.taskRow(hold("a", { phase: "design_review" }), [MAIN]);
  const land = w.taskRow(hold("b", { phase: "landable" }), [MAIN]);
  const opened = [];
  const to = { onDesign: (uid, title) => opened.push(["design", uid, title]), onTask: (uid) => opened.push(["task", uid]) };
  w.openRow(design, to);
  w.openRow(land, to);
  assert.deepEqual(opened, [["design", "a", "Task a"], ["task", "b"]]);

  // The terminal area's open work, drawn by OpenAndFinished: an approve_design row's title opens the
  // design, a land row's the task, and so do a finished row and a task a row names.
  const outfile = path.join(work, "TaskRows.tsx.cjs");
  await esbuild.build({ entryPoints: [path.join(renderer, "sessions", "TaskRows.tsx")], bundle: true, format: "cjs", platform: "node", jsx: "automatic", outfile, logLevel: "silent" });
  const rows = require(outfile);
  const clicked = [];
  const tree = rows.OpenAndFinished({
    work: { open: [design, land], finished: [{ uid: "f", title: "Task f", end: "landed" }] },
    onDesign: (uid, title) => clicked.push(["design", uid, title]),
    onTask: (uid) => clicked.push(["task", uid]),
  });
  const found = (el, type, out = []) => {
    if (Array.isArray(el)) for (const c of el) found(c, type, out);
    else if (el !== null && typeof el === "object" && "props" in el) {
      if (el.type === type) out.push(el);
      found(el.props.children, type, out);
    }
    return out;
  };
  const open = found(tree, rows.TaskRowView);
  assert.deepEqual(open.map((r) => r.props.row.uid), ["a", "b"]);
  for (const r of open) r.props.onOpen(r.props.row.uid);
  assert.deepEqual(clicked, [["design", "a", "Task a"], ["task", "b"]], "the terminal area's design row opens the design; its land row opens Work");
  clicked.length = 0;
  open[0].props.onGo("held");
  const [finished] = found(tree, rows.FinishedRows);
  finished.props.onOpen("f");
  assert.deepEqual(clicked, [["task", "held"], ["task", "f"]], "a task the row names, and a finished row, open the task");

  const area = read("sessions", "TerminalArea.tsx");
  assert.equal((area.match(/<OpenAndFinished work=\{work\} onTask=\{onTask\} onDesign=\{onDesign\} \/>/g) ?? []).length, 2, "both of the terminal area's states pass the design opener");
  assert.match(read("tabs", "SessionsTab.tsx"), /<TerminalArea(?:(?!\/>)[\s\S])*?onDesign=\{openDesign\}/);
});

test("a row's right slot: waiting on you first, else the agent on it with ← in a tool call, else the main agent when claimed", () => {
  const impl = agent({ agent_id: "x", agent_type: "implementer", role: "implementer", role_from: "agent_type", task: "a", live: true });
  const r = w.taskRow(hold("a"), [MAIN, impl]);
  assert.equal(r.glyph, "●");
  assert.deepEqual(r.right, { kind: "agent", name: "implementer", live: true });
  assert.deepEqual(w.taskRow(hold("a"), [MAIN]).right, { kind: "agent", name: "main agent", live: false }, "claimed, no subagent: the session itself");
  const bound = w.taskRow(hold("b", { claimed: false }), [MAIN]);
  assert.equal(bound.glyph, "○");
  assert.deepEqual(bound.right, { kind: "none" }, "bound-only with nobody on it: nothing said");
  assert.deepEqual(w.taskRow(hold("a", { phase: "landable" }), [MAIN, impl]).right, { kind: "you", what: "land it", key: "land" }, "waiting on you wins over the agent");
});

test("rows are ordered waiting on you, live, claimed, bound-only — and otherwise as held", () => {
  const live = agent({ agent_id: "x", agent_type: "reviewer", role: "reviewer", task: "live", live: true });
  const rows = [
    hold("bound", { claimed: false }),
    hold("claimed1"),
    hold("live"),
    hold("you", { phase: "landable" }),
    hold("claimed2"),
  ].map((h) => w.taskRow(h, [MAIN, live]));
  assert.deepEqual(
    w.orderRows(rows).map((r) => r.uid),
    ["you", "live", "claimed1", "claimed2", "bound"],
  );
  assert.equal(w.waitsOnWords({ waitsOn: [{ uid: "d", title: "The lexer" }] }), "waits on The lexer");
  assert.equal(w.waitsOnWords({ waitsOn: [{ uid: "d", title: "A" }, { uid: "e", title: "B" }] }), "waits on A +1");
  assert.equal(w.waitsOnWords({ waitsOn: [] }), undefined);
});

// ---- the Work tree ------------------------------------------------------------------------------

test("the Work tree: landing branches, then groups by swarm lead or branch, landed groups folded", () => {
  const impl = agent({ agent_id: "x", agent_type: "implementer", role: "implementer", task: "g1a", live: true });
  const rev = agent({ agent_id: "y", agent_type: "reviewer", role: "reviewer", task: "g2a", live: false });
  const card = {
    agents: [MAIN, impl, rev],
    holds: [
      hold("loose"),
      hold("g1a", { lead: "lead1", branch: "swarm-task/g1", onto: "fleet/x", pr: 80 }),
      hold("g1b", { lead: "lead1", branch: "swarm-task/g1", onto: "fleet/x", waits_on: [{ uid: "g1a", title: "Task g1a" }] }),
      hold("g2a", { lead: "lead2", branch: "swarm-task/g2", onto: "fleet/x", phase: "review", review_rounds: 2, pr: 83 }),
      hold("g3a", { lead: "lead3", branch: "swarm-task/g3", onto: "fleet/x", phase: "landed", status: "done" }),
      hold("solo", { branch: "task/solo", onto: "fleet/y" }),
    ],
  };
  const tree = w.workTree(card);
  assert.deepEqual(tree.map((l) => l.onto), ["fleet/x", "fleet/y", null], "work recording no landing last");
  const x = tree[0];
  assert.equal(x.pr, 83, "the newest PR its tasks record");
  assert.deepEqual(x.groups.map((g) => [g.branch, g.rows.map((r) => r.uid)]), [
    ["swarm-task/g1", ["g1a", "g1b"]],
    ["swarm-task/g2", ["g2a"]],
  ]);
  assert.equal(x.groups[0].state, "implementer working ←");
  assert.equal(x.groups[1].state, "reviewer on it · review round 2");
  assert.deepEqual(x.landed.map((g) => g.branch), ["swarm-task/g3"], "a landed group folds");
  // Its tasks are one-line finished rows behind the fold, not one joined line of every title.
  assert.deepEqual(
    x.finished.map((r) => [r.uid, r.title, r.end]),
    [["g3a", "Task g3a", "landed"]],
  );
  assert.equal(w.landedLine, undefined, "the joined landed line is gone");
  assert.deepEqual(tree[1].finished, [], "a landing with nothing landed folds nothing");
  assert.equal(x.groups[0].rows[1].waitsOn[0].uid, "g1a", "a blocked task says what it waits on");
  assert.equal(tree[2].groups[0].rows[0].uid, "loose", "a task with no branch is a group of its own");
  assert.equal(w.groupState([hold("a", { phase: "review" })], [MAIN]), "no reviewer on it");
  assert.equal(w.groupState([hold("a")], [MAIN]), "no implementer on it");
  // A finished reviewer's binding stays, but it is on nothing: the work says so, and names no one.
  const doneReviewer = agent({ agent_id: "r1", role: "reviewer", task: "a", ended_ms: 1 });
  assert.equal(w.groupState([hold("a", { phase: "review" })], [MAIN, doneReviewer]), "no reviewer on it");
  assert.equal(w.agentOn({ uid: "a", claimed: false }, [MAIN, doneReviewer]), undefined);
  assert.equal(w.agentOn({ uid: "a", claimed: true }, [MAIN, doneReviewer]), MAIN, "the session's own claim is the main agent's");
  const busy = agent({ agent_id: "r2", role: "reviewer", task: "a" });
  assert.equal(w.agentOn({ uid: "a", claimed: false }, [MAIN, doneReviewer, busy]), busy);
  assert.deepEqual(w.workTree({ agents: [], holds: [] }), []);
});

// ---- a session's work, as the terminal area draws it ---------------------------------------------

test("a session's work splits open from finished: landed by phase or done, cancelled by phase or status", () => {
  assert.equal(w.finishedAs({ phase: "landed", status: "in_progress" }), "landed");
  assert.equal(w.finishedAs({ phase: null, status: "done" }), "landed");
  assert.equal(w.finishedAs({ phase: "cancelled", status: "open" }), "cancelled");
  assert.equal(w.finishedAs({ phase: "implement", status: "cancelled" }), "cancelled");
  assert.equal(w.finishedAs({ phase: "review", status: "needs_review" }), undefined);
  const card = {
    agents: [MAIN],
    holds: [
      hold("open1"),
      hold("done", { phase: null, status: "done" }),
      hold("landed", { phase: "landed" }),
      hold("you", { phase: "landable" }),
      hold("cancelled", { phase: "cancelled" }),
      hold("cancelled2", { status: "cancelled" }),
    ],
  };
  const s = w.sessionWork(card);
  assert.deepEqual(s.open.map((r) => r.uid), ["you", "open1"], "open in row order: waiting on you first");
  assert.deepEqual(
    s.finished.map((r) => [r.uid, r.end]),
    [
      ["done", "landed"],
      ["landed", "landed"],
      ["cancelled", "cancelled"],
      ["cancelled2", "cancelled"],
    ],
    "finished in hold order",
  );
});

test("the landing counts: branches first held, null last, each with its newest PR; the Ended summary counts them", () => {
  const card = {
    agents: [MAIN],
    holds: [
      hold("a", { onto: "fleet/x", pr: 80, phase: "landed" }),
      hold("none", { phase: "landed" }),
      hold("b", { onto: "fleet/y", pr: 90, phase: "landed" }),
      hold("c", { onto: "fleet/x", pr: 87, phase: "landed" }),
      hold("d", { onto: "fleet/x", phase: "cancelled" }),
      hold("open", { onto: "fleet/z", pr: 99 }),
      hold("gone", { onto: "fleet/w", status: "cancelled" }),
    ],
  };
  const s = w.sessionWork(card);
  assert.deepEqual(s.landings, [
    { onto: "fleet/x", pr: 87, landed: 2, cancelled: 1 },
    { onto: "fleet/y", pr: 90, landed: 1, cancelled: 0 },
    { onto: "fleet/w", pr: null, landed: 0, cancelled: 1 },
    { onto: null, pr: null, landed: 1, cancelled: 0 },
  ]);
  const sum = w.endedSummary(1234, s);
  assert.equal(sum.endedAt, 1234);
  assert.deepEqual([sum.landed, sum.cancelled, sum.open], [4, 2, 1]);
  assert.deepEqual(
    sum.landings.map((l) => l.onto),
    ["fleet/x", "fleet/y", null],
    "a landing where nothing landed is not said to have landed anything",
  );
  assert.deepEqual(w.endedSummary(null, w.sessionWork({ agents: [], holds: [] })), { endedAt: null, landings: [], landed: 0, cancelled: 0, open: 0 });
});

test("an ended agent is on nothing; a claimed open task of an ended session is a resume's to pick up", () => {
  const ended = agent({ ended_ms: 5 });
  const endedSub = agent({ agent_id: "s", role: "implementer", task: "a", ended_ms: 4 });
  assert.equal(w.agentOn({ uid: "a", claimed: true }, [ended]), undefined, "an ended main agent works on nothing");
  assert.equal(w.agentOn({ uid: "a", claimed: true }, [ended, endedSub]), undefined, "nor does an ended subagent");
  assert.deepEqual(w.taskRow(hold("a"), [ended]).right, { kind: "resume" }, "the session claims it and has ended");
  assert.deepEqual(w.taskRow(hold("a"), [agent({ ended_ms: null })]).right, { kind: "agent", name: "main agent", live: false }, "live: the main agent, as before");
  assert.deepEqual(w.taskRow(hold("a", { phase: "landable" }), [ended]).right, { kind: "you", what: "land it", key: "land" }, "waiting on you outranks resume");
  assert.deepEqual(w.taskRow(hold("b", { claimed: false }), [ended]).right, { kind: "none" }, "not claimed: not a resume's work");
  const live = agent({ agent_id: "x", role: "implementer", task: "a", live: true });
  assert.deepEqual(w.taskRow(hold("a"), [ended, live]).right, { kind: "agent", name: "implementer", live: true }, "a running subagent is on it");
});

test("the header's branch is the checkout's alone; else how many its claimed tasks are on, never one of them", () => {
  assert.equal(w.branchWords({ branch: "task/x", holds: [hold("a", { branch: "other" })] }), "task/x");
  assert.equal(w.branchWords({ branch: null, holds: [hold("a", { branch: "b1" }), hold("b", { branch: "b2" }), hold("c", { branch: "b1" })] }), "2 branches");
  assert.equal(w.branchWords({ branch: null, holds: [hold("a", { branch: "b1" })] }), "1 branch", "even one is not called the session's branch");
  assert.equal(w.branchWords({ branch: null, holds: [hold("a", { branch: "b1", claimed: false })] }), undefined, "bound-only tasks are not its claims");
  assert.equal(w.branchWords({ branch: null, holds: [] }), undefined);
});

// ---- the rail ------------------------------------------------------------------------------------

test("the rail holds pending requests, tasks waiting on you and unseen failures of this session — nothing else", () => {
  const S = "s";
  const req = (id, state, over = {}) => ({ id, state, session: S, argv: ["x"], ...over });
  const open = [req("exec-3", "pending"), req("exec-1", "running"), req("exec-2", "pending", { session: "other" }), req("exec-4", "pending")];
  const ended = [
    req("exec-9", "finished", { unseen: true }),
    req("exec-8", "finished"),
    req("exec-7", "finished", { unseen: true, session: "other" }),
    req("exec-6", "finished", { unseen: true }),
    req("exec-9", "finished", { unseen: true }),
  ];
  const card = { agents: [MAIN], holds: [hold("a"), hold("b", { phase: "landable" }), hold("c", { phase: "design_review" })] };
  const rail = w.railOf({ session: S, open, ended, unseen: (v) => v.unseen === true, card });
  assert.deepEqual(rail.requests.map((v) => v.id), ["exec-3", "exec-4"], "pending only: a running request needs nothing of you");
  assert.deepEqual(rail.tasks.map((r) => [r.uid, r.right.what]), [["b", "land it"]], "its landings waiting on you");
  assert.deepEqual(rail.designs.map((r) => [r.uid, r.right.what]), [["c", "approve its design"]], "its designs waiting on you, split out for Read & decide");
  assert.deepEqual(rail.failures.map((v) => v.id), ["exec-9", "exec-6"], "unseen failures, newest first, once each");
  assert.equal(rail.count, 6, "the count is unchanged by the split: the header and the badges read the same number");
  const quiet = w.railOf({ session: S, open: [], ended: [], unseen: () => false, card: { agents: [MAIN], holds: [hold("a")] } });
  assert.deepEqual([quiet.requests, quiet.tasks, quiet.designs, quiet.failures, quiet.count], [[], [], [], [], 0]);
  assert.equal(w.railOf({ session: S, open, ended: [], unseen: () => false, card: undefined }).tasks.length, 0, "no card yet: no tasks");
});

test("a pending landing sits in the rail's landings, and neither the rail's count nor the Terminal badge counts it", () => {
  const S = "s";
  const req = (id, state, over = {}) => ({ id, state, session: S, argv: ["x"], ...over });
  const land = { kind: "land", land: { repo: "jkb", branch: "b", onto: "staging" } };
  const open = [req("exec-3", "pending"), req("exec-5", "pending", land), req("exec-6", "pending", { ...land, session: "other" })];
  const rail = w.railOf({ session: S, open, ended: [], unseen: () => false, card: undefined });
  assert.deepEqual(rail.requests.map((v) => v.id), ["exec-3"], "the run request waits on you");
  assert.deepEqual(rail.landings.map((v) => v.id), ["exec-5"], "this session's landing, waiting on the land runner");
  assert.equal(rail.count, 1, "a landing needs nothing of you");
  const only = w.railOf({ session: S, open: [req("exec-5", "pending", land)], ended: [], unseen: () => false, card: undefined });
  assert.equal(only.count, 0);
  assert.deepEqual(w.subTabBadges(only), {}, "no Terminal badge for a landing alone");
});

test("the sub-tab row's badges, only where something waits: the rail's count on Terminal, waiting tasks on Work, a dot on History", () => {
  const rail = { requests: [{}], tasks: [{}], designs: [{}], failures: [{}], count: 4 };
  assert.deepEqual(w.subTabBadges(rail), {
    terminal: { kind: "count", n: 4, alert: true },
    work: { kind: "count", n: 2, alert: true },
    history: { kind: "dot" },
  }, "Work counts its landings and its designs waiting on you, as before the rail split them");
  assert.deepEqual(w.subTabBadges({ requests: [], tasks: [], designs: [], failures: [], count: 0 }), {}, "work merely in flight is not news");
});

test("the rail's switch: Run requests when both positions hold something, Read & decide when only designs wait, the picked one when set", () => {
  const rail = (over = {}) => ({ requests: [], tasks: [], designs: [], failures: [], ...over });
  const wd = (uid) => ({ task: { uid } });
  const both = w.railSwitch({ rail: rail({ requests: [{}] }), waiting: [wd("d")], elsewhere: [], picked: undefined });
  assert.deepEqual(both, { shown: "requests", requestsCount: 1, decideCount: 1 }, "a session blocked on a run request cannot move");
  assert.equal(w.railSwitch({ rail: rail(), waiting: [wd("d")], elsewhere: [], picked: undefined }).shown, "decide", "only designs wait");
  assert.equal(w.railSwitch({ rail: rail(), waiting: [], elsewhere: [], picked: undefined }).shown, "requests", "nothing waits: Run requests");
  assert.equal(w.railSwitch({ rail: rail({ requests: [{}] }), waiting: [wd("d")], elsewhere: [], picked: "decide" }).shown, "decide", "the picked position wins");
  assert.equal(w.railSwitch({ rail: rail(), waiting: [wd("d")], elsewhere: [], picked: "requests" }).shown, "requests", "even over an empty one");
  const counted = w.railSwitch({ rail: rail({ requests: [{}], tasks: [{}], failures: [{}] }), waiting: [], elsewhere: [{}, {}], picked: undefined });
  assert.equal(counted.requestsCount, 5, "this session's requests, landings and failures, and the requests in other sessions");
  assert.equal(w.railSwitch({ rail: rail(), waiting: [], elsewhere: [{}], picked: undefined }).shown, "requests", "a request in another session is under Run requests");
});

test("Read & decide counts a design held here and listed by workflow.waiting once", () => {
  const held = { uid: "d1", title: "Held", hold: hold("d1", { phase: "design_review" }) };
  const sw = w.railSwitch({ rail: { requests: [], tasks: [], designs: [held], failures: [] }, waiting: [{ task: { uid: "d1" } }, { task: { uid: "d2" } }], elsewhere: [], picked: undefined });
  assert.equal(sw.decideCount, 2);
});

test("the switch's position, per window: none on a session not visited, kept once opened, and a pick moves every visited session", () => {
  let at = new Map();
  assert.equal(w.railPicked(at, "a"), undefined, "not visited: it opens where something waits");
  at = w.railOpened(at, "a", "decide");
  assert.equal(w.railPicked(at, "a"), "decide", "kept: a request arriving only moves a count");
  assert.equal(w.railOpened(at, "a", "requests"), at, "a second opening does not move it");
  at = w.railOpened(at, "b", "requests");
  at = w.railPickedIn(at, "b", "decide");
  assert.deepEqual([w.railPicked(at, "a"), w.railPicked(at, "b")], ["decide", "decide"], "the one last picked, wherever you go");
  assert.equal(w.railPicked(at, "c"), undefined, "a pick does not decide a session not yet visited");
  const one = w.railPickedIn(new Map(), "c", "requests");
  assert.deepEqual([...one], [["c", "requests"]]);
});

test("Read & decide's rows: this session's first, then newest submission first, each design once", () => {
  const S = "s";
  const held = { uid: "h1", title: "Held here", hold: hold("h1", { phase: "design_review", operator_only: ["security"] }) };
  const heldListed = { uid: "h2", title: "Held and listed", hold: hold("h2", { phase: "design_review" }) };
  const wd = (uid, at, session, over = {}) => ({ task: { uid, title: `T ${uid}` }, repo: "jkb", submitted_at: at, submitted_by: "x", session, operator_only: [], ...over });
  const waiting = [
    wd("o1", "2027-01-02T10:00:00Z", "other"),
    wd("n1", "2027-01-02T09:00:00Z", null),
    wd("h2", "2027-01-01T08:00:00Z", "other", { repo: "site" }),
    wd("m1", "2027-01-02T07:00:00Z", S),
    wd("o2", "2027-01-02T11:00:00Z", "other"),
  ];
  const rows = w.decideRows([held, heldListed], waiting, S);
  assert.deepEqual(rows.map((r) => r.task.uid), ["m1", "h2", "h1", "o2", "o1", "n1"]);
  assert.deepEqual(rows.map((r) => r.here), [true, true, true, false, false, false]);
  const h2 = rows.find((r) => r.task.uid === "h2");
  assert.deepEqual([h2.repo, h2.session, h2.submitted_at], ["site", "other", "2027-01-01T08:00:00Z"], "a held design workflow.waiting names takes its facts from there");
  const h1 = rows.find((r) => r.task.uid === "h1");
  assert.deepEqual([h1.submitted_at, h1.session, h1.operator_only], [null, S, ["security"]], "held only: the card's facts");
});

test("Decisions counts the approvals you have not seen, alert-coloured; Settings carries a dot while its draft is dirty; Agents nothing", () => {
  const quiet = { requests: [], tasks: [], designs: [], failures: [], count: 0 };
  assert.deepEqual(w.subTabBadges(quiet, { approvedUnseen: 2, settingsDirty: true }), {
    decisions: { kind: "count", n: 2, alert: true },
    settings: { kind: "dot" },
  });
  assert.deepEqual(w.subTabBadges(quiet, { approvedUnseen: 0, settingsDirty: false }), {});
  assert.match(ex.EXPLAIN.sessions.badge("settings", { kind: "dot" }), /not saved yet/);
  assert.doesNotMatch(ex.EXPLAIN.sessions.badge("settings", { kind: "dot" }), /run/, "the Settings dot is not History's");
  assert.match(ex.EXPLAIN.sessions.badge("decisions", { kind: "count", n: 2, alert: true }), /^2 designs this session approved without you/);
});

// ---- the sub-tabs -------------------------------------------------------------------------------

test("each session remembers its sub-tab, the Terminal by default; a jump opens the sub-tab that shows it", () => {
  assert.deepEqual([...w.SUB_TABS], ["terminal", "work", "history", "decisions", "agents", "settings"]);
  assert.deepEqual(
    w.SUB_TABS.map((t) => w.SUB_TAB_LABEL[t]),
    ["Terminal", "Work", "History", "Decisions", "Agents", "Settings"],
  );
  let m = new Map();
  assert.equal(w.subTabOf(m, "s1"), "terminal");
  assert.equal(w.subTabOf(m, undefined), "terminal");
  m = w.withSubTab(m, "s1", "work");
  m = w.withSubTab(m, "s2", "history");
  assert.equal(w.subTabOf(m, "s1"), "work");
  assert.equal(w.subTabOf(m, "s2"), "history", "each session its own");
  assert.equal(w.withSubTab(m, "s1", "work"), m, "unchanged: the same memory");
  assert.equal(w.subTabFor("task"), "work");
  assert.equal(w.subTabFor("run"), "history");
  assert.equal(w.subTabFor("event"), "history");
  assert.equal(w.isSubTab("agents"), true, "a remembered or Back-recorded Agents & rules opens the Agents page");
  assert.equal(w.isSubTab("decisions"), true);
  assert.equal(w.isSubTab("settings"), true);
  assert.equal(w.isSubTab("requests"), false);
});

test("Decisions: each strategy once with its task count, the unreadable apart, the operator as plain 'you'", () => {
  const { blocks, unreadable } = w.rulesOf([
    hold("a"),
    hold("b", { strategy: strategy("autonomous") }),
    hold("c"),
    hold("d", { strategy: null, unreadable: "a newer spec" }),
  ]);
  assert.deepEqual(blocks.map((b) => w.rulesLine(b, "s1")), ["design-reviewed · 2 tasks · app default", "autonomous · 1 task · app default"]);
  assert.deepEqual(unreadable.map((h) => h.uid), ["d"]);
  assert.equal(w.whoWords(["operator", "coordinator"]), "you, coordinator");
  assert.equal(w.whoWords([]), "nobody");
  // Acts as: the credential on the line, its provenance behind the ⓘ.
  assert.equal(w.credentialWords(agent()), "container credential");
  assert.equal(w.credentialWords(agent({ grant: 7 })), "role token (grant 7)");
  assert.equal(w.credentialWords(agent({ role_from: "container_default", grant: 3 })), "container credential (assumed)");
  assert.equal(w.credentialWords(agent({ role_from: "agent_type", agent_type: "reviewer" })), "agent type reviewer");
  assert.equal(w.mustAskLine, undefined, "Must ask you is gone: Decisions reads the session's own strategy");
});

test("Decisions: each Rules block names where its strategy came from, one origin a block", () => {
  const mine = { ...strategy("autonomous"), from: "session", from_session: "s1" };
  const { blocks } = w.rulesOf([
    hold("a", { strategy: mine }),
    hold("b", { strategy: { ...strategy("autonomous"), from: "default" } }),
    hold("c", { strategy: { ...strategy("coordinated"), from: "operator" } }),
    hold("d", { strategy: { ...strategy("coordinated"), from: "session", from_session: "s2" } }),
    hold("e", { strategy: mine }),
  ]);
  assert.deepEqual(blocks.map((b) => w.rulesLine(b, "s1")), [
    "autonomous · 2 tasks · this session",
    "autonomous · 1 task · app default",
    "coordinated · 1 task · pinned by you",
    "coordinated · 1 task · another session",
  ]);
});

test("the strategy picker says who approves designs and who lands", () => {
  const toggles = [
    { name: "approves_design", label: "approves designs", roles: ["operator", "coordinator"] },
    { name: "lands", label: "lands", roles: ["operator"] },
  ];
  assert.equal(w.togglesWords(toggles), "Approves designs: you, coordinator. Lands: you.");
  assert.equal(w.togglesWords(undefined), "", "an older jkb lists no toggles");
  assert.equal(w.strategyOptionWords({ name: "coordinated", describe: "The coordinator approves.", toggles }), "coordinated — The coordinator approves. Approves designs: you, coordinator. Lands: you.");
});

test("a strategy's scope starts at what it applies in now, else the session's own repository, never all of them", () => {
  assert.deepEqual(w.initialScope({ grant: { repos: ["a", "b"] }, repo: "c" }, ["a", "b", "c"]), ["a", "b"]);
  assert.deepEqual(w.initialScope({ grant: null, repo: "c" }, ["a", "b", "c"]), ["c"]);
  assert.deepEqual(w.initialScope({ grant: null, repo: "z" }, ["a", "b"]), [], "a repository jkb does not know is not picked");
  assert.deepEqual(w.initialScope({ grant: null, repo: null }, ["a", "b"]), []);
});

// ---- the page, as drawn -------------------------------------------------------------------------

test("no sub-tab switch unmounts the terminal pane: it is mounted once, unconditionally, and the sub-tabs cover it", () => {
  const tab = read("tabs", "SessionsTab.tsx");
  assert.equal((tab.match(/<TerminalPane \/>/g) ?? []).length, 1, "one terminal pane");
  assert.match(
    tab,
    /<div className="session-stage" inert=\{covered\}>\s*\{\/\*[\s\S]*?\*\/\}\s*<TerminalPane \/>/,
    "the stage's first child, behind no condition",
  );
  // The pane's slot does not depend on the sub-tab: the page is a sibling drawn over the body.
  const stage = tab.slice(tab.indexOf('<div className="session-stage" inert={covered}>'), tab.indexOf('<aside className="needs-rail"'));
  assert.doesNotMatch(stage, /\bsub [!=]==|\bsub\)|\{sub\}/, "nothing in the stage reads the sub-tab");
  assert.match(tab, /const page = pageOf\(row !== undefined, sub, other\);/);
  assert.match(tab, /\{page !== undefined && requestIdOf\(page\) === undefined && \(\s*<div className="subtab-page"/);
  const css = read("styles", "sessions.css");
  assert.match(css, /\.subtab-page \{\s*position: absolute;\s*inset: 0;/, "a page covers the body, taking no room from the stage");
  assert.match(css, /\.session-header-slot \{\s*flex: none;\s*height: 34px;/, "the header line's height is fixed");
  assert.match(css, /\.session-subtabs-slot \{\s*flex: none;\s*height: 30px;/, "and so is the sub-tab row's");
});

test("the rail keeps its width when empty: the body's columns are the stage and a fixed rail, whatever it holds", () => {
  const css = read("styles", "sessions.css");
  assert.match(css, /--rail-width: 300px;/);
  assert.match(css, /\.session-body \{[^}]*grid-template-columns: minmax\(0, 1fr\) var\(--rail-width\);/);
  assert.match(css, /\.needs-rail \{\s*width: var\(--rail-width\);/);
  const tab = read("tabs", "SessionsTab.tsx");
  // The rail is drawn for every state — no session, an empty rail — so the column never collapses.
  assert.match(tab, /<aside className="needs-rail" aria-label="Needs you" inert=\{covered\}>\s*\{row === undefined \|\| rail === undefined \? \(\s*<p className="muted rail-empty">No pending requests<\/p>/);
  const pane = read("executions", "RequestsPane.tsx");
  assert.match(pane, /own === 0 && <p className="muted rail-empty">No pending requests<\/p>/);
});

test("a jump into a session's task goes through navigation.ts and opens the Work sub-tab; a run opens its output", () => {
  const tab = read("tabs", "SessionsTab.tsx");
  assert.match(tab, /nav\.openSession\(row\.session, \{ sub: subTabFor\("task"\), task: uid \}\)/);
  assert.match(tab, /link\.kind === "run" \? openRequest\("output", link\.id\) : historyJump\(link\)/, "a run's output opens in its request tab");
  assert.match(tab, /<SessionHistoryPanel\s+key=\{row\.session\}\s+session=\{row\.session\}/, "the History sub-tab is the one-journal component");
  assert.doesNotMatch(tab, /aria-label="Timeline"|kind: "timeline"|kind: "holds"/, "no history overlay, no holds overlay");
});

// ---- Back through the History sub-tab --------------------------------------------------------------

/**
 * A window's Sessions tab driven ONLY by the functions the real code calls — `afterSessionAsk` (the
 * session-request effect), `afterTimelineAsk` (the timeline-request effect), `restoreOf` (App.tsx's
 * `back`), `pageOf` and `sessionPlace` (what the tab draws and reports) — with the real `BackHistory`.
 * This driver adds no rule of its own: it only holds the state and calls them in the order the
 * window does. `pane()` is what the History sub-tab hands its `TimelinePane` (`show={other}`).
 */
function sessionsWindow() {
  let view = w.EMPTY_VIEW;
  let selected;
  const h = new nav.BackHistory();
  const sub = () => w.subTabOf(view.subs, selected);
  const page = () => w.pageOf(selected !== undefined, sub(), view.other);
  const report = () =>
    h.report(
      w.sessionPlace({
        session: selected,
        sub: sub(),
        page: page(),
        task: selected === undefined ? undefined : view.tasks.get(selected),
        other: view.other,
        name: selected,
        tabs: w.requestTabsOf(view, selected),
      }),
      (p) => w.sessionPlaceExists(view, p, () => true),
    );
  const sessionAsk = (req) => {
    selected = req.session;
    view = w.afterSessionAsk(view, req);
    report();
  };
  const timelineAsk = (req) => {
    const step = w.afterTimelineAsk(view, req, selected);
    if (step.pick !== undefined) selected = step.pick;
    view = step.view;
    report();
  };
  return {
    h,
    page,
    /** What History's `TimelinePane` is given; `undefined` while History shows the session's own history. */
    pane: () => (page() === "history" ? view.other : undefined),
    /** `nav.openSession(session, at)`: a jump within the tab, then the request. */
    openSession: (session, at = {}) => {
      h.jump("sessions", "sessions", nav.opensSubTab(at));
      sessionAsk({ session, ...at });
    },
    /** The session shown, and its sub-tab. */
    selected: () => selected,
    sub,
    /** The sub-tab row, as drawn: the fixed four, then the session's request tabs, labelled. */
    row: () => w.subTabsOf(view, selected).map((t) => w.subTabLabel(t, w.requestTabsOf(view, selected))),
    /** The shown session's request tabs. */
    tabs: (session = selected) => w.requestTabsOf(view, session),
    /** *Review & run* or *Output* from the rail: `openRequest`, which is `nav.openSession` with the request. */
    openRequest: (kind, id) => {
      h.jump("sessions", "sessions", nav.opensSubTab({ request: { kind, id } }));
      sessionAsk({ session: selected, request: { kind, id } });
    },
    /** Any tab the rail opens, as `nav.openSession` with the request (a design's included). */
    openRequestAsk: (request) => {
      h.jump("sessions", "sessions", nav.opensSubTab({ request }));
      sessionAsk({ session: selected, request });
    },
    /** A click on the sub-tab row: `showSub`, recorded for nothing. */
    click: (tab) => {
      view = w.showSubTab(view, selected, tab);
      report();
    },
    /** A request tab's ×. */
    close: (id) => {
      view = w.closeRequestTab(view, selected, id);
      report();
    },
    /** The tab's request-tab effect, with the Sessions tab on screen. */
    settle: (ended) => {
      view = w.settleRequestTabs(view, selected === undefined ? undefined : { session: selected, sub: sub() }, ended);
      report();
    },
    /** What a review's Run does to its tab: the request's output. */
    shows: (shows) => {
      view = w.withRequestTab(view, selected, shows);
      report();
    },
    /** `nav.openTimeline(scope, id)`: a jump within the tab, then the request. */
    openTimeline: (scope, id) => {
      h.jump("sessions", "sessions", true);
      timelineAsk({ scope, id });
    },
    /** App.tsx's `back`. */
    back: () => {
      const ask = w.restoreOf(h.back());
      if (ask.kind === "session") sessionAsk({ session: ask.session, ...ask.at });
      if (ask.kind === "timeline") timelineAsk({ scope: ask.scope, id: ask.id });
    },
  };
}

test("task a's timeline, the session's own history, task b's, Back, Back: History is given task a's timeline", () => {
  const win = sessionsWindow();
  win.openSession("S", { sub: "history" });
  assert.equal(win.page(), "history");
  assert.equal(win.pane(), undefined, "S's own history");
  win.openTimeline("task", "task:a");
  assert.deepEqual(win.pane(), { scope: "task", id: "task:a" });
  win.openSession("S", { sub: "history" }); // "This session's history"
  assert.equal(win.pane(), undefined);
  win.openTimeline("task", "task:b");
  assert.deepEqual(win.pane(), { scope: "task", id: "task:b" });
  win.back();
  assert.equal(win.page(), "history");
  assert.equal(win.pane(), undefined, "Back to S's History, own history: no task's timeline");
  win.back();
  assert.deepEqual(win.pane(), { scope: "task", id: "task:a" }, "Back again: task a's timeline, not the last one asked for (b)");
});

test("Back to a session's own history never keeps a task's timeline; a session timeline link shows that session's own", () => {
  const win = sessionsWindow();
  win.openSession("S", { sub: "history" });
  win.openTimeline("task", "task:a");
  win.back();
  assert.equal(win.pane(), undefined);
  win.openTimeline("task", "task:a");
  win.openTimeline("session", "S2");
  assert.equal(win.page(), "history");
  assert.equal(win.pane(), undefined, "S2's own history, not task a's left over");
  assert.deepEqual(w.restoreOf({ tab: "sessions" }), { kind: "none" });
  assert.deepEqual(w.restoreOf({ tab: "sessions", session: "S", sub: "history" }), { kind: "session", session: "S", at: { sub: "history" } }, "no timeline named: none restored");
});

test("a task's timeline asked for with no session selected has a page to draw on, and Back restores it", () => {
  const win = sessionsWindow();
  assert.equal(win.page(), undefined, "nothing asked: the empty state covers the terminal");
  win.openTimeline("task", "task:a");
  assert.equal(win.page(), "history");
  assert.deepEqual(win.pane(), { scope: "task", id: "task:a" });
  win.openTimeline("plan", "plan:p");
  win.back();
  assert.deepEqual(win.pane(), { scope: "task", id: "task:a" }, "a session-less place restores its timeline alone");
  assert.equal(w.pageOf(true, "terminal", { scope: "task", id: "x" }), undefined, "with a session, the Terminal sub-tab is not covered");
});

// ---- request tabs ("A run request opened for review is a sub-tab of its own") ----------------------

test("Review & run adds a request tab after Settings and shows it; clicking Terminal shows the terminal and the tab stays", () => {
  const win = sessionsWindow();
  win.openSession("S");
  win.openRequest("review", "exec-312");
  assert.deepEqual(win.row(), ["Terminal", "Work", "History", "Decisions", "Agents", "Settings", "exec-312 · review"]);
  assert.equal(win.sub(), "request:exec-312");
  assert.equal(win.page(), "request:exec-312", "the request tab is the page shown, under the sub-tab row");
  win.click("terminal");
  assert.equal(win.sub(), "terminal");
  assert.equal(win.page(), undefined, "the terminal is uncovered");
  assert.deepEqual(win.row(), ["Terminal", "Work", "History", "Decisions", "Agents", "Settings", "exec-312 · review"], "the request tab is still listed");
  win.click("request:exec-312");
  assert.equal(win.page(), "request:exec-312", "and the operator can go back to it");
  // Output opens the same way, named so.
  win.openRequest("output", "exec-9");
  assert.deepEqual(win.row().slice(6), ["exec-312 · review", "exec-9 · output"]);
  // A review that ran becomes its output, in place.
  win.click("request:exec-312");
  win.shows({ kind: "output", id: "exec-312" });
  assert.deepEqual(win.row().slice(6), ["exec-312 · output", "exec-9 · output"]);
  assert.equal(win.sub(), "request:exec-312");
});

test("opening a request tab is recorded for Back, and Back returns to it from a jump elsewhere", () => {
  const win = sessionsWindow();
  win.openSession("S", { sub: "work" });
  win.openRequest("review", "exec-1");
  win.openSession("S", { sub: "agents" });
  win.back();
  assert.equal(win.sub(), "request:exec-1", "Back returns to the request tab");
  assert.equal(win.page(), "request:exec-1");
  win.back();
  assert.equal(win.sub(), "work", "and Back again to where the review was opened from");
  // A request tab that has closed is a place that is gone: Back passes over it.
  win.openRequest("review", "exec-2");
  win.openSession("S", { sub: "history" });
  win.close("exec-2");
  win.back();
  assert.equal(win.sub(), "work", "the closed tab is skipped, to the place before it");
  assert.deepEqual(w.restoreOf({ tab: "sessions", session: "S", sub: "request:exec-1" }), { kind: "session", session: "S", at: { sub: "request:exec-1" } }, "a place carries the request tab as its sub");
  assert.equal(w.sessionPlace({ session: "S", sub: "request:exec-1", page: "request:exec-1", task: undefined, other: undefined, name: "S", tabs: win.tabs("S") }).label, "S · exec-1 · review");
});

test("at most three request tabs per session: a fourth closes the oldest", () => {
  const win = sessionsWindow();
  win.openSession("S");
  for (const id of ["exec-1", "exec-2", "exec-3"]) win.openRequest("review", id);
  win.click("request:exec-1");
  win.openRequest("review", "exec-4");
  assert.equal(w.MAX_REQUEST_TABS, 3);
  assert.deepEqual(win.tabs().map((t) => t.id), ["exec-2", "exec-3", "exec-4"], "the oldest closed first");
  assert.equal(win.sub(), "request:exec-4");
  assert.equal(w.hasSubTab(w.closeRequestTab(w.EMPTY_VIEW, "S", "x"), "S", "request:exec-1"), false);
  // Reopening one already open changes nothing about the others and keeps its place.
  win.openRequest("output", "exec-3");
  assert.deepEqual(win.tabs().map((t) => `${t.id}:${t.kind}`), ["exec-2:review", "exec-3:output", "exec-4:review"]);
  // A session left on the tab a fourth closes shows the Terminal, never a tab that is gone.
  let v = w.EMPTY_VIEW;
  for (const id of ["a", "b", "c"]) v = w.afterSessionAsk(v, { session: "S", request: { kind: "review", id } });
  v = w.afterSessionAsk(v, { session: "S", sub: "request:a" });
  v = w.withRequestTab(v, "S", { kind: "review", id: "d" });
  assert.equal(w.subTabOf(v.subs, "S"), "terminal");
  assert.equal(w.subTabOf(w.afterSessionAsk(v, { session: "S", sub: "request:a" }).subs, "S"), "terminal", "asking for a closed tab shows the Terminal");
});

test("a request tab closes itself once its request has ended and that was seen, never under the operator's eyes", () => {
  const win = sessionsWindow();
  win.openSession("S");
  win.openRequest("output", "exec-1");
  win.openRequest("review", "exec-2");
  const ended = new Set(["exec-1"]);
  win.settle((id) => ended.has(id));
  assert.deepEqual(win.tabs().map((t) => t.id), ["exec-1", "exec-2"], "exec-1 ended but was not seen since: it stays");
  win.click("request:exec-1");
  win.settle((id) => ended.has(id));
  assert.deepEqual(win.tabs().map((t) => t.id), ["exec-1", "exec-2"], "on screen: seen, and not closed while shown");
  assert.equal(win.tabs()[0].seen, true);
  win.click("terminal");
  win.settle((id) => ended.has(id));
  assert.deepEqual(win.tabs().map((t) => t.id), ["exec-2"], "once off screen, it closes itself");
  // Ended while shown and off-screen elsewhere: closes on leaving the Sessions tab, too.
  win.click("request:exec-2");
  ended.add("exec-2");
  win.settle((id) => ended.has(id));
  let v = w.settleRequestTabs(
    { ...w.EMPTY_VIEW, reqs: new Map([["S", win.tabs()]]), subs: new Map([["S", "request:exec-2"]]) },
    undefined,
    (id) => ended.has(id),
  );
  assert.deepEqual(w.requestTabsOf(v, "S"), [], "seen, then the Sessions tab hidden: closed");
  assert.equal(w.subTabOf(v.subs, "S"), "terminal");
  v = w.EMPTY_VIEW;
  assert.equal(w.settleRequestTabs(v, undefined, () => true), v, "nothing to settle: the same view");
});

test("a design opens as a request tab: named by its title, held to the three-tab cap, closed once it left design review and was seen", () => {
  const win = sessionsWindow();
  win.openSession("S");
  win.openRequest("review", "exec-1");
  const ask = { kind: "design", id: "task:a", title: "Approve rows say where to go and more" };
  h_open(win, ask);
  assert.equal(win.sub(), "request:task:a", "its tab is shown");
  assert.deepEqual(win.row().slice(6), ["exec-1 · review", "Approve rows say where… · design"], "the title cut to 24");
  assert.ok([..."Approve rows say where…"].length <= w.DESIGN_TAB_TITLE, "at most 24, the … counted, no space before it");
  assert.equal(w.subTabLabel("request:task:b", [{ kind: "design", id: "task:b", seen: false }]), "task:b · design", "no title: its uid");
  assert.equal(w.subTabLabel("request:task:b", [{ kind: "design", id: "task:b", title: "Short", seen: false }]), "Short · design");
  // Opening it again keeps one tab, in place.
  h_open(win, ask);
  assert.deepEqual(win.tabs().map((t) => `${t.id}:${t.kind}`), ["exec-1:review", "task:a:design"]);
  // The cap counts design tabs with request tabs.
  win.openRequest("review", "exec-2");
  win.openRequest("review", "exec-3");
  assert.deepEqual(win.tabs().map((t) => t.id), ["task:a", "exec-2", "exec-3"], "the oldest closed first");
  // Ended once the session's card no longer holds it in design review.
  const holds = (phase) => ({ holds: [{ uid: "task:a", phase }] });
  const { requestTabEnded } = review;
  assert.equal(requestTabEnded("task:a", [], [], false, holds("design_review")), false, "still waiting on you");
  assert.equal(requestTabEnded("task:a", [], [], false, holds("implement")), true, "approved");
  assert.equal(requestTabEnded("task:a", [], [], false, { holds: [] }), true, "no longer held");
  assert.equal(requestTabEnded("task:a", [], [], false, { holds: undefined }), false, "the card not read yet");
  let phase = "design_review";
  const ended = (id, tab, session) => (tab.kind === "design" ? requestTabEnded(id, [], [], false, session === "S" ? holds(phase) : { holds: undefined }) : false);
  win.click("request:task:a");
  win.settle(ended);
  assert.equal(win.tabs()[0].seen, false, "waiting on you: not over");
  phase = "implement";
  win.settle(ended);
  assert.equal(win.tabs()[0].seen, true, "approved while on screen: seen, never closed under the operator's eyes");
  assert.deepEqual(win.tabs().map((t) => t.id), ["task:a", "exec-2", "exec-3"]);
  win.click("terminal");
  win.settle(ended);
  assert.deepEqual(win.tabs().map((t) => t.id), ["exec-2", "exec-3"], "off screen: it closed itself");
  // The tab's effect hands each tab and its session to the rule.
  assert.match(read("tabs", "SessionsTab.tsx"), /tab\.kind === "design" \? \{ holds: cards\.get\(session\)\?\.holds \} : undefined/);
});

/** *Read & decide* in the window: `openDesign`, which is `nav.openSession` with the design. */
function h_open(win, ask) {
  win.openRequestAsk(ask);
}

test("a request tab's × closes it, and the Terminal is shown when it was the one shown", () => {
  const win = sessionsWindow();
  win.openSession("S");
  win.openRequest("review", "exec-1");
  win.openRequest("review", "exec-2");
  win.close("exec-2");
  assert.deepEqual(win.tabs().map((t) => t.id), ["exec-1"]);
  assert.equal(win.sub(), "terminal");
  win.click("work");
  win.close("exec-1");
  assert.deepEqual(win.row(), ["Terminal", "Work", "History", "Decisions", "Agents", "Settings"]);
  assert.equal(win.sub(), "work", "closing a tab not shown leaves the sub-tab alone");
});

test("two sessions keep separate request tabs", () => {
  const win = sessionsWindow();
  win.openSession("S1");
  win.openRequest("review", "exec-1");
  win.openSession("S2");
  assert.deepEqual(win.row(), ["Terminal", "Work", "History", "Decisions", "Agents", "Settings"], "S2 has none of S1's");
  win.openRequest("output", "exec-2");
  win.openSession("S1");
  assert.deepEqual(win.row().slice(6), ["exec-1 · review"]);
  assert.equal(win.sub(), "request:exec-1", "S1 remembers it was on its request tab");
  assert.deepEqual(win.tabs("S2").map((t) => t.id), ["exec-2"]);
});

test("nothing covers the sub-tab row: no overlay, and a request tab is a page under the row like the others", () => {
  const tab = read("tabs", "SessionsTab.tsx");
  const css = read("styles", "sessions.css");
  assert.doesNotMatch(tab, /setOverlay|session-overlay|type Overlay\b/, "the overlay is gone");
  assert.doesNotMatch(css, /\.session-overlay/);
  const main = tab.slice(tab.indexOf('<section className="session-main"'), tab.indexOf("</section>"));
  assert.doesNotMatch(main, /role="dialog"/, "nothing in the session area floats as a dialog");
  assert.match(main, /onReview=\{\(id\) => openRequest\("review", id\)\}/);
  assert.match(main, /onOutput=\{\(id\) => openRequest\("output", id\)\}/);
  assert.match(main, /onRun=\{\(id\) => openRequest\("output", id\)\}/);
  assert.match(tab, /nav\.openSession\(row\.session, \{ request: \{ kind, id \} \}\)/, "opening a request is a jump through navigation.ts");
  assert.match(tab, /className="subtab-page request-page" role="tabpanel"/, "a request tab's page is a sub-tab page");
  assert.match(tab, /subs=\{subTabsOf\(view, row\.session\)\}/, "the row draws subTabsOf");
  assert.match(tab, /setView\(\(v\) => settleRequestTabs\(v, /, "the request-tab effect is settleRequestTabs");
  assert.match(tab, /onClose=\{\(id\) => setView\(\(v\) => closeRequestTab\(v, row\.session, id\)\)\}/);
  assert.match(tab, /className="bar-button subtab-close"/, "the × is a framed button");
  assert.match(tab, /const showSub = useCallback\(\s*\(session: string, tab: SubTab\) => \{\s*setView\(\(v\) => showSubTab\(v, session, tab\)\);/, "a click on the row is showSubTab");
  assert.match(tab, /onPick=\{\(t\) => showSub\(row\.session, t\)\}/);
  // Every page sits under the sub-tab row: the row's slot stacks above anything in the body.
  const z = (sel) => Number(new RegExp(`${sel.replace(".", "\\.")} \\{[^}]*?z-index: (\\d+);`).exec(css)?.[1]);
  assert.ok(z(".session-subtabs-slot") > z(".subtab-page"), "the row is above every page");
  for (const m of css.matchAll(/([^{}]+)\{[^}]*z-index: (\d+);/g)) {
    const sel = m[1].trim();
    // The header's own popovers and More sessions open downward from above the row, by the operator.
    if (/session-header-slot|session-subtabs-slot|session-menu|more-sessions/.test(sel)) continue;
    assert.ok(Number(m[2]) < z(".session-subtabs-slot"), `${sel} could cover the sub-tab row`);
  }
});

test("what a page covers is inert: no Tab, click or Enter reaches the rail or the terminal under it", () => {
  assert.equal(w.coveredInert(undefined), false, "the Terminal sub-tab: the stage and the rail are live");
  for (const page of ["work", "history", "agents", "request:exec-1"]) assert.equal(w.coveredInert(page), true, page);
  assert.equal(w.coveredInert(w.pageOf(true, "terminal", undefined)), false);
  assert.equal(w.coveredInert(w.pageOf(false, "terminal", { scope: "task", id: "t" })), true, "a timeline with no session covers them too");
  const tab = read("tabs", "SessionsTab.tsx");
  assert.match(tab, /const page = pageOf\(row !== undefined, sub, other\);\s*\/\/[^\n]*\n\s*const covered = coveredInert\(page\);/);
  // Inert, never unmounted or hidden: the terminal pane keeps its size; only its reach goes.
  assert.match(tab, /<div className="session-stage" inert=\{covered\}>/);
  assert.match(tab, /<aside className="needs-rail" aria-label="Needs you" inert=\{covered\}>/);
  assert.equal((tab.match(/inert=\{/g) ?? []).length, 2, "the pages themselves and the sub-tab row are never inert");
});

test("the tab-wide notices float below the sub-tab row, never over it", () => {
  const css = read("styles", "sessions.css");
  assert.match(css, /\.session-strip \{[^}]*height: 40px;/);
  assert.match(css, /\.sessions-notices \{\s*position: absolute;\s*top: calc\(40px \+ 34px \+ 30px\);/, "the strip, the header line and the row above it");
});

test("a read that missed a running request in both lists never closes its tab: only a lasting end counts", () => {
  const win = sessionsWindow();
  win.openSession("S");
  win.openRequest("output", "exec-1");
  let ended = true; // the racy read: pending to running, in neither list
  win.settle(() => ended);
  assert.equal(win.tabs()[0].seen, true, "on screen and read as ended: seen");
  ended = false; // the next read has it running
  win.settle(() => ended);
  assert.equal(win.tabs()[0].seen, false, "no longer ended: unseen again");
  win.click("terminal");
  win.settle(() => ended);
  assert.deepEqual(win.tabs().map((t) => t.id), ["exec-1"], "the live run's tab stays");
  // Seen, then the lists say running again while it is off screen: it stays, too.
  win.click("request:exec-1");
  ended = true;
  win.settle(() => ended);
  ended = false;
  const v = w.settleRequestTabs(
    { ...w.EMPTY_VIEW, reqs: new Map([["S", win.tabs()]]), subs: new Map([["S", "terminal"]]) },
    { session: "S", sub: "terminal" },
    () => ended,
  );
  assert.deepEqual(w.requestTabsOf(v, "S").map((t) => [t.id, t.seen]), [["exec-1", false]]);
});

test("opening a run's output from a task's timeline keeps that timeline in History", () => {
  const win = sessionsWindow();
  win.openSession("S", { sub: "history" });
  win.openTimeline("task", "task:a");
  win.openRequest("output", "exec-1");
  assert.equal(win.page(), "request:exec-1");
  win.click("history");
  assert.deepEqual(win.pane(), { scope: "task", id: "task:a" }, "History still shows the task's timeline");
});

test("the terminal takes the keyboard only when the Terminal sub-tab is shown", () => {
  let v = w.EMPTY_VIEW;
  assert.equal(w.terminalTakesFocus(w.afterSessionAsk(v, { session: "S" }), "S"), true, "a session on its Terminal");
  for (const ask of [{ request: { kind: "review", id: "exec-1" } }, { request: { kind: "output", id: "exec-1" } }, { sub: "work", task: "t" }, { sub: "history" }, { sub: "agents" }]) {
    assert.equal(w.terminalTakesFocus(w.afterSessionAsk(v, { session: "S", ...ask }), "S"), false, JSON.stringify(ask));
  }
  v = w.afterSessionAsk(v, { session: "S", sub: "work" });
  assert.equal(w.terminalTakesFocus(v, "S"), false, "a chip picked back to its Work");
  assert.equal(w.terminalTakesFocus(w.showSubTab(v, "S", "terminal"), "S"), true, "clicking Terminal");
  assert.equal(w.terminalTakesFocus(w.afterTimelineAsk(v, { scope: "session", id: "S2" }, "S").view, "S2"), false, "a session's history link");
  // The rule is in the callee: every pick and the Terminal click go through bringTerminal, and the
  // only other selection in the tab is the pane's unfocused one.
  const tab = read("tabs", "SessionsTab.tsx");
  assert.match(tab, /if \(owner !== undefined\) selectTerminal\(owner\.key, \{ focus: terminalTakesFocus\(next, session\) \}\);/);
  assert.match(tab, /setView\(step\);\s*bringTerminal\(session, step\(viewRef\.current\)\);/, "pick decides from the page it leaves");
  assert.match(tab, /if \(terminalTakesFocus\(next, session\)\) bringTerminal\(session, next\);/, "clicking Terminal");
  assert.match(tab, /pick\(session, \(\) => step\.view\);/, "a timeline link's pick");
  const selects = [...tab.matchAll(/selectTerminal\([^)]*\)|terminals\.select\([^)]*\)/g)].map((m) => m[0]);
  assert.deepEqual(selects.sort(), ["selectTerminal(owner.key, { focus: terminalTakesFocus(next, session)", "selectTerminal(step.key, { focus: false })", "terminals.select(e.key)"].sort());
});

test("a run's output with no session shown learns its session from exec.status, and says so when it cannot", async () => {
  const known = [{ id: "exec-1", session: "S1" }];
  let asked = 0;
  const status = async (id) => {
    asked++;
    if (id === "exec-2") return { ok: true, value: { session: "S2" } };
    if (id === "exec-3") return { ok: true, value: { session: "" } };
    return { ok: false, error: { message: "no such request" } };
  };
  assert.deepEqual(await w.sessionOfRequest("exec-1", known, status), { ok: true, session: "S1" });
  assert.equal(asked, 0, "what the window holds is enough");
  assert.deepEqual(await w.sessionOfRequest("exec-2", known, status), { ok: true, session: "S2" });
  assert.match((await w.sessionOfRequest("exec-3", known, status)).why, /^Cannot open exec-3: it names no session\.$/);
  assert.match((await w.sessionOfRequest("exec-9", known, status)).why, /^Cannot open exec-9: its session could not be read \(no such request\)\.$/);
  const tab = read("tabs", "SessionsTab.tsx");
  assert.match(tab, /const r = await op\(execOps\.status\(rid\)\);/);
  assert.match(tab, /if \(found\.ok\) nav\.openSession\(found\.session, \{ request: \{ kind, id \} \}\);\s*else setRequestNotice\(found\.why\);/, "never a silent nothing");
  assert.match(tab, /\{requestNotice !== undefined && \(\s*<p className="design-notice" role="status">/);
});

test("the real code calls these steps, and History's pane draws only what it is given", () => {
  const tabSrc = read("tabs", "SessionsTab.tsx");
  assert.match(tabSrc, /pick\(req\.session, \(v\) => afterSessionAsk\(v, req\)\);/, "the session-request effect is afterSessionAsk");
  assert.match(tabSrc, /const step = afterTimelineAsk\(viewRef\.current, req, shownSession\);/, "the timeline-request effect is afterTimelineAsk");
  assert.match(tabSrc, /here\(sessionPlace\(\{ session: shownSession, sub, page, task: workTask, other, name: shownName, tabs: reqTabs \}\), exists\);/);
  assert.match(tabSrc, /const exists = [\s\S]{0,120}?=>\s*sessionPlaceExists\(\s*viewRef\.current,\s*p,/, "what Back skips is sessionPlaceExists");
  assert.match(tabSrc, /const page = pageOf\(row !== undefined, sub, other\);/);
  assert.match(tabSrc, /<TimelinePane\s+key=\{`\$\{other\.scope\}:\$\{other\.id\}`\}\s+show=\{other\}/, "History hands its pane the one source");
  assert.match(tabSrc, /\{page !== undefined && requestIdOf\(page\) === undefined && \(\s*<div className="subtab-page"/, "the page is drawn whenever there is one, session or not");
  const pane = read("executions", "TimelinePane.tsx");
  assert.doesNotMatch(pane, /timelineRequest/, "the pane never reads navigation's last request");
  const app = read("App.tsx");
  assert.match(app, /const ask = restoreOf\(place\);\s*if \(ask\.kind === "session"\) askSession\(ask\.session, ask\.at\);\s*if \(ask\.kind === "timeline"\) askTimeline\(ask\.scope, ask\.id\);/);
});

test("every derived count and state word on the page explains itself, and link-looking things record Back", () => {
  const E = ex.EXPLAIN;
  assert.match(E.sessions.badge("terminal", { kind: "count", n: 3, alert: true }), /^3 things wait on you/);
  assert.match(E.sessions.badge("work", { kind: "count", n: 1, alert: true }), /^1 task waits on a decision only you can make/);
  assert.match(E.sessions.badge("history", { kind: "dot" }), /failed and you have not opened its output/);
  assert.match(E.work.groupState, /no reviewer on it/);
  assert.match(E.work.groupState, /review round N/);
  const tabSrc = read("tabs", "SessionsTab.tsx");
  assert.match(tabSrc, /<Explained text=\{EXPLAIN\.sessions\.badge\(t, b\)\} focusable=\{false\} mark=\{b\.kind === "dot"\}>/);
  const rules = read("sessions", "AgentsPage.tsx");
  assert.match(rules, /Last active<\/Explained>/);
  assert.match(rules, /EXPLAIN\.agents\.lastActive\(/, "the last recorded step is the row's hover");
  assert.doesNotMatch(rules, /Last event|title=\{/, "no native tooltip on a row: the explanations are the only hover cards");
  const page = read("sessions", "WorkPage.tsx");
  assert.match(page, /<Explained text=\{EXPLAIN\.work\.groupState\}>\{group\.state\}<\/Explained>/);
  assert.match(tabSrc, /onSelect=\{openWorkTask\}/);
  assert.match(tabSrc, /onRole=\{\(\) => nav\.openSession\(row\.session, \{ sub: "agents" \}\)\}/);
  assert.match(tabSrc, /onClick=\{\(\) => nav\.openSession\(row\.session, \{ sub: "history" \}\)\}/);
});

test("the picker and the rules say where the coordinator edits designs and what a self-approval gets", () => {
  const toggles = [
    { name: "lands", label: "lands", roles: ["operator"] },
    { name: "edits_design", label: "edits designs", roles: ["operator", "coordinator"], phases: ["design_review", "implement"] },
  ];
  assert.equal(w.togglesWords(toggles), "Lands: you. Edits designs: you, coordinator in awaiting design approval, implementing.");
  assert.equal(w.toggleHolderWords({ roles: ["operator"], phases: [] }), "you", "no phase: only you");
  assert.equal(w.selfApprovalWords("refuse"), "refused");
  assert.equal(w.selfApprovalWords("mark"), "allowed, and marked until someone else approves it");
  const s = { name: "autonomous", describe: "No review.", toggles: [toggles[0]] };
  assert.equal(w.strategyOptionWords(s), "autonomous — No review. Lands: you.", "the default refusal goes unsaid");
  assert.equal(
    w.strategyOptionWords({ ...s, spec: { attributes: { self_approval: "mark" } } }),
    "autonomous — No review. Lands: you. Self-approved design changes: allowed, and marked until someone else approves it.",
  );
});

// ---- a coordinating session: groups, implementers named from their start, earlier holds -----------

test("an implementer bound to the lead names every row of its group from its start, and the group lands where the lead records", () => {
  // The implementer's first jkb call (`jkb task start <lead> --onto <integration>`) binds it to the
  // lead and records the lead's branch and landing branch; summary.rs names it on the other tasks.
  const impl = agent({ agent_id: "impl-1", agent_type: "jkb-implementer", role: "implementer", task: "lead" });
  const card = {
    agents: [MAIN, impl],
    holds: [
      hold("lead", { lead: "lead", group: "lead:lead", branch: "swarm-task/x", onto: "fleet/batch", bound_agents: ["impl-1"], group_agents: [] }),
      hold("member", { lead: "lead", group: "lead:lead", group_agents: ["impl-1"] }),
      hold("other", { group: "task:other", group_agents: [] }),
    ],
  };
  const tree = w.workTree(card);
  assert.deepEqual(tree.map((l) => l.onto), ["fleet/batch", null]);
  const group = tree[0].groups[0];
  assert.equal(group.key, "lead:lead", "grouped by Rust's key");
  assert.equal(group.branch, "swarm-task/x", "its branch, named from the implementer's start");
  assert.deepEqual(
    group.rows.map((r) => [r.uid, r.right.kind === "agent" ? r.right.name : r.right.kind]),
    [
      ["lead", "jkb-implementer"],
      ["member", "jkb-implementer"],
    ],
    "the implementer, not the main agent, on every row of its group",
  );
  assert.equal(group.state, "implementer on it");
  assert.equal(tree[1].groups[0].rows[0].right.name, "main agent", "a task of no group is the claim's main agent's");
  // The key is Rust's, not re-derived: two holds Rust put in one group stay together whatever their tags.
  const keyed = w.workTree({ agents: [MAIN], holds: [hold("p", { group: "branch:b" }), hold("q", { group: "branch:b", branch: "other" })] });
  assert.deepEqual(keyed[0].groups.map((g) => g.rows.map((r) => r.uid)), [["p", "q"]]);
  // A finished implementer is on nothing, however it is bound.
  const done = agent({ agent_id: "impl-1", role: "implementer", task: "lead", ended_ms: 1 });
  assert.equal(w.agentOn(card.holds[1], [MAIN, done]), MAIN, "back to the claim's main agent");
});

test("a task whose design is approved and that no helper builds says so, claimed or not; awaiting approval says whose", () => {
  const free = hold("n", { claimed: false, phase: "implement", status: "open" });
  assert.equal(w.taskRow(free, [MAIN]).phase, "design approved, waiting to be scheduled");
  assert.equal(w.taskRow(free, [MAIN]).notStarted, true);
  // Review round 1: the coordinator's own claim is not an implementer.
  const claimed = w.taskRow(hold("c"), [MAIN]);
  assert.equal(claimed.phase, "design approved, waiting to be scheduled", "claimed by the coordinator, no implementer: not started");
  assert.equal(claimed.right.name, "main agent", "the claim is still the main agent's");
  const building = agent({ agent_id: "i", role: "implementer", task: "n" });
  assert.equal(w.taskRow(free, [MAIN, building]).phase, "implementing", "a running bound implementer builds it");
  const viaLead = agent({ agent_id: "i2", role: "implementer", task: "lead" });
  assert.equal(w.taskRow(hold("m", { group_agents: ["i2"] }), [MAIN, viaLead]).phase, "implementing", "bound to its group's lead");
  const finished = agent({ agent_id: "i", role: "implementer", task: "n", ended_ms: 1 });
  assert.equal(w.taskRow(free, [MAIN, finished]).phase, "design approved, waiting to be scheduled", "a finished one builds nothing");
  const s = (approves) => ({ ...hold("d").strategy, toggles: [{ name: "approves_design", label: "approves designs", roles: approves }] });
  assert.equal(w.taskRow(hold("d", { phase: "design_review", strategy: s(["operator"]) }), [MAIN]).phase, "awaiting your design approval");
  assert.equal(
    w.taskRow(hold("d", { phase: "design_review", strategy: s(["operator", "coordinator"]) }), [MAIN]).phase,
    "awaiting design approval: coordinator or you",
  );
  assert.equal(w.taskRow(hold("d", { phase: "design_review", strategy: null, unreadable: "newer" }), [MAIN]).phase, "awaiting design approval", "never guessed");
});

test("where each row renders: the tree for what this process touched or holds, Earlier only for an earlier process's leftovers", () => {
  // Review round 1's ruling: told apart by time. `earlier` is Rust's (`Hold.earlier`: unclaimed, and
  // untouched since the session's current process started); the app only draws it.
  const designer = agent({ agent_id: "d1", role: "designer", task: "submitted", ended_ms: 1 });
  const card = {
    agents: [MAIN, designer],
    holds: [
      // Approved this process (an approve_design by the main agent), unclaimed, nobody on it.
      hold("approved", { claimed: false, phase: "implement", status: "open", earlier: false }),
      // Submitted this process by a designer that has since finished.
      hold("submitted", { claimed: false, phase: "design_review", status: "open", bound_agents: ["d1"], earlier: false }),
      // Left by an earlier process: nothing on it since this process started.
      hold("leftover", { claimed: false, phase: "design", status: "open", branch: "swarm-task/fb-inbox", bound_agents: ["d1"], earlier: true }),
      // Claimed by the coordinator, no implementer on it.
      hold("claimed", { claimed: true, phase: "implement", earlier: false }),
      // A finished leftover stays a landed row: it is what the session did.
      hold("landed", { claimed: false, phase: "landed", status: "done", bound_agents: ["d1"], earlier: true }),
    ],
  };
  const tree = w.workTree(card);
  const inTree = tree.flatMap((l) => l.groups.flatMap((g) => g.rows.map((r) => [r.uid, r.phase])));
  assert.deepEqual(
    inTree.sort(),
    [
      ["approved", "design approved, waiting to be scheduled"],
      ["claimed", "design approved, waiting to be scheduled"],
      ["submitted", "awaiting your design approval"],
    ],
  );
  assert.deepEqual(tree.flatMap((l) => l.finished.map((r) => r.uid)), ["landed"]);
  assert.deepEqual(w.earlierHolds(card).map((h) => h.uid), ["leftover"]);
  // A leftover a running agent of the session is on again is held now: back in the tree.
  const again = { ...card, agents: [MAIN, agent({ agent_id: "d1", role: "designer", task: "leftover" })] };
  assert.deepEqual(w.earlierHolds(again), []);
  const page = read("sessions", "WorkPage.tsx");
  assert.match(page, /<Explained text=\{EXPLAIN\.work\.earlier\}>\{earlier\.length\} earlier, not held now<\/Explained>/);
});

test("the rail lists running and recent finished requests of every target below what needs you, uncounted", () => {
  const S = "s";
  const req = (id, state, over = {}) => ({ id, state, session: S, argv: ["x"], target: "host", ...over });
  const open = [req("exec-407", "running", { target: "container" }), req("exec-5", "pending"), req("exec-9", "running", { session: "other" })];
  const finished = Array.from({ length: 30 }, (_, i) => req(`exec-${300 - i}`, "finished"));
  const rail = w.railOf({ session: S, open, ended: [], unseen: () => false, card: undefined, finished, limit: 5 });
  assert.deepEqual(rail.running.map((v) => v.id), ["exec-407"], "the session's running container request; another session's is absent");
  assert.deepEqual(rail.requests.map((v) => v.id), ["exec-5"]);
  assert.equal(rail.count, 1, "running and finished rows need nothing of you");
  assert.deepEqual(rail.recent.map((v) => v.id), ["exec-300", "exec-299", "exec-298", "exec-297", "exec-296"]);
  assert.equal(rail.more, 20, "Show 20 more");
  const more = w.railOf({ session: S, open, ended: [], unseen: () => false, card: undefined, finished, limit: 25 });
  assert.equal(more.recent.length, 25);
  assert.equal(more.more, 5);
  assert.equal(w.subTabBadges(rail).terminal.n, 1, "the Terminal count stays a needs count");
});

test("closing a running request's tab loses nothing: the rail still lists it, and its row opens its output again", () => {
  const S = "s";
  let v = w.afterSessionAsk(w.EMPTY_VIEW, { session: S, request: { kind: "output", id: "exec-407" } });
  v = w.closeRequestTab(v, S, "exec-407");
  assert.deepEqual(w.requestTabsOf(v, S), []);
  const rail = w.railOf({ session: S, open: [{ id: "exec-407", state: "running", session: S, argv: ["x"] }], ended: [], unseen: () => false, card: undefined });
  assert.deepEqual(rail.running.map((r) => r.id), ["exec-407"], "still listed");
  // Its row opens it the way every row does: a session request with the request's output.
  v = w.afterSessionAsk(v, { session: S, request: { kind: "output", id: "exec-407" } });
  assert.equal(w.subTabOf(v.subs, S), "request:exec-407");
  // A finished one found behind Show more opens the same way.
  v = w.afterSessionAsk(v, { session: S, request: { kind: "output", id: "exec-12" } });
  assert.deepEqual(w.requestTabsOf(v, S).map((t) => [t.id, t.kind]), [["exec-407", "output"], ["exec-12", "output"]]);
  const pane = read("executions", "RequestsPane.tsx");
  assert.match(pane, /historyEntries\(rail\.recent\)\.map\(\(e\) =>\s*e\.kind === "run" \? \(\s*<RunRow key=\{e\.request\.id\} request=\{e\.request\} onOpen=\{\(\) => onOutput\(e\.request\.id\)\} \/>/);
  // A chain's ended steps are one row, each step opening its output the same way.
  assert.match(pane, /<ChainRunRow key=\{e\.chain\} chain=\{e\.chain\} steps=\{e\.steps\} onOutput=\{onOutput\} \/>/);
  const tab = read("tabs", "SessionsTab.tsx");
  assert.match(tab, /onOutput=\{\(id\) => openRequest\("output", id\)\}/);
});

// ---- the checkout's reading, and which sessions are summarized -------------------------------------


test("a checkout is read again on refresh, one read in flight per directory, and a failed read keeps the last branch with its time", async () => {
  const place = (branch) => ({ root: "/w", repo: "jkb", branch });
  const answers = [{ ok: true, value: place("fleet/sessions-feedback-2") }, { ok: true, value: place("fleet/ended-session-and-titles") }, { ok: false, error: "/w does not exist" }];
  let calls = 0;
  let now = 1000;
  let release;
  const gate = new Promise((r) => (release = r));
  const reader = new places.PlaceReader(
    async () => {
      const a = answers[calls++];
      if (calls === 2) await gate;
      return a;
    },
    () => now,
  );
  await reader.reread(["/w", "/w", ""]);
  assert.equal(calls, 1, "one read per directory");
  assert.equal(places.hintOf({ session: "s", cwd: "/w" }, reader.places.get("/w")).branch, "fleet/sessions-feedback-2");
  now = 2000;
  const a = reader.reread(["/w"]);
  const b = reader.reread(["/w"]);
  release();
  await Promise.all([a, b]);
  assert.equal(calls, 2, "a second ask while one is in flight waits for it");
  const second = reader.places.get("/w");
  assert.equal(places.hintOf({ session: "s", cwd: "/w" }, second).branch, "fleet/ended-session-and-titles", "the header follows the checkout");
  assert.deepEqual(places.placeOf(second), { place: place("fleet/ended-session-and-titles"), at: 2000, current: true });
  now = 3000;
  await reader.reread(["/w"]);
  const failed = reader.places.get("/w");
  assert.equal(failed.ok, false);
  assert.equal(failed.gone, true);
  assert.deepEqual(places.placeOf(failed), { place: place("fleet/ended-session-and-titles"), at: 2000, current: false }, "the last branch, as last seen then");
  assert.equal(places.hintOf({ session: "s", cwd: "/w" }, failed).branch, "fleet/ended-session-and-titles");
  assert.match(ex.EXPLAIN.sessions.branchSeen(places.placeOf(failed)), /last seen/);
  const tab = read("tabs", "SessionsTab.tsx");
  assert.doesNotMatch(tab, /!places\.has\(c\)/, "a directory is no longer read only once");
  assert.match(tab, /<Explained text=\{EXPLAIN\.sessions\.branchSeen\(seen\)\}>/);
});

test("only the sessions on screen are summarized, and a request moving re-summarizes only the shown one", () => {
  assert.deepEqual(places.summaryTargets("request", ["a", "b", "c"], "b"), ["b"]);
  assert.deepEqual(places.summaryTargets("request", ["a"], undefined), []);
  assert.deepEqual(places.summaryTargets("screen", ["a", "b"], "x"), ["a", "b", "x"]);
  const tab = read("tabs", "SessionsTab.tsx");
  assert.match(tab, /useEffect\(\(\) => \{\s*if \(firstVersion\.current\) \{[\s\S]*?void summarize\("request", true\);\s*\}, \[requests\.version, summarize\]\);/, "a requests.version bump summarizes the shown session");
  assert.doesNotMatch(tab, /\}, \[summarize, requests\.version\]\);/, "no longer every named session on every request change");
});

test("one summary is in flight at a time: a trigger meanwhile sends nothing, and the union is sent once when it lands", () => {
  // Measured 2026-12-24: two or three summaries queued back to back on the daemon, one waiting 16 s.
  const c = new places.SummaryCoalescer();
  assert.deepEqual(c.ask(["a", "b"], false), { send: { targets: ["a", "b"], reread: false } }, "nothing in flight: sent");
  assert.equal(c.ask(["b"], true), "wait", "a trigger during a flight sends nothing");
  assert.equal(c.ask(["c"], false), "wait");
  assert.deepEqual(c.done(), { targets: ["b", "c"], reread: true }, "the pending union, once, rereading if any asked to");
  assert.equal(c.ask(["d"], false), "wait", "still in flight: the pending set's own request");
  assert.deepEqual(c.done(), { targets: ["d"], reread: false });
  assert.equal(c.done(), undefined, "nothing pending: the flight is over");
  assert.deepEqual(c.ask(["e"], false), { send: { targets: ["e"], reread: false } }, "the next trigger is sent at once");
  assert.equal(c.done(), undefined);
  assert.equal(c.ask([], false), "wait", "asking for nothing sends nothing");
  assert.deepEqual(c.ask(["f"], false), { send: { targets: ["f"], reread: false } }, "and leaves nothing in flight");
  // The tab sends through it, and keeps the generation rule: an older answer never replaces a newer one.
  const tab = read("tabs", "SessionsTab.tsx");
  assert.match(tab, /coalescer\.current\.ask\(summaryTargets\(/, "every trigger asks the coalescer");
  assert.match(tab, /next = coalescer\.current\.done\(\);/, "a landed flight sends the pending set");
  assert.match(tab, /\(askedFor\.current\.get\(c\.summary\.session\) \?\? 0\) <= mine/, "an older answer never replaces a newer one");
});

// ---- Work tab, the 2026-12-20 pass (points 11-14) --------------------------------------------------

test("only a running implementer builds: a designer bound earlier leaves a task waiting to be scheduled, with no actor", () => {
  // Operator screenshot 2026-12-20: "implementing", "designer on it · designer on it", jkb-designer as the actor.
  const d1 = agent({ agent_id: "d1", agent_type: "jkb-designer", role: "designer", task: "t" });
  const d2 = agent({ agent_id: "d2", agent_type: "jkb-designer", role: "designer", task: "t" });
  const t = hold("t", { claimed: false, bound_agents: ["d1", "d2"], work: { state: "waiting" } });
  assert.equal(w.builderOn(t, [MAIN, d1, d2]), undefined, "a designer is not building it");
  const row = w.taskRow(t, [MAIN, d1, d2]);
  assert.equal(row.phase, "design approved, waiting to be scheduled");
  assert.equal(row.right.kind, "none", "the actor is the work state's, and nobody is on it");
  // The group line names who the work states say is on it now: bound designers are past holders.
  assert.equal(w.groupState([t], [MAIN, d1, d2]), "no implementer on it");
  // Two agents of one role are one entry with a count, never the same words twice.
  const both = { state: "active", who: ["d1", "d2"].map((id) => ({ session: "s", session_name: "s", agent_id: id, role: "designer", agent_type: "jkb-designer", since_ms: 1, in_tool_call: false })) };
  assert.equal(w.groupState([hold("t", { phase: "design", work: both })], [MAIN, d1, d2]), "2 designers on it");
  assert.deepEqual(w.onWords([d1, { ...d2, live: true }, agent({ agent_id: "i", role: "implementer" })]), ["2 designers working ←", "implementer on it"]);
});

test("a row's actor is its work state's: who is on it now, else nobody, whatever is bound", () => {
  const impl = agent({ agent_id: "i", agent_type: "jkb-implementer", role: "implementer", task: "t" });
  const active = { state: "active", who: [{ session: "s", session_name: "s", agent_id: "i", role: "implementer", agent_type: "jkb-implementer", since_ms: 1, in_tool_call: true }] };
  const on = w.taskRow(hold("t", { work: active }), [MAIN, impl]);
  assert.deepEqual(on.right, { kind: "agent", name: "jkb-implementer", live: true });
  const claimed = { state: "claimed", holder: { claimant: "s", session: "s", session_name: "s", session_state: "live" }, idle_since_ms: 1, holder_ended: false, sent: null };
  assert.equal(w.taskRow(hold("t", { work: claimed }), [MAIN, impl]).right.kind, "none", "claimed, nobody on it now: no actor, though one is bound");
  // From an older daemon (no work state), the bindings still name it.
  assert.equal(w.taskRow(hold("t"), [MAIN, impl]).right.name, "jkb-implementer");
});

test("the second task of a group reads as the group does: built on the lead's branch while the lead is built", () => {
  const impl = agent({ agent_id: "impl-1", role: "implementer", task: "lead" });
  const card = {
    agents: [MAIN, impl],
    holds: [hold("lead", { lead: "lead", group: "lead:lead", bound_agents: ["impl-1"] }), hold("member", { lead: "lead", group: "lead:lead", group_agents: [] })],
  };
  const rows = w.workTree(card)[0].groups[0].rows;
  assert.deepEqual(
    rows.map((r) => [r.uid, r.notStarted, r.phase === "design approved, waiting to be scheduled"]),
    [
      ["lead", false, false],
      ["member", false, false],
    ],
    "the member is not 'not started' while its group is built",
  );
  // A task alone takes no other task's state.
  const alone = w.workTree({ agents: [MAIN, impl], holds: [hold("lead", { group: "task:lead", bound_agents: ["impl-1"] }), hold("x", { group: "task:x" })] });
  const x = alone.flatMap((l) => l.groups).find((g) => g.key === "task:x");
  assert.equal(x.rows[0].notStarted, true);
});

test("a landing with nothing left open folds below the open ones, never heading the list", () => {
  // Operator screenshot 2026-12-20: "Lands on fleet/work-manager-and-landing" still headed the list after it merged.
  const card = {
    agents: [MAIN],
    holds: [
      hold("old", { group: "task:old", onto: "fleet/merged", phase: "landed", status: "done" }),
      hold("new", { group: "task:new", onto: "fleet/open" }),
      hold("none", { group: "task:none" }),
    ],
  };
  const tree = w.workTree(card);
  assert.deepEqual(tree.map((l) => l.onto), ["fleet/open", null, "fleet/merged"]);
  assert.equal(tree[2].groups.length, 0);
  assert.equal(tree[2].finished.length, 1, "its work folds into its finished rows");
});

test("Show finished off: no landing whose work has all landed, no landed fold; on draws the tree as built", () => {
  // Operator 2026-12-22: "the stuff that's already merged etc to not show up unless I hit a toggle".
  const card = {
    agents: [MAIN],
    holds: [
      hold("old", { group: "task:old", onto: "fleet/merged", phase: "landed", status: "done" }),
      hold("gone", { group: "task:gone", onto: "fleet/open", phase: "cancelled", status: "cancelled" }),
      hold("new", { group: "task:new", onto: "fleet/open" }),
      hold("none", { group: "task:none" }),
    ],
  };
  const tree = w.workTree(card);
  const off = w.visibleTree(tree, false);
  assert.deepEqual(off.map((s) => s.landing.onto), ["fleet/open", null], "the all-landed branch is not drawn");
  assert.deepEqual(off.map((s) => s.fold), ["none", "none"], "an open branch's landed fold is not drawn");
  const on = w.visibleTree(tree, true);
  assert.deepEqual(on.map((s) => s.landing), tree, "on is the tree as built");
  assert.deepEqual(on.map((s) => s.fold), ["closed", "none", "closed"]);
  assert.equal(w.finishedCount(tree), 2);
  const finishedHolds = card.holds.filter((h) => w.finishedAs(h) !== undefined).length;
  assert.equal(w.finishedCount(tree), finishedHolds, "every finished hold here is in a landed group");
  assert.equal(w.landedBranches(tree), 1);
  assert.equal(w.finishedCount([]), 0);
});

test("a jump to a hidden finished task draws exactly its landing, with the fold open; the choice stays off", () => {
  const card = {
    agents: [MAIN],
    holds: [
      hold("a", { group: "task:a", onto: "fleet/one", phase: "landed", status: "done" }),
      hold("b", { group: "task:b", onto: "fleet/two", phase: "landed", status: "done" }),
      hold("c", { group: "task:c", onto: "fleet/three" }),
      hold("d", { group: "task:d", onto: "fleet/three", phase: "landed", status: "done" }),
    ],
  };
  const tree = w.workTree(card);
  const revealed = w.visibleTree(tree, false, "b");
  assert.deepEqual(
    revealed.map((s) => [s.landing.onto, s.fold]),
    [
      ["fleet/three", "none"],
      ["fleet/two", "open"],
    ],
  );
  assert.deepEqual(
    w.visibleTree(tree, false, "d").map((s) => [s.landing.onto, s.fold]),
    [["fleet/three", "open"]],
    "a finished task of an open branch opens that branch's fold",
  );
  assert.deepEqual(w.visibleTree(tree, false, "c"), w.visibleTree(tree, false), "an open task reveals nothing");
  assert.deepEqual(w.visibleTree(tree, true, "b"), w.visibleTree(tree, true), "on, a reveal changes nothing");
});

test("the Work sub-tab's Show finished: drawn when something finished, writes the saved choice, and a press drops a reveal", () => {
  const page = read("sessions", "WorkPage.tsx");
  assert.match(page, /useShowFinished\(\)/, "the shared saved choice, not a state of its own");
  assert.match(page, /\(finishedRows\.length > 0 \|\| show\) &&/);
  assert.match(page, /const revealed = revealOf\(reveal, selected\);/);
  assert.match(page, /const reveal = followSelection\(kept, key\);\s*if \(reveal !== kept\) setKept\(reveal\);/, "a new selection or session starts the reveal afresh");
  assert.match(page, /revealKey\(card\?\.summary\.session, selected\)/);
  assert.match(page, /setKept\(dropReveal\(reveal\)\);\s*setShow\(on\);/);
  // Every finished fold of the frame opens on the revealed task, and is drawn only when shown or revealed.
  assert.match(page, /const foldOf = \(rows: readonly FinishedRow\[\]\)[^]*?rows\.some\(\(r\) => r\.uid === revealed\)\) return "open";\s*return show \? "closed" : "none";/);
  for (const m of page.matchAll(/<FinishedRows rows=\{([^}]+)\}[^>]*open=\{([^}]+)\}/g)) {
    assert.match(m[2], /fold|revealed/, `the fold of ${m[1]} opens on a reveal`);
  }
});

test("a reveal dropped by a press comes back with the next jump: off, jump to X, on, off, select Y, jump to X draws X", () => {
  // Review r1: the dropped reveal was keyed by the task alone and never cleared, so a later jump to
  // the same finished task drew nothing.
  const card = {
    agents: [MAIN],
    holds: [
      hold("x", { group: "task:x", onto: "fleet/landed", phase: "landed", status: "done" }),
      hold("y", { group: "task:y", onto: "fleet/open" }),
    ],
  };
  const tree = w.workTree(card);
  const drawnFor = (state, selected, show) => w.visibleTree(tree, show, w.revealOf(state, selected)).map((s) => [s.landing.onto, s.fold]);
  let show = false;
  let state = { key: w.revealKey("s1", undefined), dropped: false };
  // Jump to X while off: its landing is drawn with the fold open.
  state = w.followSelection(state, w.revealKey("s1", "x"));
  assert.deepEqual(drawnFor(state, "x", show), [["fleet/open", "none"], ["fleet/landed", "open"]]);
  // Press on, then off: each press drops the reveal, so off draws X's landing no more.
  state = w.dropReveal(state);
  show = true;
  state = w.dropReveal(state);
  show = false;
  assert.deepEqual(drawnFor(state, "x", show), [["fleet/open", "none"]]);
  // Select Y, then jump to X again: X is drawn.
  state = w.followSelection(state, w.revealKey("s1", "y"));
  assert.equal(state.dropped, false);
  state = w.followSelection(state, w.revealKey("s1", "x"));
  assert.deepEqual(drawnFor(state, "x", show), [["fleet/open", "none"], ["fleet/landed", "open"]]);
  // The same task in another session is a new selection too.
  const dropped = w.dropReveal(state);
  assert.equal(w.followSelection(dropped, w.revealKey("s2", "x")).dropped, false);
  assert.equal(w.followSelection(dropped, w.revealKey("s1", "x")), dropped, "the same selection keeps its state");
});
