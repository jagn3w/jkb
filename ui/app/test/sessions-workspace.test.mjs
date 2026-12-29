//! The Sessions workspace's rules without a window (the Sessions tab design): the strip's order and
//! what a chip says, the three terminal-area states, *More sessions*' grouping and search, the header's
//! and *Agents & rules*' wording, a request's command line and a history row's status, and which
//! failed runs keep their dot.
//
// Bundled with esbuild, as in shell.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-workspace-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const renderer = path.join(here, "..", "src", "renderer", "src");
const ws = await load(path.join(renderer, "sessions", "workspace.ts"));
const opened = await load(path.join(renderer, "executions", "opened.ts"));
const command = await load(path.join(renderer, "executions", "command.ts"));
const term = await load(path.join(renderer, "terminal", "state.ts"));
const resume = await load(path.join(renderer, "sessions", "resume.ts"));

const NOW = 1_800_000_000_000;
const MIN = 60_000;
const row = (session, over = {}) => ({
  session,
  live: true,
  holders: [],
  cwd: `/home/vscode/repos/jkb/${session}`,
  startedAt: NOW - 60 * MIN,
  seenAt: NOW - MIN,
  endedAt: null,
  endReason: null,
  notify: null,
  needsInput: false,
  prompt: null,
  ...over,
});
const summary = (over = {}) => ({
  session: "s",
  state: "live",
  cwd: "/w",
  started_at_ms: null,
  ended_at_ms: null,
  claims: 1,
  last_event_ms: NOW - 2 * MIN,
  stalled: false,
  stalled_for_ms: null,
  ...over,
});
const strategy = (name, toggles) => ({
  name,
  pinned: true,
  describe: "d",
  graph: "design-gate",
  phases: ["design", "design_review", "implement", "review", "landable", "landed"],
  toggles,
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
  strategy: strategy("design-reviewed", [
    { name: "approves_design", label: "approves designs", roles: ["operator"] },
    { name: "lands", label: "lands", roles: ["operator"] },
  ]),
  unreadable: null,
  ...over,
});
const agent = (over = {}) => ({
  agent_id: null,
  agent_type: null,
  role: "coordinator",
  role_from: "credential",
  grant: null,
  task: null,
  task_title: null,
  live: false,
  last_event_ms: null,
  ...over,
});

test("the dot: a run request first, then input, then a permission prompt — each said in words", () => {
  assert.deepEqual(ws.needOf(null, 2), { kind: "requests", count: 2 });
  assert.deepEqual(ws.needOf({ session: "a", state: "awaiting_user", tool: "" }, 0), { kind: "input" });
  assert.deepEqual(ws.needOf({ session: "a", state: "awaiting_tool", tool: "Bash" }, 0), { kind: "permission", tool: "Bash" });
  assert.deepEqual(ws.needOf({ session: "a", state: "awaiting_user", tool: "" }, 1), { kind: "requests", count: 1 }, "a request is named first");
  assert.equal(ws.needOf(null, 0), undefined);
  assert.equal(ws.needOf({ session: "a", state: null, tool: "" }, 0), undefined, "a record without a derived state is no dot");
  assert.equal(ws.needWords({ kind: "requests", count: 1 }), "1 run request waiting");
  assert.equal(ws.needWords({ kind: "requests", count: 3 }), "3 run requests waiting");
  assert.equal(ws.needWords({ kind: "permission", tool: "Bash" }), "awaiting permission: Bash");
  const dotted = ws.dottedSessions(
    [{ session: "a", state: "awaiting_tool", tool: "x" }, { session: "b", state: null, tool: "" }],
    new Map([["c", 1]]),
    new Set(["d"]),
  );
  assert.deepEqual([...dotted].sort(), ["a", "c", "d"], "the tab counts every dotted chip and every unseen failure");
});

test("a chip's ink: working when seen lately, idle when not, stalled by Rust's rule with how long", () => {
  assert.deepEqual(ws.inkOf(row("a"), undefined, NOW), { kind: "working" });
  assert.deepEqual(ws.inkOf(row("a", { seenAt: NOW - 10 * MIN }), undefined, NOW), { kind: "idle" });
  assert.deepEqual(ws.inkOf(row("a"), { summary: summary({ stalled: true, stalled_for_ms: 40 * MIN }) }, NOW), { kind: "stalled", text: "stalled 40m" });
  assert.deepEqual(ws.inkOf(row("a", { live: false }), undefined, NOW), { kind: "ended" });
  assert.equal(ws.shortSpan(3 * 3_600_000), "3h");
  assert.equal(ws.shortSpan(3 * 86_400_000), "3d");
});

test("the strip: live sessions in start order, the selected one wherever it falls, then the ended chips added", () => {
  const rows = Array.from({ length: 9 }, (_, i) => row(`s${i}`, { startedAt: NOW - (9 - i) * MIN }));
  // A state change reorders nothing: the start time is the order.
  rows[4] = { ...rows[4], notify: { session: "s4", state: "awaiting_user", tool: "" }, needsInput: true };
  const ended = row("e1", { live: false, endedAt: NOW - MIN });
  const shuffled = [rows[8], ended, ...rows.slice(0, 8).reverse()];
  const { strip, more } = ws.stripOf(shuffled, ["e1", "gone"], undefined, NOW);
  assert.deepEqual(strip.map((r) => r.session), ["s0", "s1", "s2", "s3", "s4", "s5", "e1"]);
  assert.deepEqual(more.map((r) => r.session), ["s6", "s7", "s8"]);
  const picked = ws.stripOf(shuffled, [], "s8", NOW);
  assert.deepEqual(picked.strip.map((r) => r.session), ["s0", "s1", "s2", "s3", "s4", "s5", "s8"]);
  assert.deepEqual(picked.more.map((r) => r.session), ["s6", "s7"]);
});

