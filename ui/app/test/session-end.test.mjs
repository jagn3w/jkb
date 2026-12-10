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

test("ending a session shows it Ended with Resume here at once, before the registry is read again", () => {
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
  assert.equal(ws.endedWhy(ended[0].endReason), "ended here");
  // Once the registry says the hold ended, that is what shows; the app's record changes nothing.
  const reread = joinSessions([hold({ endedAt: NOW + 5, endReason: "gone" })], []);
  assert.deepEqual(end.withAppEnded(reread, new Map([[S, NOW]])), reread);
  // A Resume here that started a new process since: the session is live again.
  const resumed = joinSessions([hold({ endedAt: NOW + 5, endReason: "gone" }), hold({ pid: "5151", startedAt: NOW + 60_000, seenAt: NOW + 60_000 })], []);
  assert.equal(end.withAppEnded(resumed, new Map([[S, NOW]]))[0].live, true);
  assert.equal(end.withAppEnded(rows, new Map())[0].live, true, "a session the app did not end is left as it is");
});

test("the end is recorded for the holds the app's terminal ran, and never another process's", async () => {
  const startedAt = NOW - 60_000;
  const ours = hold({ startedAt: startedAt + 800 });
  const older = hold({ pid: "1", startedAt: startedAt - 3_600_000 }); // a VS Code window on the same session
  const noStart = hold({ pid: "2", startedAt: null });
  const pidless = hold({ pid: "", startedAt: startedAt + 10 });
  const other = hold({ session: "1f8fad5b-d9cb-469f-a165-70867728950e", startedAt: startedAt + 10 });
  const gone = hold({ pid: "3", startedAt: startedAt + 10, endedAt: NOW });
  assert.deepEqual(end.appHolds([ours, older, noStart, pidless, other, gone], S, startedAt), [ours]);
  assert.deepEqual(end.appHolds([hold({ startedAt: startedAt - end.START_SLACK_MS })], S, startedAt).length, 1, "within the slack is ours");

  const sent = [];
  const op = async (r) => (sent.push(r), { ok: true, value: { result: "session_gone", ended: true } });
  assert.deepEqual(await end.recordEnd(op, [ours]), { ok: true, value: 1 });
  assert.deepEqual(sent, [{ op: "session.gone", session: S, pid: "4242", instance: "host#boot/4026531836" }]);
  const refused = await end.recordEnd(async () => ({ ok: false, error: { code: "forbidden", message: "no" } }), [ours]);
  assert.equal(refused.ok, false, "a refusal is said, never taken as recorded");
  const odd = await end.recordEnd(async () => ({ ok: true, value: { result: "ok" } }), [ours]);
  assert.equal(odd.ok, false);
});

test("the Sessions tab ends a session only from its confirm, records it, and shows it ended at once", () => {
  const tab = fs.readFileSync(path.join(renderer, "tabs", "SessionsTab.tsx"), "utf8");
  assert.match(tab, /onEnd: \(\) => askEnd\(row, owner\.key\)/, "the menu item asks first");
  assert.doesNotMatch(tab, /window\.confirm\(`End/, "not the browser's confirm, whose default is OK");
  assert.match(tab, /<ConfirmEnd[\s\S]*?onEnd=\{\(\) => \{[\s\S]*?void endSession\(session, key\);/, "only the confirm's end button ends it");
  assert.match(tab, /setAppEnded\(\(was\) => new Map\(was\)\.set\(session, Date\.now\(\)\)\)/, "ended at once");
  assert.match(tab, /recordEnd\(op, appHolds\(fresh\.value\.holders, session, startedAt\)\)/, "and recorded in the registry");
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
  // Main asks once: a quit's answer stands for every window, and a window asks only for its own.
  const index = fs.readFileSync(path.join(src, "main", "index.ts"), "utf8");
  assert.match(index, /app\.on\("before-quit", \(event\) => \{\s*if \(quitAsked\) return;\s*const question = closeQuestion\(terminals\.sessions\(\), "quit"\);/);
  assert.match(index, /win\.on\("close", \(event\) => \{\s*if \(quitAsked \|\| closeAsked\) return;\s*const question = closeQuestion\(terminals\.sessions\(id\), "window"\);/);
  assert.match(index, /defaultId: question\.keep,\s*cancelId: question\.keep,/, "the default and Escape keep them");
});
