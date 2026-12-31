//! The app-wide *Back* and the Requests panel's order, without a window (the shell design, "Back is
//! one button for the whole app, in the top bar"; the Sessions tab design, "The Requests panel shows
//! what is open, and only the last five finished"): what a jump records, what Back restores and
//! skips, the 50-place cap, and which requests are shown before *Show N more*. Then source checks
//! that every jump goes through navigation.ts and that no tab draws a Back of its own.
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
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-navigation-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const renderer = path.join(here, "..", "src", "renderer", "src");
const nav = await load(path.join(renderer, "navigation.ts"));
const shown = await load(path.join(renderer, "executions", "shown.ts"));
const queue = await load(path.join(renderer, "executions", "queue.ts"));
const read = (...p) => fs.readFileSync(path.join(renderer, ...p), "utf8");

// ---- Back ---------------------------------------------------------------------------------------

const session = (id, label = `Session ${id}`) => ({ tab: "sessions", session: id, label });
const design = (uid, span) => ({ tab: "design", design: uid, label: `Design ${uid}`, ...(span === undefined ? {} : { span }) });

test("a jump that leaves the tab records where the operator was; a move within the tab records nothing", () => {
  const h = new nav.BackHistory();
  h.report(session("s1", "Fix argv root"));
  h.jump("sessions", "sessions");
  assert.equal(h.size, 0, "within the Sessions tab: nothing");
  assert.equal(h.target(), undefined);
  assert.equal(h.snapshot(), "", "nothing to go back to: the button is disabled");
  h.jump("sessions", "design");
  assert.equal(h.size, 1);
  assert.deepEqual(h.target(), session("s1", "Fix argv root"));
  assert.equal(h.snapshot(), "Back to Fix argv root (⌘[)", "the tooltip names the place");
});

test("a jump that opens a session's sub-tab is recorded even within the Sessions tab, and Back restores the sub-tab", () => {
  const h = new nav.BackHistory();
  const terminal = { ...session("s1"), sub: "terminal" };
  h.report(terminal);
  // The rail opens a task in the Work sub-tab: a jump within the tab, recorded.
  h.jump("sessions", "sessions", true);
  assert.equal(h.size, 1);
  h.report({ ...session("s1"), sub: "work", task: "task:a" });
  assert.deepEqual(h.back(), terminal, "Back returns to the Terminal sub-tab");
  assert.equal(nav.samePlace({ ...session("s1"), sub: "work" }, { ...session("s1"), sub: "history" }), false, "the sub-tab is part of the place");
  assert.deepEqual(nav.recordJump([], terminal, "sessions", 50, true), [terminal]);
  assert.deepEqual(nav.recordJump([], terminal, "sessions"), [], "a plain move within the tab still records nothing");
});

test("Back returns to the last place and drops it; a second Back goes one further", () => {
  const h = new nav.BackHistory();
  h.report(session("s1"));
  h.jump("sessions", "design");
  h.report(design("d1", "span:x"));
  h.jump("design", "sessions");
  assert.deepEqual(h.back(), design("d1", "span:x"), "the design and its passage");
  assert.deepEqual(h.back(), session("s1"));
  assert.equal(h.back(), undefined, "nothing left");
  assert.equal(h.size, 0);
});

test("what a jump records is the tab's selection at the moment it left, and a tab that never said is just the tab", () => {
  const h = new nav.BackHistory();
  h.report(session("s1"));
  h.report(session("s2"));
  h.jump("sessions", "design");
  assert.deepEqual(h.target(), session("s2"), "the latest selection");
  h.jump("shells", "sessions");
  assert.deepEqual(h.target(), { tab: "shells" });
  assert.equal(nav.backTitle(h.target()), "Back to Shells (⌘[)", "named by the tab");
});

