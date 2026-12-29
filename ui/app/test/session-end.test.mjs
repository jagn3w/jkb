//! Ending a working session is never one click (the integrated terminal design): the confirm's words
//! and its default, how the app records the end so the session shows Ended with Resume here at once,
//! and what closing the window or quitting asks.
//
// Bundled with esbuild, as in shell.test.mjs. The rules are pure functions, tested directly; the
// components are read only to pin that they call them.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-session-end-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.relative(here, entry).replaceAll(path.sep, "_")}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const src = path.join(here, "..", "src");
const renderer = path.join(src, "renderer", "src");
const end = await load(path.join(renderer, "sessions", "end.ts"));
const ws = await load(path.join(renderer, "sessions", "workspace.ts"));
const { confirmKey } = await load(path.join(renderer, "confirm.ts"));
const { closeQuestion, LISTED_MAX } = await load(path.join(src, "main", "closeGuard.ts"));
const exits = await load(path.join(src, "main", "sessionEnds.ts"));
const { joinSessions } = await load(path.join(here, "..", "..", "core", "src", "sessions.ts"));

const NOW = 1_800_000_000_000;
const S = "0f8fad5b-d9cb-469f-a165-70867728950e";
const hold = (over = {}) => ({
  session: S,
  pid: "4242",
  instance: "host#boot/4026531836",
  cwd: "/home/vscode/repos/jkb",
  startedAt: NOW - 60_000,
  startSource: "startup",
  seenAt: NOW - 12_000,
  endedAt: null,
  endReason: null,
  ...over,
});
const agent = (over = {}) => ({ agent_id: null, agent_type: null, role: "coordinator", role_from: "credential", assumed: false, grant: null, task: null, task_title: null, live: false, last_event_ms: null, ...over });

// ---- what the app records, and what the tab then shows -------------------------------------------

test("ending a session shows it Ended with Resume here at once, and the registry's word for it after", () => {
  // The registry still holds it live: the app's end has not been read back yet.
  const rows = joinSessions([hold()], []);
  assert.equal(rows[0].live, true);
  // Without the app's record it would be Live elsewhere, with no Resume: the operator's report.
  assert.equal(ws.areaOf(rows[0], undefined, NOW).kind, "elsewhere");
  const ended = end.withAppEnded(rows, new Map([[S, NOW]]));
  assert.equal(ended[0].live, false);
  assert.equal(ended[0].endedAt, NOW);
  assert.equal(ws.areaOf(ended[0], undefined, NOW).kind, "ended", "Ended, which offers Resume here");
  assert.equal(ws.inkOf(ended[0], undefined, NOW).kind, "ended", "and its chip says so");
  assert.equal(ended[0].endReason, exits.ENDED_HERE, "the reason main records");
  // Once the registry says the hold ended here, that is what shows, worded plainly.
  const reread = joinSessions([hold({ endedAt: NOW + 5, endReason: exits.ENDED_HERE })], []);
  assert.deepEqual(end.withAppEnded(reread, new Map([[S, NOW]])), reread);
  assert.equal(ws.endedWhy(reread[0].endReason), "you ended it here", "never \"its process is gone (a rebuild?)\"");
  // A Resume here that started a new process since: the session is live again.
  const resumed = joinSessions([hold({ endedAt: NOW + 5, endReason: exits.ENDED_HERE }), hold({ pid: "5151", startedAt: NOW + 60_000, seenAt: NOW + 60_000 })], []);
  assert.equal(end.withAppEnded(resumed, new Map([[S, NOW]]))[0].live, true);
  assert.equal(end.withAppEnded(rows, new Map())[0].live, true, "a session the app did not end is left as it is");
});

test("the holds recorded ended are the ones whose pid and pid namespace the terminal's end proved, never by start time", () => {
  const proof = { pid: "4242", pidns: "pid:[4026531836]" };
  const ours = hold({ instance: "jkb-dev#pid:[4026532556]/pid:[4026531836]" });
  // `claude --resume S` elsewhere, started later: another pid. Picked by start time it was marked gone.
  const resumedElsewhere = hold({ pid: "5151", startedAt: NOW, instance: ours.instance });
  const otherNamespace = hold({ instance: "jkb-dev#pid:[4026532556]/pid:[4026599999]" }); // same pid, another sandbox
  const hostSide = hold({ instance: "mac" });
  const otherSession = hold({ session: "1f8fad5b-d9cb-469f-a165-70867728950e", instance: ours.instance });
  const alreadyEnded = hold({ instance: ours.instance, endedAt: NOW });
  const all = [ours, resumedElsewhere, otherNamespace, hostSide, otherSession, alreadyEnded];
  assert.deepEqual(exits.ownedHolds(all, [{ session: S, proof }]), [ours]);
  assert.deepEqual(exits.ownedHolds(all, [{ session: S, proof: { pid: "4242", pidns: "" } }]), [], "no namespace proved: nothing is ended");
  assert.deepEqual(exits.endedOp(ours), { op: "session.ended", session: S, reason: "ended_here", pid: "4242", instance: ours.instance });
});