test("a live session not seen for 7 days leaves the strip for Not seen since, still live, and Ended wins once proved", () => {
  const DAY = 24 * 60 * MIN;
  const edge = row("edge", { startedAt: NOW - 30 * DAY, seenAt: NOW - 7 * DAY });
  const late = row("late", { startedAt: NOW - 40 * DAY, seenAt: NOW - 7 * DAY - 1 });
  const older = row("older", { startedAt: NOW - 50 * DAY, seenAt: NOW - 70 * DAY });
  const launched = row("launched", { startedAt: null, seenAt: null });
  const recent = row("recent");
  const proved = row("proved", { live: false, seenAt: NOW - 70 * DAY, endedAt: NOW - MIN, endReason: "gone" });
  const rows = [older, late, edge, launched, recent, proved];

  assert.equal(ws.isStale(edge, NOW), false, "seen exactly 7 days ago: still in the strip");
  assert.equal(ws.isStale(late, NOW), true, "a millisecond past 7 days: out");
  assert.equal(ws.isStale(launched, NOW), false, "never seen (just launched): not stale");
  assert.equal(ws.isStale(proved, NOW), false, "a proved end is ended, not stale");

  const { strip, more, stale } = ws.stripOf(rows, [], undefined, NOW);
  assert.deepEqual(strip.map((r) => r.session), ["edge", "recent", "launched"]);
  assert.deepEqual(more, []);
  assert.deepEqual(stale.map((r) => r.session), ["late", "older"], "most recently seen first");
  // It is not called ended: it stays out of the ended groups, and picking it shows Live elsewhere.
  assert.deepEqual(ws.endedGroups(rows, NOW).groups.flatMap((g) => g.rows.map((r) => r.session)), ["proved"]);
  assert.deepEqual(ws.areaOf(late, undefined, NOW), { kind: "elsewhere", quietMs: 7 * DAY + 1, resumable: true });
  // Picked (or added from More sessions), it takes a chip and leaves the stale list.
  const picked = ws.stripOf(rows, [], "late", NOW);
  assert.deepEqual(picked.strip.map((r) => r.session), ["edge", "recent", "launched", "late"]);
  assert.deepEqual(picked.stale.map((r) => r.session), ["older"]);
  const added = ws.stripOf(rows, ["older"], undefined, NOW);
  assert.deepEqual(added.strip.map((r) => r.session), ["edge", "recent", "launched", "older"]);
  // A sweep proves it ended: it is Ended, in the ended groups, and no longer "not seen since".
  const ended = { ...late, live: false, endedAt: NOW, endReason: "gone" };
  const after = ws.stripOf([older, ended, edge], [], undefined, NOW);
  assert.deepEqual(after.stale.map((r) => r.session), ["older"]);
  assert.deepEqual(ws.areaOf(ended, undefined, NOW), { kind: "ended" });
});

test("the terminal area: Here when the app runs it, Live elsewhere with Resume only after 30 quiet minutes, else Ended", () => {
  assert.deepEqual(ws.areaOf(row("a"), { key: 4 }, NOW), { kind: "here", key: 4 });
  assert.deepEqual(ws.areaOf(row("a", { live: false }), { key: 4 }, NOW), { kind: "here", key: 4 }, "a terminal running it is the app's own record");
  assert.deepEqual(ws.areaOf(row("a", { seenAt: NOW - 29 * MIN }), undefined, NOW), { kind: "elsewhere", quietMs: 29 * MIN, resumable: false });
  assert.deepEqual(ws.areaOf(row("a", { seenAt: NOW - 30 * MIN }), undefined, NOW), { kind: "elsewhere", quietMs: 30 * MIN, resumable: true });
  assert.deepEqual(ws.areaOf(row("a", { seenAt: null }), undefined, NOW), { kind: "elsewhere", quietMs: null, resumable: false }, "never seen: not offered");
  assert.deepEqual(ws.areaOf(row("a", { live: false }), undefined, NOW), { kind: "ended" });
  assert.equal(ws.directoryGone("/r/wt", "/r/wt does not exist"), true);
  assert.equal(ws.directoryGone("/r/wt/", "/r/wt does not exist"), true);
  assert.equal(ws.directoryGone("/r/wt", "/r/wt is not inside a git checkout"), false);
  assert.equal(ws.directoryGone("", " does not exist"), false);
});

/**
 * The Sessions tab's pane effect, render by render, as SessionsTab.tsx runs it: `paneStep` over the
 * pane seen at the last step and the selected session's owning terminal, then the follow (the strip
 * takes the pane's session) or the bring-forward (`select` with `focus: false`). Returns where it
 * settled and how many renders that took; throws if it never does.
 */
function settle(tab, limit = 10) {
  let { terminals, selected, seen } = tab;
  for (let renders = 1; renders <= limit; renders++) {
    const owner = resume.owningTerminals(terminals.entries).get(selected)?.key;
    const step = ws.paneStep(seen, terminals.pane, owner, seen !== undefined && !terminals.entries.some((e) => e.key === seen));
    if (step.kind === "none") return { terminals, selected, seen, renders };
    if (step.kind === "stay") {
      seen = step.pane;
      continue;
    }
    if (step.kind === "bring") {
      terminals = term.reduce(terminals, { type: "select", key: step.key, focus: false });
      continue;
    }
    seen = step.pane;
    const entry = terminals.entries.find((e) => e.key === step.pane && e.placement === "pane");
    if (entry?.spec.sessionUuid !== undefined) selected = entry.spec.sessionUuid;
  }
  throw new Error(`the pane and the selection did not settle in ${limit} renders`);
}

