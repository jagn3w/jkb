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
  const row = w.taskRow(hold("a", { phase: "design_review" }), [MAIN]);
  assert.equal(row.phase, "awaiting design approval");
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

test("a row's right slot: waiting on you first, else the agent on it with ← in a tool call, else the main agent when claimed", () => {
  const impl = agent({ agent_id: "x", agent_type: "implementer", role: "implementer", role_from: "agent_type", task: "a", live: true });
  const r = w.taskRow(hold("a"), [MAIN, impl]);
  assert.equal(r.glyph, "●");
  assert.deepEqual(r.right, { kind: "agent", name: "implementer", live: true });
  assert.deepEqual(w.taskRow(hold("a"), [MAIN]).right, { kind: "agent", name: "main agent", live: false }, "claimed, no subagent: the session itself");
  const bound = w.taskRow(hold("b", { claimed: false }), [MAIN]);
  assert.equal(bound.glyph, "○");
  assert.deepEqual(bound.right, { kind: "none" }, "bound-only with nobody on it: nothing said");
  assert.deepEqual(w.taskRow(hold("a", { phase: "landable" }), [MAIN, impl]).right, { kind: "you", what: "land it" }, "waiting on you wins over the agent");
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
  assert.equal(w.landedLine(x.landed), "1 landed: Task g3a");
  assert.equal(x.groups[0].rows[1].waitsOn[0].uid, "g1a", "a blocked task says what it waits on");
  assert.equal(tree[2].groups[0].rows[0].uid, "loose", "a task with no branch is a group of its own");
  assert.equal(w.groupState([hold("a", { phase: "review" })], [MAIN]), "no reviewer on it");
  assert.equal(w.groupState([hold("a")], [MAIN]), "no implementer on it");
  assert.deepEqual(w.workTree({ agents: [], holds: [] }), []);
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
  assert.deepEqual(rail.tasks.map((r) => [r.uid, r.right.what]), [["b", "land it"], ["c", "approve its design"]]);
  assert.deepEqual(rail.failures.map((v) => v.id), ["exec-9", "exec-6"], "unseen failures, newest first, once each");
  assert.equal(rail.count, 6);
  const quiet = w.railOf({ session: S, open: [], ended: [], unseen: () => false, card: { agents: [MAIN], holds: [hold("a")] } });
  assert.deepEqual([quiet.requests, quiet.tasks, quiet.failures, quiet.count], [[], [], [], 0]);
  assert.equal(w.railOf({ session: S, open, ended: [], unseen: () => false, card: undefined }).tasks.length, 0, "no card yet: no tasks");
});

test("the sub-tab row's badges, only where something waits: the rail's count on Terminal, waiting tasks on Work, a dot on History", () => {
  const rail = { requests: [{}], tasks: [{}], failures: [{}], count: 3 };
  assert.deepEqual(w.subTabBadges(rail), {
    terminal: { kind: "count", n: 3, alert: true },
    work: { kind: "count", n: 1, alert: true },
    history: { kind: "dot" },
  });
  assert.deepEqual(w.subTabBadges({ requests: [], tasks: [], failures: [], count: 0 }), {}, "work merely in flight is not news");
});

// ---- the sub-tabs -------------------------------------------------------------------------------

test("each session remembers its sub-tab, the Terminal by default; a jump opens the sub-tab that shows it", () => {
  assert.deepEqual([...w.SUB_TABS], ["terminal", "work", "history", "agents"]);
  assert.equal(w.SUB_TAB_LABEL.agents, "Agents & rules");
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
  assert.equal(w.isSubTab("agents"), true);
  assert.equal(w.isSubTab("requests"), false);
});

test("Agents & rules: each strategy once with its task count, the unreadable apart, the operator as plain 'you'", () => {
  const { blocks, unreadable } = w.rulesOf([
    hold("a"),
    hold("b", { strategy: strategy("autonomous") }),
    hold("c"),
    hold("d", { strategy: null, unreadable: "a newer spec" }),
  ]);
  assert.deepEqual(blocks.map((b) => w.rulesLine(b)), ["design-reviewed · 2 tasks", "autonomous · 1 task"]);
  assert.deepEqual(unreadable.map((h) => h.uid), ["d"]);
  assert.equal(w.whoWords(["operator", "coordinator"]), "you, coordinator");
  assert.equal(w.whoWords([]), "nobody");
  // Acts as: the credential on the line, its provenance behind the ⓘ.
  assert.equal(w.credentialWords(agent()), "container credential");
  assert.equal(w.credentialWords(agent({ grant: 7 })), "role token (grant 7)");
  assert.equal(w.credentialWords(agent({ role_from: "container_default", grant: 3 })), "container credential (assumed)");
  assert.equal(w.credentialWords(agent({ role_from: "agent_type", agent_type: "reviewer" })), "agent type reviewer");
  assert.equal(
    w.mustAskLine(["run anything outside its sandbox (run requests)", "approve designs", "land", "grant reviewers"]),
    "run requests · approve designs · land · grant reviewers",
  );
});