/** A stand-in for main's terminals, registry and dialogs, around the real `TerminalExits`. */
function exitPath({ sessions = [], ended = [], answer = true, holders = [] } = {}) {
  const log = [];
  const ops = [];
  const x = new exits.TerminalExits({
    sessions: (owner) => (log.push(`sessions ${owner ?? "all"}`), sessions),
    closeAll: async (owner) => (log.push(`closeAll ${owner ?? "all"}`), ended),
    closeOne: async (owner, id) => (log.push(`closeOne ${owner} ${id}`), ended.length > 0 ? { ok: true, value: ended[0] } : { ok: false, error: "no such terminal" }),
    ask: async (question) => (log.push(`ask ${question.message}`), answer),
    op: async (r) => {
      ops.push(r);
      return r.op === "session.list" ? { ok: true, value: { result: "claude_sessions", sessions: holders, next: null } } : { ok: true, value: { result: "session_end", outcome: "recorded" } };
    },
    log: () => undefined,
  });
  return { x, log, ops };
}
const wire = (h) => ({ session: h.session, pid: h.pid, instance: h.instance, cwd: h.cwd, started_at: h.startedAt, start_source: h.startSource, seen_at: h.seenAt, ended_at: h.endedAt, end_reason: h.endReason });
const claudeSpec = { target: "container", cwd: "/w", argv: ["claude"], title: "Fix argv root", sessionUuid: S };
const ns = "pid:[4026531836]";
const endedClaude = { owner: 3, spec: claudeSpec, end: { target: "container", confirmed: true, detail: "ended" }, proof: { pid: "4242", pidns: ns } };

test("which exits ask: a window's close and a quit, never a close the renderer asked about, a crash or a navigation", () => {
  assert.deepEqual(
    ["close", "window", "quit", "gone", "navigate", "crash", "shutdown"].filter(exits.exitAsks),
    ["window", "quit"],
  );
});

test("closing a window with a Claude session asks once; kept, nothing ends; ended, the session is recorded ended here", async () => {
  const instance = `jkb-dev#b/${ns}`;
  const kept = exitPath({ sessions: [claudeSpec], ended: [endedClaude], answer: false });
  assert.deepEqual(await kept.x.exit({ owner: 3 }, "window"), { kind: "kept" });
  assert.deepEqual(kept.log, ["sessions 3", "ask 1 Claude session is running in this app."], "asked, and nothing closed");
  assert.deepEqual(kept.ops, []);

  const done = exitPath({ sessions: [claudeSpec], ended: [endedClaude], holders: [wire(hold({ instance })), wire(hold({ pid: "5151", instance }))] });
  const result = await done.x.exit({ owner: 3 }, "window");
  assert.equal(result.kind, "ended");
  assert.equal(result.recorded, 1);
  assert.deepEqual(done.log, ["sessions 3", "ask 1 Claude session is running in this app.", "closeAll 3"]);
  assert.deepEqual(done.ops.slice(1), [{ op: "session.ended", session: S, reason: "ended_here", pid: "4242", instance }], "exactly the terminal's hold");
});

test("a crash, a navigation and a closed window end and record without asking; an unconfirmed end records nothing", async () => {
  const instance = `jkb-dev#b/${ns}`;
  for (const kind of ["crash", "navigate", "gone", "shutdown"]) {
    const p = exitPath({ sessions: [claudeSpec], ended: [endedClaude], holders: [wire(hold({ instance }))] });
    const r = await p.x.exit({ owner: 3 }, kind);
    assert.equal(r.recorded, 1, kind);
    assert.ok(!p.log.some((l) => l.startsWith("ask")), `${kind} cannot ask`);
  }
  const unconfirmed = { ...endedClaude, end: { ...endedClaude.end, confirmed: false }, proof: undefined };
  const p = exitPath({ ended: [unconfirmed], holders: [wire(hold({ instance }))] });
  assert.equal((await p.x.exit({ owner: 3, id: 7 }, "close")).recorded, 0);
  assert.deepEqual(p.ops, [], "the registry is not even read");
  assert.deepEqual(p.log, ["closeOne 3 7"], "the renderer's close asked already: one terminal, no question");
});