test("Here shows the session's own terminal: a re-attach relaunching it with focus false brings it forward, taking no focus", () => {
  const A = "0f8fad5b-d9cb-469f-a165-70867728950e";
  const E = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
  const claude = (uuid) => ({ target: "container", cwd: "/home/vscode/repos/jkb", argv: ["claude"], title: uuid, sessionUuid: uuid });
  // E ran in the pane and ended; the operator went back to A, which runs.
  let s = term.reduce(term.INITIAL_STATE, { type: "open", key: 1, spec: claude(A), placement: "pane" });
  s = term.reduce(s, { type: "status", key: 1, status: { kind: "running" } });
  s = term.reduce(s, { type: "open", key: 2, spec: claude(E), placement: "pane" });
  s = term.reduce(s, { type: "status", key: 2, status: { kind: "exited", exitCode: 0 } });
  s = term.reduce(s, { type: "select", key: 1 });
  const focused = s.focus;
  const ended = row(E, { live: false, endedAt: NOW - MIN });
  assert.deepEqual(ws.areaOf(ended, resume.owningTerminals(s.entries).get(E), NOW), { kind: "ended" });
  // The Container tab's re-attach relaunches E in place, with focus false: the pane stays on A.
  const before = s;
  s = term.reduce(s, { type: "restart", key: 2, spec: claude(E) });
  assert.equal(s.pane, 1);
  const area = ws.areaOf(ended, resume.owningTerminals(s.entries).get(E), NOW);
  assert.deepEqual(area, { kind: "here", key: 2 });
  assert.equal(ws.paneToShow(area, s.pane), 2, "E's header must not sit over A's terminal: the area covers the pane");
  let tab = settle({ terminals: s, selected: E, seen: 1 });
  assert.equal(tab.terminals.pane, 2, "the Sessions tab brought E's terminal forward");
  assert.equal(tab.selected, E);
  assert.equal(tab.terminals.focus, focused, "and the focus stayed where it was: nobody clicked");
  assert.equal(ws.paneToShow(area, tab.terminals.pane), undefined, "once the pane agrees, the cover goes");
  assert.equal(ws.paneToShow({ kind: "ended" }, 1), undefined);
  assert.equal(ws.paneToShow({ kind: "elsewhere", quietMs: null, resumable: false }, 1), undefined);

  // One batch relaunches E in place AND opens F fresh (ContainerTab.tsx's re-attach loop): the pane
  // moved to F while E became Here. The pane's move wins, the strip follows it, and nothing selects back.
  const F = "16fd2706-8baf-433b-82eb-8c7fada847da";
  s = term.reduce(before, { type: "restart", key: 2, spec: claude(E) });
  s = term.reduce(s, { type: "open", key: 3, spec: claude(F), placement: "pane", focus: false });
  assert.equal(s.pane, 3);
  tab = settle({ terminals: s, selected: E, seen: 1 });
  assert.equal(tab.terminals.pane, 3, "settled on the pane's terminal");
  assert.equal(tab.selected, F, "with the strip on the session it runs");
  assert.ok(tab.renders <= 3, `settled in ${tab.renders} renders`);
  assert.equal(tab.terminals.focus, focused, "and no focus moved");
  // The same batch in the other order (open, then relaunch) settles too.
  s = term.reduce(before, { type: "open", key: 3, spec: claude(F), placement: "pane", focus: false });
  s = term.reduce(s, { type: "restart", key: 2, spec: claude(E) });
  tab = settle({ terminals: s, selected: E, seen: 1 });
  assert.deepEqual([tab.terminals.pane, tab.selected], [3, F]);

  // The rule itself: a moved pane is followed and nothing else; an unmoved one brings the owner forward.
  assert.deepEqual(ws.paneStep(1, 3, 2), { kind: "follow", pane: 3 });
  assert.deepEqual(ws.paneStep(1, 1, 2), { kind: "bring", key: 2 });
  assert.deepEqual(ws.paneStep(2, 2, 2), { kind: "none" });
  assert.deepEqual(ws.paneStep(2, 2, undefined), { kind: "none" });
  assert.deepEqual(ws.paneStep(2, 3, undefined, true), { kind: "stay", pane: 3 }, "the pane moved because its terminal closed");
  assert.deepEqual(ws.paneStep(undefined, 3, undefined, true), { kind: "follow", pane: 3 }, "nothing was seen: the first pane is followed");

  // *End session…* on A, with F beside it in the pane: A's terminal closes and the pane moves to F by
  // itself. The strip stays on A, which now shows Ended with Resume here, instead of jumping to F.
  let ending = term.reduce(term.INITIAL_STATE, { type: "open", key: 1, spec: claude(F), placement: "pane" });
  ending = term.reduce(ending, { type: "open", key: 2, spec: claude(A), placement: "pane" });
  ending = term.reduce(ending, { type: "status", key: 2, status: { kind: "running" } });
  ending = term.reduce(ending, { type: "close", key: 2 });
  assert.equal(ending.pane, 1, "the pane shows F now");
  tab = settle({ terminals: ending, selected: A, seen: 2 });
  assert.equal(tab.selected, A, "A stays selected");
  assert.deepEqual(ws.areaOf(row(A, { live: false, endedAt: NOW }), resume.owningTerminals(tab.terminals.entries).get(A), NOW), { kind: "ended" }, "and its area covers F's terminal, Ended");

  // The area only draws: the one place that selects is the Sessions tab's effect, beside the follow.
  const drawn = fs.readFileSync(path.join(renderer, "sessions", "TerminalArea.tsx"), "utf8");
  assert.match(drawn, /hidden=\{area\.kind === "here" && misplaced === undefined && notice === undefined\}/);
  assert.match(drawn, /const misplaced = paneToShow\(area, terminals\.state\.pane\);/);
  assert.doesNotMatch(drawn, /\.select\b|selectTerminal/, "TerminalArea selects no terminal");
  const sessionsTab = fs.readFileSync(path.join(renderer, "tabs", "SessionsTab.tsx"), "utf8");
  assert.match(sessionsTab, /const step = paneStep\(seen, key, ownerKey, seen !== undefined && !paneRef\.current\.some\(\(e\) => e\.key === seen\)\);/);
  assert.match(sessionsTab, /if \(step\.kind === "bring"\) selectTerminal\(step\.key, \{ focus: false \}\);/);
  assert.match(drawn, /data-misplaced=\{misplaced !== undefined \|\| undefined\}/);
  const css = fs.readFileSync(path.join(renderer, "styles", "sessions.css"), "utf8");
  assert.match(css, /\.terminal-area\[data-area="here"\]\[data-misplaced\] \{\s*inset: 0;\s*background: var\(--bg\);/, "Here's see-through area covers the pane while misplaced");
});

test("More sessions groups the last 7 days by day, newest first, and keeps the older apart; the search needs every word", () => {
  const day = 86_400_000;
  const date = (ms) => `D${Math.round((NOW - ms) / day)}`;
  const rows = [
    row("live"),
    row("today", { live: false, endedAt: NOW - MIN }),
    row("yesterday", { live: false, endedAt: NOW - day }),
    row("three", { live: false, endedAt: NOW - 3 * day }),
    row("old", { live: false, endedAt: NOW - 8 * day }),
  ];
  const { groups, older } = ws.endedGroups(rows, NOW, date);
  assert.deepEqual(groups.map((g) => [g.label, g.rows.map((r) => r.session)]), [
    ["Today", ["today"]],
    ["Yesterday", ["yesterday"]],
    ["D3", ["three"]],
  ]);
  assert.deepEqual(older.map((r) => r.session), ["old"]);
  assert.equal(ws.matchesSearch("", ["x"]), true);
  assert.equal(ws.matchesSearch("Parser feat", ["Write the parser", "feat/a"]), true);
  assert.equal(ws.matchesSearch("parser main", ["Write the parser", "feat/a"]), false);
  assert.equal(ws.endedWhy("prompt_input_exit"), "exited");
  assert.equal(ws.endedWhy("gone"), "its process is gone (a rebuild?)");
  assert.equal(ws.whatItDid([hold("a", { phase: "landed" }), hold("b")]), "landed: Task a; Task b — implement");
});

test("a session is named by its work, never its id; the same name is told apart by branch", () => {
  const card = { name: { rung: "task", uid: "t", title: "Write the parser", more: 0 }, summary: summary() };
  assert.equal(ws.nameOf(row("a"), card, () => ""), "Write the parser");
  assert.equal(ws.nameOf(row("a", { prompt: { title: "Discuss X" } }), undefined, () => "", "Design · Discuss X"), "Design · Discuss X");
  assert.equal(ws.nameOf(row("a", { cwd: "/home/vscode/repos/jkb/wt" }), undefined, () => ""), "…/jkb/wt");
  // A *New prompt*'s recorded title is the button's word, never a name, even before the summary answers.
  assert.equal(ws.nameOf(row("a", { cwd: "/home/vscode/repos/jkb/wt", prompt: { launch: "new", title: "New" } }), undefined, () => "", "Design · New"), "…/jkb/wt");
  assert.equal(ws.nameOf(row("a", { cwd: "" }), undefined, () => ""), "session");
  const names = ws.distinctNames([
    { session: "1", name: "Fix", branch: "a" },
    { session: "2", name: "Fix", branch: "b" },
    { session: "3", name: "Other", branch: "c" },
  ]);
  assert.deepEqual([...names.values()], ["Fix · a", "Fix · b", "Other"]);
});

test("the header counts only the subagents running; Agents & rules folds the finished ones, newest first", () => {
  // Operator report 2026-12-12: "coordinator, 40 agents" on a session running none -- the count was
  // every subagent the session had ever started.
  // An unmapped subagent: no type, so no role.
  const sub = (id, over = {}) => agent({ agent_id: id, role: null, role_from: "none", ...over });
  const done = (id, at) => sub(id, { ended_ms: at });
  const card = {
    agents: [agent(), done("old", NOW - 60 * MIN), sub("busy", { ended_ms: null }), done("new", NOW - MIN), sub("legacy")],
    holds: [hold("a")],
  };
  assert.equal(ws.roleSummary(card, "design-reviewed"), "coordinator, 2 agents running, design-reviewed", "a field an older jkb leaves out reads as running");
  assert.deepEqual(ws.runningAgents(card.agents).map((a) => a.agent_id), ["busy", "legacy"], "the main agent is never one of them");
  assert.deepEqual(ws.finishedAgents(card.agents).map((a) => a.agent_id), ["new", "old"], "the newest end first");
  assert.equal(ws.roleSummary({ agents: [agent(), done("x", NOW), done("y", NOW)], holds: [hold("a")], strategy: null }, "design-reviewed"), "coordinator, design-reviewed", "none running: no count at all");
  assert.equal(ws.roleWords({ agents: [agent(), sub("x")], holds: [] }), "coordinator, 1 agent running");
  // Operator report 2026-12-12: the header names what every running subagent shares -- the role its
  // real type (`jkb-implementer`) maps to, not the type itself.
  const impl = (id, over = {}) => sub(id, { agent_type: "jkb-implementer", role: "implementer", role_from: "agent_type", ...over });
  const rev = (id) => sub(id, { agent_type: "jkb-reviewer", role: "reviewer", role_from: "agent_type" });
  assert.equal(
    ws.roleWords({ agents: [agent(), impl("a"), impl("b"), impl("c"), impl("d"), done("r", NOW)], holds: [] }),
    "coordinator, 4 implementers running",
    "a finished, untyped subagent does not mix them",
  );
  assert.equal(ws.roleWords({ agents: [agent(), impl("a")], holds: [] }), "coordinator, 1 implementer running");
  assert.equal(ws.roleWords({ agents: [agent(), rev("a"), rev("b")], holds: [] }), "coordinator, 2 reviewers running");
  assert.equal(ws.roleWords({ agents: [agent(), impl("a"), rev("b")], holds: [] }), "coordinator, 2 agents running", "mixed roles");
  assert.equal(
    ws.roleWords({ agents: [agent(), impl("a"), impl("b", { agent_type: "general-purpose" })], holds: [] }),
    "coordinator, 2 implementers running",
    "one role from two types is still that role",
  );
  assert.equal(
    ws.roleWords({ agents: [agent(), sub("a", { agent_type: "Explore" }), sub("b", { agent_type: "Explore" })], holds: [] }),
    "coordinator, 2 Explores running",
    "unmapped, the shared type names them",
  );
  assert.equal(ws.roleWords({ agents: [agent(), impl("a"), sub("b")], holds: [] }), "coordinator, 2 agents running", "an untyped one mixes them");
  const pane = fs.readFileSync(path.join(renderer, "sessions", "AgentsRules.tsx"), "utf8");
  assert.match(pane, /\{\[\.\.\.\(main === undefined \? \[\] : \[main\]\), \.\.\.running\]\.map/, "the grid lists the main agent and the running ones");
  assert.match(pane, /<details className="agents-finished">[\s\S]*?\{finished\.length\} finished/, "the finished ones fold under one line");
});

test("the header and Agents & rules word the facts session.summary carries, the operator as you", () => {
  const card = { agents: [agent(), agent({ agent_id: "x", agent_type: "implementer", role: "implementer", role_from: "agent_type" }), agent({ agent_id: "y" })], holds: [hold("a"), hold("b")] };
  assert.equal(ws.roleSummary(card, "design-reviewed"), "coordinator, 2 agents running, design-reviewed");
  assert.equal(ws.roleWords({ agents: [], holds: [] }), "no role");
  assert.equal(ws.holdLine, undefined, "the \"title — phase\" line is gone: tasks are drawn as rows");
  assert.deepEqual(ws.toggleWho({ roles: ["operator", "coordinator"] }), [{ name: "you", you: true }, { name: "coordinator", you: false }]);
  assert.equal(ws.roleFromWords(agent()), "the container credential, checked on each call");
  assert.equal(ws.roleFromWords(agent({ grant: 7 })), "role token (grant 7)");
  assert.match(ws.roleFromWords(agent({ role_from: "container_default", grant: 3 })), /^the container credential — assumed/);
  assert.equal(ws.roleFromWords(agent({ role_from: "agent_type", agent_type: "reviewer" })), "agent type reviewer");
  assert.equal(ws.mustAsk, undefined, "Must ask you is gone: its every-held-task rule contradicted the session's own strategy");
  const may = (ds) => ds.filter((d) => d.may).map((d) => d.key);
  // The session's own strategy decides, read from a task that runs it when no listing says.
  const autonomous = hold("c", {
    strategy: strategy("autonomous", [
      { name: "approves_design", label: "approves designs", roles: ["operator"] },
      { name: "lands", label: "lands", roles: ["operator", "coordinator"] },
    ]),
  });
  assert.deepEqual(may(ws.sessionDecisions({ agents: [agent()], holds: [autonomous], strategy: "autonomous" })), ["land"]);
  // Another task on stricter rules does not take landing away from the session's own rules.
  assert.deepEqual(may(ws.sessionDecisions({ agents: [agent()], holds: [autonomous, hold("d")], strategy: "autonomous" })), ["land"]);
  // The listing's entry wins over a held task's, and an unknown strategy decides nothing for the coordinator.
  const listed = [{ name: "autonomous", toggles: [{ name: "approves_design", label: "", roles: ["operator", "coordinator"] }] }];
  assert.deepEqual(may(ws.sessionDecisions({ agents: [agent()], holds: [autonomous], strategy: "autonomous" }, "design-reviewed", listed)), ["approve_design"]);
  assert.deepEqual(may(ws.sessionDecisions({ agents: [agent()], holds: [], strategy: "unknown" })), []);
});

test("a request's command: the summary when there is one, else the argv shown escaped and ellipsized", () => {
  assert.equal(command.commandLine(["git", "push", "origin", "main"], { text: "Push main → origin" }), "Push main → origin");
  assert.equal(command.commandLine(["rm", "-rf‮", "x "], undefined), "rm -rf\\u{202e} x␠");
  assert.equal(command.commandLine(["a".repeat(200)], undefined, 10), `${"a".repeat(10)}…`);
  assert.equal(command.dirTailShown("/home/vscode/repos/jkb/wt"), "…/jkb/wt");
  assert.deepEqual(command.historyStatus({ state: "finished", outcome: "exited", exit_status: 0 }), { text: "exit 0", alert: false });
  assert.deepEqual(command.historyStatus({ state: "finished", outcome: "exited", exit_status: 2 }), { text: "exit 2", alert: true });
  assert.deepEqual(command.historyStatus({ state: "finished", outcome: "timed_out" }), { text: "timed out", alert: true });
  assert.deepEqual(command.historyStatus({ state: "declined" }), { text: "declined", alert: false });
  assert.deepEqual(command.historyStatus({ state: "expired", expire_reason: "superseded" }), { text: "expired (superseded)", alert: false });
  assert.equal(command.runDuration({ started_at: NOW - 90_000, ended_at: NOW }, NOW), "90s");
  assert.equal(command.runDuration({}, NOW), undefined);
});

test("a failed run keeps its dot until opened; the first start dots nothing older than itself", () => {
  const fresh = opened.parseOpened(null, NOW);
  assert.deepEqual(fresh, { since: NOW, ids: [] });
  assert.deepEqual(opened.parseOpened("not json", NOW), fresh);
  assert.deepEqual(opened.parseOpened(JSON.stringify({ since: 5, ids: [1] }), NOW), fresh, "a malformed record starts again");
  const failure = { id: "exec-2", state: "finished", outcome: "exited", exit_status: 1, ended_at: NOW + 1 };
  assert.equal(opened.isFailure(failure), true);
  assert.equal(opened.isFailure({ ...failure, exit_status: 0 }), false);
  assert.equal(opened.isFailure({ ...failure, state: "declined" }), false);
  assert.equal(opened.unseenFailure(fresh, failure), true);
  assert.equal(opened.unseenFailure(fresh, { ...failure, ended_at: NOW - 1 }), false, "older than the record");
  const seen = opened.withOpened(fresh, "exec-2");
  assert.equal(opened.unseenFailure(seen, failure), false);
  assert.equal(opened.withOpened(seen, "exec-2"), seen, "added once");
  let many = fresh;
  for (let i = 0; i < opened.OPENED_MAX + 5; i++) many = opened.withOpened(many, `exec-${i + 1}`);
  assert.equal(many.ids.length, opened.OPENED_MAX);
  assert.equal(many.ids[0], "exec-6", "the oldest go first");
  assert.deepEqual(opened.parseOpened(JSON.stringify(seen), NOW + 99), seen, "kept across a restart");
});

test("the approval peek scrolls inside its own box, so a long passage never draws over what follows it", () => {
  const css = fs.readFileSync(path.join(renderer, "styles", "executions.css"), "utf8");
  const rule = /\.request-peek-text \{([^}]*)\}/.exec(css);
  assert.ok(rule, "the peek text has a rule");
  const body = rule[1];
  assert.match(body, /max-height: 12em;/, "its height is capped");
  assert.match(body, /overflow: auto;/, "and what does not fit scrolls inside it, never over the cards and facts below");
  assert.match(body, /overflow-wrap: anywhere;/, "a long unbroken word wraps rather than widening the box");
  const pane = fs.readFileSync(path.join(renderer, "executions", "RequestsPane.tsx"), "utf8");
  assert.match(pane, /<EscapedPre text=\{peek\.text\} className="request-peek-text" \/>/, "the card and the Review & run overlay both draw it through this one class");
});

test("a request card's second line wraps its actions below the facts, never squeezing the facts", () => {
  // Operator report 2026-12-11: in the rail, below the command, the target, directory and expiry ran
  // together as ellipses left of Peek -- one unwrapping line with three buttons on it.
  const css = fs.readFileSync(path.join(renderer, "styles", "executions.css"), "utf8");
  const wraps = [...css.matchAll(/\.request-where \{([^}]*)\}/g)].map((m) => m[1]).join("\n");
  assert.match(wraps, /flex-wrap: wrap;/, "the line wraps");
  const actions = /\.request-actions \{([^}]*)\}/.exec(css);
  assert.ok(actions, "the actions have a rule");
  assert.match(actions[1], /margin-left: auto;/, "pushed right, on the facts' line or a row of their own");
  const pane = fs.readFileSync(path.join(renderer, "executions", "RequestsPane.tsx"), "utf8");
  const card = pane.slice(pane.indexOf("function RequestCard"), pane.indexOf("function RunRow"));
  assert.ok(card.length > 0, "the card is found");
  const group = card.slice(card.indexOf('<span className="request-actions">'));
  assert.ok(card.includes('<span className="request-actions">'), "the actions are one group");
  for (const b of ["Peek", "Jump", "Review &amp; run"]) {
    assert.ok(group.indexOf(b) < group.indexOf("</span>\n      </p>"), `${b} is inside the group`);
  }
  assert.ok(!card.includes('className="spacer"'), "no spacer, which wrapped alone and left the buttons on the left");
});