test("Setup's place is its section: a jump away records it, Back names and restores it, and a section switch records nothing", () => {
  const h = new nav.BackHistory();
  h.report({ tab: "setup", section: "workflows" });
  h.report({ tab: "setup", section: "container" });
  h.jump("setup", "setup");
  assert.equal(h.size, 0, "a switch between Setup's sections is a move within the tab");
  h.jump("setup", "sessions");
  assert.deepEqual(h.target(), { tab: "setup", section: "container" }, "the section it left");
  assert.equal(nav.backTitle(h.target()), "Back to Setup · Container (⌘[)", "named by the tab and its section");
  assert.equal(nav.samePlace({ tab: "setup", section: "workflows" }, { tab: "setup", section: "container" }), false, "the section is part of the place");
  assert.deepEqual(h.back(), { tab: "setup", section: "container" });
});

test("the same place twice in a row is kept once", () => {
  const h = new nav.BackHistory();
  h.report(session("s1"));
  h.jump("sessions", "design");
  h.jump("sessions", "design");
  assert.equal(h.size, 1);
});

test("at most 50 places are kept, the oldest going first", () => {
  assert.equal(nav.BACK_MAX, 50);
  const h = new nav.BackHistory();
  for (let i = 0; i < 60; i++) {
    h.report(session(`s${i}`));
    h.jump("sessions", "design");
    h.report(design(`d${i}`));
    h.jump("design", "sessions");
  }
  assert.equal(h.size, 50);
  let last;
  for (let p = h.back(); p !== undefined; p = h.back()) last = p;
  assert.deepEqual(last, session("s35"), "120 recorded, the newest 50 kept: s35's is the oldest left");
});

test("a place that no longer exists is skipped, and dropped with the one Back passes", () => {
  const h = new nav.BackHistory();
  const live = new Set(["s1", "s2"]);
  const exists = (p) => p.session === undefined || live.has(p.session);
  h.report(session("s1"), exists);
  h.jump("sessions", "design");
  h.report(design("d1"));
  h.jump("design", "sessions");
  h.report(session("s2"), exists);
  h.jump("sessions", "design");
  live.delete("s2");
  h.report(design("d2"));
  assert.deepEqual(h.target(), design("d1"), "s2 closed since: the tooltip names the place Back really goes to");
  assert.deepEqual(h.back(), design("d1"));
  assert.equal(h.size, 1, "s2's record went with it");
  live.delete("s1");
  assert.equal(h.target(), undefined, "every place left is gone: disabled");
  assert.equal(h.back(), undefined);
  assert.equal(h.size, 0);
});

test("the pure rules: recordJump returns the history itself when nothing is recorded; backTarget skips", () => {
  const stack = [session("a")];
  assert.equal(nav.recordJump(stack, design("d"), "design"), stack);
  assert.deepEqual(nav.recordJump(stack, design("d"), "sessions"), [session("a"), design("d")]);
  assert.deepEqual(nav.recordJump([], design("d"), "sessions", 1), [design("d")]);
  const r = nav.backTarget([session("a"), session("gone"), design("d")], (p) => p.session !== "gone" && p.tab !== "design");
  assert.deepEqual(r, { place: session("a"), rest: [] });
  assert.equal(nav.samePlace(session("a", "one name"), session("a", "another")), true, "the label is not the place");
  assert.equal(nav.samePlace(design("d", "x"), design("d", "y")), false);
});

test("the button's state changes are announced, so it re-renders when Back changes", () => {
  const h = new nav.BackHistory();
  let heard = 0;
  const off = h.subscribe(() => heard++);
  h.report(session("s1"));
  h.jump("sessions", "design");
  h.back();
  assert.ok(heard >= 3);
  off();
  h.jump("sessions", "design");
  assert.equal(heard >= 3 && heard < 5, true, "unsubscribed");
});

test("⌘[ is Back; Ctrl+[ is not (it is Escape in a terminal), nor ⌘[ with another modifier", () => {
  const key = (over) => ({ key: "[", metaKey: false, ctrlKey: false, altKey: false, shiftKey: false, ...over });
  assert.equal(nav.isBackKey(key({ metaKey: true })), true);
  assert.equal(nav.isBackKey(key({ ctrlKey: true })), false);
  assert.equal(nav.isBackKey(key({ metaKey: true, shiftKey: true })), false);
  assert.equal(nav.isBackKey(key({ metaKey: true, key: "]" })), false);
});