test("every way the app's terminals die goes through the one exit path", () => {
  const index = fs.readFileSync(path.join(src, "main", "index.ts"), "utf8");
  const mainDir = path.join(src, "main");
  const callers = fs
    .readdirSync(mainDir)
    .flatMap((f) => [...fs.readFileSync(path.join(mainDir, f), "utf8").matchAll(/terminals\.closeAll\(/g)].map(() => f));
  assert.deepEqual(callers, ["index.ts"], "one call of terminals.closeAll…");
  assert.match(index, /closeAll: \(owner\) => terminals\.closeAll\(owner\),/, "…handed to TerminalExits, its one caller");
  assert.doesNotMatch(index, /terminals\.close\(/, "the renderer's close goes through the exit path too");
  for (const kind of ["window", "gone", "navigate", "crash", "quit", "shutdown", "close"]) {
    assert.match(index, new RegExp(`terminalExits\\.exit\\([^)]*\\}, "${kind}"\\)`), `${kind} goes through terminalExits.exit`);
  }
  assert.match(index, /defaultId: question\.keep,\s*cancelId: question\.keep,/, "the default and Escape keep them");
});

test("a packaged app has no Reload or Force Reload; a dev build keeps them", () => {
  const roles = (packaged) => exits.viewMenu(packaged).submenu.map((i) => i.role).filter(Boolean);
  assert.ok(!roles(true).includes("reload") && !roles(true).includes("forceReload"));
  assert.ok(roles(false).includes("reload") && roles(false).includes("forceReload"));
  const index = fs.readFileSync(path.join(src, "main", "index.ts"), "utf8");
  assert.match(index, /viewMenu\(app\.isPackaged\)/);
  assert.doesNotMatch(index, /role: "viewMenu"/, "not Electron's default View menu, which has Reload");
});

test("the Sessions tab ends a session only from its confirm, and shows it ended at once", () => {
  const tab = fs.readFileSync(path.join(renderer, "tabs", "SessionsTab.tsx"), "utf8");
  assert.match(tab, /onEnd: \(\) => askEnd\(row, owner\.key\)/, "the menu item asks first");
  assert.doesNotMatch(tab, /window\.confirm\(`End/, "not the browser's confirm, whose default is OK");
  assert.match(tab, /<ConfirmEnd[\s\S]*?onEnd=\{\(\) => \{[\s\S]*?void endSession\(session, key\);/, "only the confirm's end button ends it");
  assert.match(tab, /setAppEnded\(\(was\) => new Map\(was\)\.set\(session, Date\.now\(\)\)\)/, "ended at once");
  assert.doesNotMatch(tab, /session\.gone|session\.ended/, "the renderer records nothing itself: main's exit path does");
  assert.match(tab, /withAppEnded\(\s*joinSessions\(/, "the rows the strip and the area read are the app's word too");
});

// ---- the confirm ----------------------------------------------------------------------------------

test("the confirm's default keeps the session, and Escape keeps it", () => {
  assert.equal(confirmKey("Escape"), "keep");
  assert.equal(confirmKey("Esc"), "keep");
  assert.equal(confirmKey("Enter"), undefined, "Enter presses the focused button, which starts on Keep");
  assert.equal(confirmKey("e"), undefined);
  const c = end.endConfirm("Fix argv root", "It is idle.");
  assert.equal(c.keep, "Keep it running");
  assert.equal(c.title, "End Fix argv root? It is idle.");
  const confirm = fs.readFileSync(path.join(renderer, "ConfirmEnd.tsx"), "utf8");
  assert.match(confirm, /keep\.current\?\.focus\(\)/, "Keep takes the focus when the confirm opens");
  assert.match(confirm, /if \(confirmKey\(e\.key\) !== "keep"\) return;[\s\S]*?onKeep\(\);/, "and every key goes through the rule");
});

test("the confirm says what the session is doing: working, waiting on you, or idle", () => {
  const live = { seenAt: NOW - 12_000, needsInput: false };
  assert.equal(
    end.activityWords(live, { agents: [agent({ last_event_ms: NOW - 12_000 }), agent({ agent_id: "a1", live: true }), agent({ agent_id: "a2", last_event_ms: NOW - 30_000 })] }, NOW),
    "It is working: last tool call 12s ago, 2 subagents running.",
  );
  assert.equal(end.activityWords(live, undefined, NOW), "It is working: last tool call 12s ago.");
  // A subagent that finished 5s ago recorded a step just now, but it is not running.
  assert.equal(
    end.activityWords(live, { agents: [agent({ last_event_ms: NOW - 12_000 }), agent({ agent_id: "done", last_event_ms: NOW - 5_000, ended_ms: NOW - 5_000 })] }, NOW),
    "It is working: last tool call 12s ago.",
  );
  assert.equal(end.activityWords({ seenAt: NOW - 3 * 3_600_000, needsInput: false }, { agents: [agent()] }, NOW), "It is idle: last seen 3h ago.");
  assert.equal(end.activityWords({ seenAt: null, needsInput: false }, undefined, NOW), "It is idle.");
  assert.equal(end.activityWords({ ...live, needsInput: true }, undefined, NOW), "It is waiting for your input.");
});

// ---- closing the window, quitting -----------------------------------------------------------------

test("closing the window or quitting with Claude sessions running asks once, listing them; with none, nothing", () => {
  assert.equal(closeQuestion([], "quit"), undefined, "no sessions: no question");
  const one = closeQuestion([{ title: "Fix argv root" }], "window");
  assert.equal(one.message, "1 Claude session is running in this app.");
  assert.match(one.detail, /• Fix argv root/);
  assert.match(one.detail, /Closing this window ends it/);
  assert.equal(one.buttons[one.keep], "Keep It Running", "the default, and Escape, keep it");
  assert.equal(one.buttons[one.end], "End It and Close");
  const many = closeQuestion(Array.from({ length: LISTED_MAX + 2 }, (_, i) => ({ title: `s${i}` })), "quit");
  assert.equal(many.message, `${LISTED_MAX + 2} Claude sessions are running in this app.`);
  assert.match(many.detail, /… and 2 more/);
  assert.equal(many.buttons[many.end], "End Them and Quit");
});