test("a request card and a run row show the request's number, which sessions name it by", () => {
  // Operator report 2026-12-12: a session said "approve exec-323" and nothing in the Requests view
  // showed which request that was.
  const pane = fs.readFileSync(path.join(renderer, "executions", "RequestsPane.tsx"), "utf8");
  const card = pane.slice(pane.indexOf("function RequestCard"), pane.indexOf("function RunRow"));
  const row = pane.slice(pane.indexOf("function RunRow"));
  assert.match(card, /className="request-id" text=\{EXPLAIN\.requests\.id\}>\s*\{request\.id\}/, "the card shows its number, explained");
  assert.ok(card.indexOf("request-id") < card.indexOf("request-actions"), "on the facts' line, never in the wrapping action group");
  assert.match(row, /<code className="history-id">[\s\S]*?\{request\.id\}/, "a run row shows its number");
  const css = fs.readFileSync(path.join(renderer, "styles", "executions.css"), "utf8");
  assert.match(css, /grid-template-columns: 10px auto minmax\(0, 1fr\) auto auto;/, "the row has a column for it, and only the command is cut");
  const ids = /\.history-id,\s*\.request-id \{([^}]*)\}/.exec(css);
  assert.ok(ids, "the number has a rule");
  assert.match(ids[1], /white-space: nowrap;/, "never wrapped or cut");
});