// ---- source checks ------------------------------------------------------------------------------

const sources = (dir) =>
  fs.readdirSync(dir, { recursive: true }).filter((f) => /\.tsx?$/.test(f)).map((f) => ({ file: f, text: fs.readFileSync(path.join(dir, f), "utf8") }));

test("no tab draws a Back of its own: the top bar's is the only one", () => {
  for (const { file, text } of sources(renderer)) {
    assert.doesNotMatch(text, /←\s*Back to/, `${file} draws a per-tab Back link`);
    assert.doesNotMatch(text, /\bbackTo\b|setBackTo/, `${file} keeps a per-tab Back state`);
  }
  assert.doesNotMatch(read("styles", "design.css"), /design-back/, "its style went with it");
  const app = read("App.tsx");
  // The find bar, drawn only while it is open, is the one thing between them (find/FindBar.tsx).
  assert.match(app, /<BackButton history=\{history\} onBack=\{back\} \/>\s*(?:<PageFindBar \/>\s*)?<DaemonStatus \/>/, "Back sits beside jkb · schema N");
  assert.match(app, /disabled=\{title === ""\}/, "disabled with nothing to go back to");
});

test("every jump goes through the one rule: the shell's openers and the terminal's pane both call `jump`", () => {
  const app = read("App.tsx");
  assert.match(app, /goTo: jump,/);
  for (const [opener, tab] of [["openDesign", "design"], ["openTimeline", "sessions"], ["openSession", "sessions"], ["openSetup", "setup"]]) {
    assert.match(app, new RegExp(`${opener}: \\([^)]*\\) => \\{[^}]*\\n\\s*jump\\("${tab}"(, [^)]*)?\\);`), `${opener} is a jump`);
  }
  // A link into a session's sub-tab is recorded even from inside the Sessions tab.
  assert.match(app, /askTimeline\(scope, id\);\s*jump\("sessions", true\);/);
  assert.match(app, /askSession\(session, at\);\s*const within = opensSubTab\(at\);\s*jump\("sessions", within\);/);
  // A named sub-tab, or a request's own tab (*Review & run*, *Output*); a session alone is not.
  assert.equal(nav.opensSubTab({ sub: "work" }), true);
  assert.equal(nav.opensSubTab({ request: { kind: "review", id: "exec-1" } }), true);
  assert.equal(nav.opensSubTab({ task: "t" }), false);
  assert.equal(nav.opensSubTab(undefined), false);
  assert.match(app, /const showTerminal = useCallback\(\(placement: Placement\) => jump\(placement === "pane" \? "sessions" : "shells"\), \[jump\]\);/, "a launch, Discuss, Play or resume that brings the Sessions tab forward is a jump, and so is a shell opened from elsewhere");
  assert.match(app, /history\.jump\(activeNow\.current, tab, within\);/, "`jump` records through BackHistory");
  // Outside the shell, no file moves between tabs except through useNavigation.
  for (const { file, text } of sources(renderer)) {
    if (file === "App.tsx" || file === "navigation.ts") continue;
    assert.doesNotMatch(text, /\bsetActive\(|saveLastTab\(|BackHistory/, `${file} switches tabs around navigation.ts`);
  }
  // Each tab that has a selection says where it is, which is what a jump away from it records.
  assert.match(read("tabs", "DesignTab.tsx"), /\bhere\(/);
  assert.match(read("tabs", "SessionsTab.tsx"), /\bhere\(/);
  assert.match(read("tabs", "SetupTab.tsx"), /\bhere\(\{ tab: "setup", section \}\)/, "Setup says its section");
  // A jump into Setup lands in its section, and so does Back to a Setup place.
  assert.match(app, /askSetup\(section\);\s*jump\("setup"\);/);
  assert.match(app, /if \(place\.tab === "setup" && place\.section !== undefined\) askSetup\(place\.section\);/);
  assert.match(read("tabs", "SetupTab.tsx"), /if \(setupRequest !== undefined\) setSection\(setupRequest\.section\);/);
});

// ---- the Requests panel -------------------------------------------------------------------------

let n = 0;
const req = (state, over = {}) => ({ id: `exec-${++n}`, state, session: "s", argv: ["x"], ...over });
const failed = (over = {}) => req("finished", { outcome: "exited", exit_status: 1, ...over });
const ok = (over = {}) => req("finished", { outcome: "exited", exit_status: 0, ...over });

test("open first, then every unseen failure, then the five most recent other finished", () => {
  n = 0;
  const pending = [req("pending"), req("pending")];
  const running = [req("running")];
  // Newest first, as the session's history is read: 12 finished, 3 of them unseen failures.
  const old = Array.from({ length: 12 }, (_, i) => (i % 4 === 0 ? failed({ unseen: true }) : ok())).reverse();
  const s = shown.requestsShown({ open: [...running, ...pending], finished: old, unseen: (v) => v.unseen === true, limit: shown.FINISHED_SHOWN });
  assert.deepEqual(s.waiting.map((v) => v.id), pending.map((v) => v.id), "every pending request");
  assert.deepEqual(s.running.map((v) => v.id), running.map((v) => v.id), "every running one");
  assert.deepEqual(s.unseen.map((v) => v.id), ["exec-12", "exec-8", "exec-4"], "every unseen failure, however old, newest first");
  assert.deepEqual(s.recent.map((v) => v.id), ["exec-15", "exec-14", "exec-13", "exec-11", "exec-10"], "the five most recent others");
  assert.equal(s.more, 4, "Show 4 more: what is left, under twenty");
});

test("a pending landing is a landing, never a request waiting on the operator, and the counts leave it out", () => {
  n = 0;
  const run = req("pending");
  const landing = req("pending", { kind: "land", land: { repo: "jkb", branch: "b", onto: "staging" } });
  const other = req("pending", { session: "t" });
  const running = req("running", { kind: "land", land: { repo: "jkb", branch: "c", onto: "staging" } });
  const s = shown.requestsShown({ open: [run, landing, running], finished: [], unseen: () => false, limit: 5 });
  assert.deepEqual(s.waiting.map((v) => v.id), [run.id], "only the run request waits on the operator");
  assert.deepEqual(s.landings.map((v) => v.id), [landing.id], "the pending landing is its own row");
  assert.deepEqual(s.running.map((v) => v.id), [running.id], "a running landing is a running row");
  const counts = shown.pendingBySession([run, landing, other, running]);
  assert.deepEqual([...counts], [["s", 1], ["t", 1]], "the needs-input count leaves the landing out");
  assert.deepEqual([...shown.pendingBySession([landing])], [], "a session with only a landing needs nothing");
});

test("a landing's Stop is the decline, with its required note, through the window's one click gate", () => {
  const pane = read("executions", "RequestsPane.tsx");
  const row = /function LandingRow\([\s\S]*?\n}\n/.exec(pane)?.[0];
  assert.ok(row !== undefined, "LandingRow is drawn");
  assert.match(row, /const d = declineOp\(request\.id, note\);\s*if \(!d\.ok\) \{\s*setSaid\(d\.error\);\s*return;\s*\}\s*if \(!GATE\.take\(request\.id\)\) return;/, "an empty note is refused before anything is sent");
  assert.match(row, /await op\(d\.request\)/, "the decline declineOp built is what is sent");
  assert.doesNotMatch(row, /window\.jkb\.exec\.run|onReview|Review &amp; run/, "never Run, never the review");
  assert.match(pane, /\{rail\.landings\.map\(\(v\) => \(\s*<LandingRow key=\{v\.id\} request=\{v\} onOpen=\{\(\) => onOutput\(v\.id\)\} \/>/, "opening a landing shows its output");
  assert.match(pane, /const elsewhere = \(requests\.open \?\? \[\]\)\.filter\(\(v\) => waitsOnOperator\(v\)/, "other sessions' landings are not waiting on you either");
});

test("Show N more adds twenty at a time, and says twenty while more are unread", () => {
  n = 0;
  const many = Array.from({ length: 60 }, () => ok()).reverse();
  const at = (limit, unread = false) => shown.requestsShown({ open: [], finished: many, unseen: () => false, limit, unread });
  assert.equal(at(5).recent.length, 5);
  assert.equal(at(5).more, 20);
  assert.equal(shown.showMore(5), 25);
  assert.equal(at(25).recent.length, 25);
  assert.equal(at(45).more, 15, "fifteen left");
  assert.equal(at(60).more, 0, "none left");
  assert.equal(at(60, true).more, 20, "more in the session than were read");
});

test("an unseen failure the session's read stopped short of is still shown, once", () => {
  n = 0;
  const known = failed({ unseen: true });
  const recent = [ok(), ok()].reverse();
  const s = shown.requestsShown({ open: [], finished: recent, known: [known, ...recent], unseen: (v) => v.unseen === true, limit: 5 });
  assert.deepEqual(s.unseen.map((v) => v.id), [known.id]);
  const again = shown.requestsShown({ open: [], finished: [...recent, known], known: [known], unseen: (v) => v.unseen === true, limit: 5 });
  assert.deepEqual(again.unseen.map((v) => v.id), [known.id], "read and known: shown once");
  assert.deepEqual(again.recent.map((v) => v.id), recent.map((v) => v.id), "never also among the others");
});

test("rows still open in the history read are not drawn twice", () => {
  n = 0;
  const running = req("running");
  const s = shown.requestsShown({ open: [running], finished: [running, ok()], unseen: () => false, limit: 5 });
  assert.equal(s.running.length, 1);
  assert.deepEqual(s.recent.map((v) => v.state), ["finished"]);
});

test("the session's read pages until it holds a step beyond the limit, then says more are unread", async () => {
  n = 0;
  const rows = Array.from({ length: 250 }, () => ok()).reverse();
  const sent = [];
  const op = async (r) => {
    sent.push(r);
    const from = r.after ?? 0;
    const page = rows.slice(from, from + 100);
    return { ok: true, value: { result: "exec_requests", requests: page.map((v) => ({ topic: "t", target: "host", dir: "/", dir_side: "host", role: "r", timeout_ms: 1, ...v })), ...(from + 100 < rows.length ? { next: from + 100 } : {}) } };
  };
  const got = await queue.listAll(op, undefined, { session: "s", newest: true, enough: (r) => shown.enoughFinished(r, 85, () => false) });
  assert.equal(sent.length, 2, "105 needed: two pages");
  assert.equal(sent[0].session, "s", "one session's requests");
  assert.equal(got.value.unread, true);
  assert.equal(got.value.cut, false);
  sent.length = 0;
  const all = await queue.listAll(op, undefined, { session: "s", newest: true, enough: (r) => shown.enoughFinished(r, 1000, () => false) });
  assert.equal(sent.length, 3);
  assert.equal(all.value.unread, false, "read to the end");
});

test("the rail draws what needs you first, then its running and recent runs, each opening its output", () => {
  // Operator 2026-12-17: a running container request (exec-407) was nowhere in the panel, and a run
  // whose tab was closed could not be reopened. The rail keeps what needs you first and uncounted
  // below it every running request and the recent finished ones, with Show N more.
  const pane = read("executions", "RequestsPane.tsx");
  assert.match(pane, /\{rail\.requests\.map[\s\S]*\{rail\.tasks\.map[\s\S]*\{rail\.failures\.map[\s\S]*\{rail\.running\.map[\s\S]*\{historyEntries\(rail\.recent\)\.map/);
  assert.match(pane, /rail\.running\.map\(\(v\) => \(\s*<RunRow key=\{v\.id\} request=\{v\} onOpen=\{\(\) => onOutput\(v\.id\)\} \/>/, "a running row opens its output");
  assert.match(pane, /Show \{rail\.more\} more/);
  const work = read("sessions", "work.ts");
  assert.match(work, /requestsShown\(\{\s*open: input\.open\.filter\(mine\),\s*finished: \(input\.finished \?\? \[\]\)\.filter\(mine\)/, "the rail's rows are `requestsShown`'s, from the session's own history");
});