// ---- the page, as drawn -------------------------------------------------------------------------

test("no sub-tab switch unmounts the terminal pane: it is mounted once, unconditionally, and the sub-tabs cover it", () => {
  const tab = read("tabs", "SessionsTab.tsx");
  assert.equal((tab.match(/<TerminalPane \/>/g) ?? []).length, 1, "one terminal pane");
  assert.match(
    tab,
    /<div className="session-stage">\s*\{\/\*[\s\S]*?\*\/\}\s*<TerminalPane \/>/,
    "the stage's first child, behind no condition",
  );
  // The pane's slot does not depend on the sub-tab: the page is a sibling drawn over the body.
  const stage = tab.slice(tab.indexOf('<div className="session-stage">'), tab.indexOf('<aside className="needs-rail"'));
  assert.doesNotMatch(stage, /\bsub [!=]==|\bsub\)|\{sub\}/, "nothing in the stage reads the sub-tab");
  assert.match(tab, /const page = pageOf\(row !== undefined, sub, other\);/);
  assert.match(tab, /\{page !== undefined && \(\s*<div className="subtab-page"/);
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
  assert.match(tab, /<aside className="needs-rail" aria-label="Needs you">\s*\{row === undefined \|\| rail === undefined \? \(\s*<p className="muted rail-empty">Nothing needs you<\/p>/);
  const pane = read("executions", "RequestsPane.tsx");
  assert.match(pane, /rail\.count === 0 && <p className="muted rail-empty">Nothing needs you<\/p>/);
});

test("a jump into a session's task goes through navigation.ts and opens the Work sub-tab; a run opens its output", () => {
  const tab = read("tabs", "SessionsTab.tsx");
  assert.match(tab, /nav\.openSession\(row\.session, \{ sub: subTabFor\("task"\), task: uid \}\)/);
  assert.match(tab, /link\.kind === "run" \? setOverlay\(\{ kind: "output", id: link\.id \}\) : historyJump\(link\)/);
  assert.match(tab, /<SessionHistoryPanel\s+key=\{row\.session\}\s+session=\{row\.session\}/, "the History sub-tab is the one-journal component");
  assert.doesNotMatch(tab, /aria-label="Timeline"|kind: "timeline"|kind: "holds"/, "no history overlay, no holds overlay");
});

// ---- Back through the History sub-tab --------------------------------------------------------------

/**
 * The Sessions tab's page state as the window holds it, and the two requests that move it — as
 * SessionsTab.tsx's effects apply them: a session request (a jump, or *Back*, App.tsx's `back`
 * sending the place's sub-tab, task and timeline in one request), and a task's or plan's timeline
 * link. `here` is what the tab reports for *Back* (`sessionPlace`).
 */
function tab(session) {
  const s = { session, subs: new Map(), other: undefined, task: undefined };
  const sub = () => w.subTabOf(s.subs, s.session);
  const page = () => w.pageOf(s.session !== undefined, sub(), s.other);
  return {
    s,
    sub,
    page,
    here: () => w.sessionPlace({ session: s.session, sub: sub(), page: page(), task: s.task, other: s.other, name: s.session === undefined ? undefined : "S" }),
    askSession(req) {
      s.session = req.session;
      s.other = undefined; // pick
      const shows = w.requestShows(req);
      if (shows.sub !== undefined) s.subs = w.withSubTab(s.subs, req.session, shows.sub);
      if (shows.task !== undefined) s.task = shows.task;
      s.other = shows.other;
    },
    askTimeline(req) {
      const asked = w.otherOf(req);
      if (asked === undefined) {
        this.askSession({ session: req.id, sub: "history" });
        return;
      }
      s.other = asked;
      if (s.session !== undefined) s.subs = w.withSubTab(s.subs, s.session, "history");
    },
  };
}
/** App.tsx's `back`, as one request per place. */
function back(t, h) {
  const place = h.back();
  if (place.session !== undefined) t.askSession({ ...place, session: place.session });
  else if (place.timeline !== undefined) t.askTimeline(place.timeline);
  return place;
}

test("History → a task's timeline link → Back shows the session's own history again", () => {
  const h = new nav.BackHistory();
  const t = tab("s1");
  t.askSession({ session: "s1", sub: "history" });
  h.report(t.here());
  assert.equal(t.page(), "history");
  assert.equal(t.s.other, undefined, "the session's own history");
  // A task with no design: its link opens the task's timeline in History (openTimeline, a jump within the tab).
  h.jump("sessions", "sessions", true);
  t.askTimeline({ scope: "task", id: "task:a" });
  h.report(t.here());
  assert.deepEqual(t.s.other, { scope: "task", id: "task:a" });
  assert.deepEqual(t.here().timeline, { scope: "task", id: "task:a" }, "the place carries what History shows");
  const place = back(t, h);
  assert.equal(place.timeline, undefined);
  assert.equal(t.page(), "history");
  assert.equal(t.s.other, undefined, "Back shows the session's history, not the task's timeline");
  // Forward again through the link, then Back from another tab to the task's timeline: restored.
  t.askTimeline({ scope: "task", id: "task:a" });
  h.report(t.here());
  h.jump("sessions", "design");
  back(t, h);
  assert.deepEqual(t.s.other, { scope: "task", id: "task:a" }, "a place that showed the timeline shows it again");
});

test("a session timeline link shows that session's own history, never a task's left over", () => {
  const t = tab("s1");
  t.askTimeline({ scope: "task", id: "task:a" });
  t.askTimeline({ scope: "session", id: "s2" });
  assert.equal(t.s.session, "s2");
  assert.equal(t.page(), "history");
  assert.equal(t.s.other, undefined);
});

test("a task's timeline asked for with no session selected has a page to draw on", () => {
  const t = tab(undefined);
  assert.equal(t.page(), undefined, "nothing asked: the empty state covers the terminal");
  t.askTimeline({ scope: "task", id: "task:a" });
  assert.equal(t.page(), "history");
  assert.deepEqual(t.here(), { tab: "sessions", timeline: { scope: "task", id: "task:a" }, label: "a timeline" });
  assert.equal(w.pageOf(true, "terminal", { scope: "task", id: "x" }), undefined, "with a session, the Terminal sub-tab is not covered");
  assert.equal(w.pageOf(true, "work", undefined), "work");
  const tabSrc = read("tabs", "SessionsTab.tsx");
  assert.match(tabSrc, /\{page !== undefined && \(\s*<div className="subtab-page"/, "the page is drawn whenever there is one, session or not");
  assert.match(tabSrc, /setOther\(shows\.other\);/, "a session request sets History's timeline to its own, none included");
  const app = read("App.tsx");
  assert.match(app, /askSession\(place\.session, place\);\s*else if \(place\.tab === "sessions" && place\.timeline !== undefined\) askTimeline/);
});

test("every derived count and state word on the page explains itself, and link-looking things record Back", () => {
  assert.match(w.badgeWords("terminal", { kind: "count", n: 3, alert: true }), /^3 things wait on you/);
  assert.match(w.badgeWords("work", { kind: "count", n: 1, alert: true }), /^1 task waits on a decision only you can make/);
  assert.match(w.badgeWords("history", { kind: "dot" }), /failed and you have not opened its output/);
  assert.match(w.GROUP_STATE_EXPLAIN, /no reviewer on it/);
  assert.match(w.GROUP_STATE_EXPLAIN, /review round N/);
  const tabSrc = read("tabs", "SessionsTab.tsx");
  assert.match(tabSrc, /<Explained text=\{badgeWords\(t, b\)\} focusable=\{false\}>/);
  const rules = read("sessions", "AgentsRules.tsx");
  assert.match(rules, /Last recorded step/);
  assert.doesNotMatch(rules, /Last event|title=\{/, "no native tooltip on a row: the explanations are the only hover cards");
  const page = read("sessions", "WorkPage.tsx");
  assert.match(page, /<Explained text=\{GROUP_STATE_EXPLAIN\}>\{group\.state\}<\/Explained>/);
  assert.match(tabSrc, /onSelect=\{openWorkTask\}/);
  assert.match(tabSrc, /onRole=\{\(\) => nav\.openSession\(row\.session, \{ sub: "agents" \}\)\}/);
  assert.match(tabSrc, /onClick=\{\(\) => nav\.openSession\(row\.session, \{ sub: "history" \}\)\}/);
});