test("an Ended or Live elsewhere session shows its actions before its task list, and the cover scrolls", () => {
  // Measured 2026-12-11: a coordinator session holding dozens of tasks showed "Ended." with no
  // Resume here — the task list came first and pushed the button below the area, which clips.
  const drawn = fs.readFileSync(path.join(renderer, "sessions", "TerminalArea.tsx"), "utf8");
  const ended = drawn.slice(drawn.indexOf('className="area-ended"'), drawn.indexOf("function EndedLine"));
  const list = ended.indexOf("<OpenAndFinished");
  assert.ok(list > 0, "the Ended session's tasks are the shared open-and-finished list");
  assert.ok(ended.indexOf("Resume here") < list, "Resume here comes before the Ended session's tasks");
  assert.ok(ended.indexOf("<EndedLine") < list, "and so does the summary beside it");
  assert.ok(ended.indexOf('className="area-summary"') < ended.indexOf("Resume here"), "Resume and the summary share one line");
  const elsewhere = drawn.slice(drawn.indexOf('className="area-elsewhere"'), drawn.indexOf('className="area-ended"'));
  assert.ok(elsewhere.indexOf("<OpenAndFinished") > 0, "Live elsewhere draws the same list");
  assert.ok(elsewhere.indexOf("Check again") < elsewhere.indexOf("<OpenAndFinished"), "Check again comes before the Live elsewhere session's tasks");
  assert.ok(elsewhere.indexOf("Resume here anyway") < elsewhere.indexOf("<OpenAndFinished"), "and so does Resume here anyway");
  assert.doesNotMatch(elsewhere, /<EndedLine/, "a live session has no summary: it has not ended");
  // One rendering of a session's tasks: no list of its own, no claim note, no "title — phase" line.
  assert.doesNotMatch(drawn, /<Holds|function Holds|\(not claimed\)|holdLine|taskDimmed/);
  const css = fs.readFileSync(path.join(renderer, "styles", "sessions.css"), "utf8");
  assert.match(css, /\.area-elsewhere,\s*\.area-ended \{\s*flex: 1;\s*min-height: 0;[^}]*overflow: auto;/, "the cover takes the column and scrolls what does not fit");
  assert.doesNotMatch(css, /\.area-holds/, "the old list's rules are gone");
});

test("finished tasks fold closed, one line each, with no glyph, claim or phase bar; a title is one line", async () => {
  const rows = fs.readFileSync(path.join(renderer, "sessions", "TaskRows.tsx"), "utf8");
  const finished = rows.slice(rows.indexOf("export function FinishedRows"), rows.indexOf("export function OpenAndFinished"));
  // Closed unless a jump named one of its rows while finished work is hidden (WorkPage's reveal).
  assert.match(finished, /open = false,/, "closed by default");
  assert.match(finished, /<details className="finished-fold" open=\{open \|\| undefined\}>/, "a disclosure, open only when asked");
  assert.doesNotMatch(finished, /task-glyph|PhaseBarView|claimed/, "a finished row has no glyph, claim or phase bar");
  assert.doesNotMatch(finished, /EXPLAIN\.full/, "a cut title opens no card: the whole title is in the task it opens");
  const page = fs.readFileSync(path.join(renderer, "sessions", "WorkPage.tsx"), "utf8");
  assert.match(page, /<FinishedRows rows=\{b\.finished\}/, "the Work tab's landed fold is the same rows");
  assert.doesNotMatch(page, /function TaskRowView|function PhaseBarView|landedLine/, "the rows are TaskRows.tsx's, not a copy");
  const css = fs.readFileSync(path.join(renderer, "styles", "sessions.css"), "utf8");
  for (const cls of ["task-title", "finished-title", "task-link"]) {
    const r = new RegExp(`\\.${cls} \\{([^}]*)\\}`).exec(css);
    assert.ok(r, `.${cls} has a rule`);
    assert.match(r[1], /overflow: hidden;[\s\S]*text-overflow: ellipsis;[\s\S]*white-space: nowrap;/, `.${cls} is one line, cut with an ellipsis`);
  }
  // Rendered: a card of 23 landed and 2 open tasks draws two rows and one closed fold counting 23.
  const outfile = path.join(work, "task-rows-render.cjs");
  await esbuild.build({
    stdin: {
      contents: `import { renderToString } from "react-dom/server";
        import { OpenAndFinished } from "./sessions/TaskRows";
        import { sessionWork } from "./sessions/work";
        export const render = (card) => renderToString(<OpenAndFinished work={sessionWork(card)} onOpen={() => {}} />);`,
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
  const { render } = require(outfile);
  const hold = (uid, over = {}) => ({
    uid,
    title: `A task title long enough to need cutting, ${uid}, with the rest of it in its body`,
    status: "in_progress",
    phase: "implement",
    claimed: true,
    claimed_at_ms: 1,
    bound_agents: [],
    strategy: null,
    unreadable: null,
    branch: null,
    onto: "fleet/x",
    lead: null,
    pr: null,
    waits_on: [],
    review_rounds: 0,
    ...over,
  });
  const holds = [hold("o1"), ...Array.from({ length: 23 }, (_, i) => hold(`l${i}`, { phase: "landed", status: "done" })), hold("o2")];
  const html = render({ holds, agents: [{ agent_id: null, ended_ms: 9, live: false, task: null }] });
  assert.equal(html.match(/class="task-row"/g)?.length, 2, "the two open tasks are rows");
  assert.equal(html.match(/<details/g)?.length, 1);
  assert.doesNotMatch(html, /<details[^>]*\sopen/, "the fold is closed");
  assert.match(html, /<summary>.*>23(?:<!-- -->)? finished</, "it counts the finished tasks");
  assert.equal(html.match(/class="finished-row"/g)?.length, 23);
  assert.equal(html.match(/a resume picks it up/g)?.length, 2, "the ended session's claimed open tasks are a resume's");
});

test("the header names the session's own strategy and how many of its open tasks differ, never a join", () => {
  // Operator screenshot 2026-12-18: "agent-designs-agent-lands@1 + design-reviewed".
  const strat = (name, from = "default") => ({ ...hold("x").strategy, name, from });
  const holds = [
    hold("a", { strategy: strat("autonomous", "session") }),
    hold("b", { strategy: strat("design-reviewed") }),
    hold("c", { strategy: strat("design-reviewed"), phase: "landed", status: "done" }),
    hold("d", { strategy: null, unreadable: "a newer jkb's spec" }),
  ];
  const card = { agents: [agent()], holds, strategy: "autonomous" };
  assert.equal(ws.strategyWords(card, "design-reviewed"), "autonomous, 2 open tasks follow other rules", "the picker's choice; an unreadable one counts; a landed one does not");
  assert.deepEqual(ws.strategyDiffers(card, "design-reviewed").map((h) => h.uid), ["b", "d"]);
  assert.equal(ws.strategyWords({ holds, strategy: null }, "design-reviewed"), "design-reviewed, 2 open tasks follow other rules", "no choice: the app default's name");
  assert.equal(ws.strategyWords({ holds: [holds[1], holds[2]], strategy: null }, "design-reviewed"), "design-reviewed", "none differing: no count");
  assert.equal(ws.roleSummary(card, "design-reviewed"), "coordinator, autonomous, 2 open tasks follow other rules");
});

test("the header compares a definition by name and version: the session's own newest version never counts", () => {
  // Operator screenshot 2026-12-18: "agent-designs-agent-lands, 17 tasks differ" counted the
  // session's own v2 tasks too, because a bare name was compared with `name@2`.
  const strat = (name, from = "session") => ({ ...hold("x").strategy, name, from });
  const holds = [
    hold("v2a", { strategy: strat("agent-designs-agent-lands@2") }),
    hold("v2b", { strategy: strat("agent-designs-agent-lands@2") }),
    hold("v1", { strategy: strat("agent-designs-agent-lands@1") }),
    hold("pinned", { strategy: strat("agent-designs-agent-lands@1", "operator") }),
    hold("dflt", { strategy: strat("design-reviewed", "default") }),
  ];
  const card = { agents: [agent()], holds, strategy: "agent-designs-agent-lands" };
  const listed = [{ name: "design-reviewed" }, { name: "agent-designs-agent-lands@2" }];
  assert.deepEqual(ws.strategyDiffers(card, "design-reviewed", listed).map((h) => h.uid), ["v1", "pinned", "dflt"]);
  assert.equal(ws.sessionIdentity(card, "design-reviewed", listed), "agent-designs-agent-lands@2");
  assert.equal(ws.strategyWords(card, "design-reviewed", listed), "agent-designs-agent-lands · v2, 3 open tasks follow other rules");
  // Without the listing no version is claimed: the name alone is compared.
  assert.deepEqual(ws.strategyDiffers(card, "design-reviewed").map((h) => h.uid), ["dflt"]);
  assert.equal(ws.otherRulesWords(1), "1 open task follows other rules");
});

test("'open tasks follow other rules' counts only what the session holds now", () => {
  // Operator screenshot 2026-12-20: "11 open tasks follow other rules" counted tasks finished agents were once bound to.
  const strat = (name) => ({ ...hold("x").strategy, name, from: "default" });
  const holds = [
    hold("mine", { strategy: strat("design-reviewed") }),
    hold("left", { claimed: false, bound_agents: ["gone"], strategy: strat("design-reviewed") }),
    hold("bound", { claimed: false, bound_agents: ["live"], strategy: strat("design-reviewed") }),
  ];
  const agents = [agent(), { ...agent(), agent_id: "gone", ended_ms: 5 }, { ...agent(), agent_id: "live", ended_ms: null }];
  const card = { agents, holds, strategy: "autonomous" };
  assert.deepEqual(ws.strategyDiffers(card, "design-reviewed").map((h) => h.uid), ["mine", "bound"], "a task only a finished agent was bound to is not counted");
});
