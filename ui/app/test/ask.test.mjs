//! *Ask a session…* (the Code tab design, "Ask a session about a selection") without a window: the
//! message (reference, selected text, question), who can be asked and what the app says once it is
//! typed in, how it is typed into a running session as one prompt, and the new session's script, run
//! for real against a stand-in `claude`.
//
// The renderer modules are bundled with esbuild and rendered with react-dom/server, as in
// shell.test.mjs: no Electron, no DOM.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-ask-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry, contents) {
  const outfile = path.join(work, `${path.basename(entry)}-${Math.random().toString(36).slice(2)}.cjs`);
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

const src = path.join(here, "..", "src");
const renderer = path.join(src, "renderer", "src");
const a = await load(path.join(renderer, "ask", "ask.ts"));
const { parseSpec } = await load(path.join(src, "shared", "terminal.ts"));

const UUID = "0f8fad5b-d9cb-469f-a165-70867728950e";
const HEAD = "a".repeat(40);
const BASE = "d".repeat(40);
const code = (over = {}) => ({ kind: "code", dir: "/home/vscode/repos/jkb", path: "src/a.rs", fromLine: 4, toLine: 9, side: "now", commit: HEAD, ...over });
const design = { kind: "design", uid: "design:d", title: "The Code tab", version: "3.AQ" };

test("the reference names the file, its lines and the commit, or the design and its version", () => {
  assert.equal(a.referenceWords(code()), `In src/a.rs, lines 4–9 as the file is now in the checkout /home/vscode/repos/jkb, at commit ${HEAD}`);
  assert.equal(a.referenceWords(code({ toLine: 4 })), `In src/a.rs, line 4 as the file is now in the checkout /home/vscode/repos/jkb, at commit ${HEAD}`);
  assert.equal(a.referenceWords(code({ side: "base", commit: BASE })), `In src/a.rs, lines 4–9 at commit ${BASE} (the diff's base), in the checkout /home/vscode/repos/jkb`);
  assert.equal(a.referenceWords(code({ commit: undefined })), "In src/a.rs, lines 4–9 as the file is now, in /home/vscode/repos/jkb");
  assert.equal(a.referenceWords(design), 'In the design "The Code tab" (design:d), at version 3.AQ, this passage');
  assert.equal(a.referenceName(code()), "src/a.rs:4-9");
  assert.equal(a.referenceName(code({ toLine: 4 })), "src/a.rs:4");
  assert.equal(a.referenceName(design), "The Code tab");
});

test("the message is the reference, then the selected text fenced, then the question", () => {
  const built = a.askMessage(code(), "fn main() {}\n", "  Why is this empty?  ");
  assert.deepEqual(built, {
    ok: true,
    message: `${a.referenceWords(code())}:\n\n\`\`\`\nfn main() {}\n\`\`\`\n\nWhy is this empty?`,
  });
  // A selection holding a fence never closes the message's.
  const fenced = a.askMessage(design, "a ```` b", "q");
  assert.ok(fenced.ok);
  assert.match(fenced.message, /\n`````\na ```` b\n`````\n/);
});

test("nothing is asked without a selection or a question, nor past the limit", () => {
  assert.deepEqual(a.askMessage(code(), " \n", "q"), { ok: false, why: "Nothing is selected." });
  assert.deepEqual(a.askMessage(code(), "x", " \n "), { ok: false, why: "Write the question first." });
  const long = a.askMessage(code(), "x".repeat(a.ASK_MAX_CHARS), "q");
  assert.equal(long.ok, false);
  assert.match(long.why, /too long to ask about.*select less/);
});

test("the selected text cannot type keys: escapes and other controls go, line ends become newlines", () => {
  // An escape could end the paste early and type what follows as keys (a slash command, an Enter).
  const nasty = "a\x1b[201~\r/clear\r\nb\tc\x07\x9b";
  assert.equal(a.cleanText(nasty), "a[201~\n/clear\nb\tc");
  const built = a.askMessage(code(), nasty, "q\x1b");
  assert.ok(built.ok);
  assert.doesNotMatch(built.message, /[\x00-\x08\x0b-\x1f\x7f-\x9f]/);
});

test("a selection's lines: a drag down to the start of the next line does not take that line", () => {
  // Lines start at 0, 4 and 8 ("abc\ndef\nghi").
  const doc = {
    lineAt(pos) {
      const starts = [0, 4, 8];
      let n = 0;
      while (n + 1 < starts.length && starts[n + 1] <= pos) n += 1;
      return { number: n + 1, from: starts[n] };
    },
  };
  assert.deepEqual(a.selectedLines(doc, 1, 2), { fromLine: 1, toLine: 1 });
  assert.deepEqual(a.selectedLines(doc, 0, 4), { fromLine: 1, toLine: 1 }, "line 1 whole, ending at line 2's start");
  assert.deepEqual(a.selectedLines(doc, 0, 5), { fromLine: 1, toLine: 2 });
  assert.deepEqual(a.selectedLines(doc, 9, 2), { fromLine: 1, toLine: 3 }, "a backwards selection");
});

const entry = (over = {}) => ({
  key: 1,
  placement: "pane",
  status: { kind: "running" },
  spec: { target: "container", cwd: "/home/vscode/repos/jkb", argv: [], title: "Discuss · The Code tab", sessionUuid: UUID },
  ...over,
});

test("the sessions offered are the running Claude sessions of the Sessions pane", () => {
  const other = "1f8fad5b-d9cb-469f-a165-70867728950e";
  const entries = [
    entry(),
    entry({ key: 2, spec: { ...entry().spec, sessionUuid: other, title: "Play · Build" } }),
    entry({ key: 4, status: { kind: "starting" }, spec: { ...entry().spec, sessionUuid: "3f8fad5b-d9cb-469f-a165-70867728950e" } }),
    entry({ key: 5, status: { kind: "exited", exitCode: 0 } }),
    entry({ key: 6, placement: "shells", spec: { ...entry().spec, sessionUuid: undefined, title: "shell" } }),
    entry({ key: 7, spec: { ...entry().spec, sessionUuid: undefined, title: "Contribute" } }),
  ];
  assert.deepEqual(a.askTargets(entries), [
    { key: 1, session: UUID, title: "Discuss · The Code tab", cwd: "/home/vscode/repos/jkb" },
    { key: 2, session: other, title: "Play · Build", cwd: "/home/vscode/repos/jkb" },
  ]);
});

test("a session whose latest notification asks to allow a tool is not typed into", () => {
  const rec = (state, tool = "Bash") => ({ session: UUID, tool, state, updatedAt: 1 });
  assert.match(a.notifyBlocked(UUID, [rec("awaiting_tool")]), /asking you to allow Bash: answer that in its terminal first/);
  assert.match(a.notifyBlocked(UUID, [rec("awaiting_tool", "")]), /allow a tool/);
  assert.equal(a.notifyBlocked(UUID, [rec("awaiting_user")]), undefined);
  assert.equal(a.notifyBlocked(UUID, []), undefined);
  assert.equal(a.notifyBlocked("other", [rec("awaiting_tool")]), undefined, "another session's prompt");
});

test("the dialog says, before it types, that the operator's Enter sends the question", () => {
  assert.match(a.TYPED_WAITS, /press Enter there to send it/);
  assert.match(a.TYPED_WAITS, /in the middle of a turn reads it when that turn ends/);
});

/** A terminal's keyboard that records everything typed into it. */
function keyboard({ id = 7, bracketed = true } = {}) {
  const typed = [];
  const kb = {
    now: id,
    id: () => kb.now,
    bracketed: () => bracketed,
    keys: (to, data) => typed.push([to, data]),
  };
  return { kb, typed };
}

/** Whether anything typed holds a Return outside the paste's markers: an Enter the app pressed. */
function pressedEnter(typed) {
  return typed.some(([, data]) => data.replace(/\x1b\[200~[\s\S]*?\x1b\[201~/g, "").includes("\r"));
}

test("a question is pasted into a running session whole, and no Enter is ever pressed", async () => {
  const { kb, typed } = keyboard();
  assert.deepEqual(a.typeQuestion(kb, "About x:\r\n\nq\x1b[201~\r", () => undefined), { ok: true, id: 7 });
  // One paste, cleaned (the escape that would end it early is gone), its lines as Returns between
  // the markers.
  assert.deepEqual(typed, [[7, "\x1b[200~About x:\r\rq[201~\r\x1b[201~"]]);
  // Nothing comes later either: no timer, no second write.
  await new Promise((r) => setTimeout(r, 300));
  assert.equal(typed.length, 1);
  assert.equal(pressedEnter(typed), false);
  assert.equal(a.bracketedPaste("a\nb\r\nc"), "\x1b[200~a\rb\rc\x1b[201~");
  assert.equal(a.ENTER_DELAY_MS, undefined, "no Enter delay is left to schedule one");
});

test("asking a running session pastes the question and brings its terminal forward, and presses no Enter", async () => {
  const { kb, typed } = keyboard();
  const shown = [];
  const target = { key: 3, session: UUID, title: "Play · Build" };
  const built = a.askMessage(code(), "fn main() {}\n", "Why?\n\nReally?");
  assert.ok(built.ok);
  assert.deepEqual(a.askRunning(target, kb, built.message, () => undefined, (key) => shown.push(key)), { ok: true });
  assert.deepEqual(shown, [3], "the pane switches to that session's terminal");
  assert.equal(typed.length, 1);
  assert.equal(pressedEnter(typed), false);
  await new Promise((r) => setTimeout(r, 300));
  assert.equal(typed.length, 1, "nothing is typed afterwards");
});

test("nothing is typed, and nothing shown, when the session is blocked, not at Claude's input, or not running", () => {
  const cases = [
    { kb: keyboard().kb, blocked: () => "It is asking you to allow Bash.", why: /allow Bash\. Nothing was typed/ },
    { kb: keyboard({ bracketed: false }).kb, blocked: () => undefined, why: /not reading a prompt now/ },
    { kb: Object.assign(keyboard().kb, { now: undefined }), blocked: () => undefined, why: /^Its terminal is not running\.$/ },
  ];
  for (const c of cases) {
    const typed = [];
    c.kb.keys = (to, data) => typed.push([to, data]);
    const shown = [];
    const r = a.askRunning({ key: 3, session: UUID, title: "t" }, c.kb, "q", c.blocked, (k) => shown.push(k));
    assert.equal(r.ok, false);
    assert.match(r.why, c.why);
    assert.deepEqual(typed, []);
    assert.deepEqual(shown, []);
  }
});

test("the notifications are read at the paste, through the getter, not when the dialog drew", () => {
  const { kb, typed } = keyboard();
  let records = [];
  const blocked = () => a.notifyBlocked(UUID, records);
  records = [{ session: UUID, tool: "Bash", state: "awaiting_tool", updatedAt: 2 }];
  assert.equal(a.typeQuestion(kb, "q", blocked).ok, false);
  assert.deepEqual(typed, []);
});

test("the keyboard has no way to wait and press a key later", () => {
  const source = fs.readFileSync(path.join(renderer, "ask", "ask.ts"), "utf8");
  assert.doesNotMatch(source, /later\(|setTimeout|setInterval/);
  const session = fs.readFileSync(path.join(renderer, "terminal", "session.ts"), "utf8");
  const keyboardBody = session.slice(session.indexOf("keyboard(): Keyboard"), session.indexOf("/** xterm drew"));
  assert.doesNotMatch(keyboardBody, /setTimeout|later/);
});

test("a new session starts Claude in the given directory with the message as its first prompt, never as shell", () => {
  const message = "In x:\n\n```\nit's $(echo pwned) `x` \"q\" $HOME\n```\n\n-why?";
  const spec = a.askNewSpec(code(), "/home/vscode/repos/jkb", message, UUID);
  assert.deepEqual(spec, {
    target: "container",
    cwd: "/home/vscode/repos/jkb",
    argv: ["/bin/bash", "-lc", a.ASK_NEW_SCRIPT, "claude", UUID, message],
    title: "Ask · src/a.rs:4-9",
    sessionUuid: UUID,
  });
  assert.equal(parseSpec(spec).ok, true, "main accepts it");
  const bin = fs.mkdtempSync(path.join(work, "bin-"));
  fs.writeFileSync(path.join(bin, "claude"), `#!/bin/bash\nprintf '%s|' "$CLAUDE_CODE_NO_FLICKER" "$@"\n`, { mode: 0o755 });
  const r = spawnSync("/bin/bash", ["-c", a.ASK_NEW_SCRIPT, "claude", UUID, message], {
    encoding: "utf8",
    env: { ...process.env, PATH: `${bin}:${process.env.PATH}` },
  });
  assert.equal(r.status, 0, r.stderr);
  assert.equal(r.stdout, `1|--session-id|${UUID}|${message}|`);
  // The largest message allowed still fits what main takes as arguments.
  const big = a.askNewSpec(design, "/home/vscode/repos/jkb", "x".repeat(a.ASK_MAX_CHARS), UUID);
  assert.equal(parseSpec(big).ok, true);
});

// ---- The dialog ------------------------------------------------------------------------------------

const html = async (props) => {
  const m = await load(
    path.join(renderer, "ask", "AskDialog.tsx"),
    `import { renderToStaticMarkup } from "react-dom/server";
     import { AskDialog } from "./AskDialog";
     import { TerminalProvider } from "../terminal/TerminalProvider";
     export const render = (ask) => renderToStaticMarkup(<TerminalProvider><AskDialog ask={ask} onClose={() => {}} /></TerminalProvider>);`,
  );
  return m.render(props);
};

test("the dialog shows the reference and the selection, asks for the question, and offers a new session", async () => {
  const out = await html({ ref: code(), selection: "fn main() {}", newCwd: "/home/vscode/repos/jkb", newWhere: "/Users/me/repos/jkb", repo: "jkb" });
  assert.match(out, /role="dialog"/);
  assert.match(out, /In src\/a.rs, lines 4–9/);
  assert.match(out, /<pre class="ask-selection">fn main\(\) \{\}<\/pre>/);
  assert.match(out, /Your question<textarea/);
  assert.match(out, /A new session, in \/Users\/me\/repos\/jkb/);
  assert.match(out, /No session is running in this app, so a new one is started/);
  assert.match(out, /disabled="">Start the session<\/button>/, "nothing to send before the question is written");
  // A place the container does not see cannot start one.
  const outside = await html({ ref: code(), selection: "x", newCwd: undefined, newWhere: "/elsewhere", repo: undefined });
  assert.match(outside, /not under the repos folder the container sees/);
});

// ---- Whole words -----------------------------------------------------------------------------------

test("a design's passage is quoted in whole words: a cut inside a word widens to the word", () => {
  const text = "It reads README.md and CLAUDE.md (its purpose) first.";
  const cut = (from, to) => {
    const w = a.wholeWords(text, from, to);
    return text.slice(w.from, w.to);
  };
  const start = text.indexOf("E.md and");
  const end = text.indexOf("rpose)");
  // The screenshot's case: cut at both ends.
  assert.equal(cut(start, end), "README.md and CLAUDE.md (its purpose");
  // Only the start, only the end.
  assert.equal(cut(start, text.indexOf(" and")), "README.md");
  assert.equal(cut(text.indexOf("CLAUDE"), text.indexOf("UDE.md")), "CLAUDE");
  // On boundaries: unchanged.
  assert.deepEqual(a.wholeWords(text, 3, 8), { from: 3, to: 8 });
  assert.equal(cut(text.indexOf("(its"), text.indexOf(")") + 1), "(its purpose)");
  // Punctuation and whitespace stop it: a cut after the dot is already on a boundary.
  assert.equal(cut(text.indexOf(".md and"), text.indexOf(" and")), ".md");
  assert.equal(cut(text.indexOf("md and"), text.indexOf("md and") + 1), "md");
  // Reversed ends, the text's own start and end.
  assert.deepEqual(a.wholeWords(text, end, start), a.wholeWords(text, start, end));
  assert.equal(cut(1, 4), "It reads");
  assert.equal(cut(text.length - 3, text.length), "first.");
  assert.equal(cut(0, text.length), text);
  // Letters of any script, outside the BMP too.
  const other = "naïve Straße 𝒜𝒷𝒸 done";
  assert.equal(other.slice(...Object.values(a.wholeWords(other, 2, other.indexOf("aße")))), "naïve Straße");
  const astral = other.indexOf("𝒷");
  const w = a.wholeWords(other, astral, astral + 2);
  assert.equal(other.slice(w.from, w.to), "𝒜𝒷𝒸");
});

// ---- Who is asked ----------------------------------------------------------------------------------

const ch = await load(path.join(renderer, "ask", "choices.ts"));

const NOW = 10 * 3_600_000;
const S = (n) => `${n}f8fad5b-d9cb-469f-a165-70867728950e`;
const target = (key, session, title = "Resume · x", cwd = "/home/vscode/repos/x") => ({ key, session, title, cwd });
/** A card as `decodeSessionSummaries` gives it. */
const card = (session, over = {}) => ({
  summary: { session, state: "live", cwd: "/w", started_at_ms: 0, ended_at_ms: null, claims: 0, last_event_ms: null, stalled: false, stalled_for_ms: null },
  name: { rung: "claude_title", title: `session ${session.slice(0, 1)}` },
  branch: null,
  repo: null,
  prompt: null,
  holds: [],
  agents: [],
  strategy: null,
  grant: null,
  process_started_ms: null,
  approved: [],
  autonomy: null,
  ...over,
});
const main = (over = {}) => ({ agent_id: null, agent_type: null, role: null, role_from: "none", assumed: false, grant: null, task: null, task_title: null, live: false, last_event_ms: null, started_ms: null, last_active_ms: null, ended_ms: null, ...over });
const at = (minutesAgo) => NOW - minutesAgo * 60_000;
const choicesOf = (over) => ch.askChoices({ targets: [], cards: new Map(), records: [], repo: undefined, design: undefined, now: NOW, time: () => "10:00", ...over });

test("the screenshot's case: the design's own repository's session comes first and is suggested, the coordinator elsewhere is named by its repository", () => {
  const coordinator = card(S(1), {
    name: { rung: "work", onto: "fleet/deps", pr: null, plan: null, groups: 8, open: 8 },
    repo: "example-rails-app",
    branch: "fleet/deps",
    agents: [main({ last_active_ms: at(1) })],
  });
  const own = card(S(2), { name: { rung: "claude_title", title: "Interlock firmware" }, repo: "interlock", branch: "main", agents: [main({ last_active_ms: at(90) })] });
  const r = choicesOf({
    targets: [target(1, S(1), "Resume · fleet/deps · 8 of 8 groups open"), target(2, S(2))],
    cards: new Map([[S(1), coordinator], [S(2), own]]),
    repo: "interlock",
    design: "design:interlock",
  });
  assert.deepEqual(r.choices.map((c) => [c.key, c.mine, c.suggested]), [[2, true, true], [1, false, false]]);
  assert.equal(r.suggestedKey, 2);
  assert.equal(r.suggestedWhy, "recent");
  const [first, second] = r.choices;
  assert.equal(first.name, "Interlock firmware");
  assert.equal(first.branch, "main");
  assert.equal(first.state, "idle");
  assert.equal(second.name, "fleet/deps · 8 of 8 groups open");
  assert.equal(second.repo, "example-rails-app");
  assert.equal(second.branch, null, "its name already carries the branch");
  assert.equal(second.state, "working");
});

test("a session started on this design is suggested over a more recent one of the same repository", () => {
  const discuss = card(S(1), { repo: "jkb", name: { rung: "prompt", launch: "discuss", design: "design:d", design_title: "D", title: "t", subject: null, quote: null }, agents: [main({ last_active_ms: at(120) })] });
  const recent = card(S(2), { repo: "jkb", agents: [main({ last_active_ms: at(1) })] });
  const r = choicesOf({ targets: [target(1, S(1)), target(2, S(2))], cards: new Map([[S(1), discuss], [S(2), recent]]), repo: "jkb", design: "design:d" });
  assert.deepEqual(r.choices.map((c) => c.key), [2, 1], "still in order of last work");
  assert.equal(r.suggestedKey, 1);
  assert.equal(r.suggestedWhy, "design");
  assert.equal(r.choices[1].name, "Discuss: D");
  // A Code ask names no design: the most recent of the repository is suggested.
  assert.equal(choicesOf({ targets: [target(1, S(1)), target(2, S(2))], cards: new Map([[S(1), discuss], [S(2), recent]]), repo: "jkb" }).suggestedKey, 2);
});

test("a session asking to allow a tool, or waiting for you, is never suggested", () => {
  const cards = new Map([
    [S(1), card(S(1), { repo: "jkb", agents: [main({ last_active_ms: at(1) })] })],
    [S(2), card(S(2), { repo: "jkb", agents: [main({ last_active_ms: at(2) })] })],
    [S(3), card(S(3), { repo: "jkb", agents: [main({ last_active_ms: at(30) })] })],
  ]);
  const records = [
    { session: S(1), tool: "Bash", state: "awaiting_tool", updatedAt: 1 },
    { session: S(2), tool: "", state: "awaiting_user", updatedAt: 1 },
  ];
  const r = choicesOf({ targets: [target(1, S(1)), target(2, S(2)), target(3, S(3))], cards, records, repo: "jkb" });
  assert.equal(r.suggestedKey, 3);
  assert.match(r.choices[0].blocked, /allow Bash/);
  assert.equal(r.choices[1].state, "waiting");
  // With only those two, a new session is suggested.
  const none = choicesOf({ targets: [target(1, S(1)), target(2, S(2))], cards, records, repo: "jkb" });
  assert.equal(none.suggestedKey, "new");
  assert.ok(none.choices.every((c) => !c.suggested));
});

test("with no session of the repository, a new session is suggested", () => {
  const cards = new Map([[S(1), card(S(1), { repo: "other", agents: [main({ last_active_ms: at(1) })] })]]);
  const r = choicesOf({ targets: [target(1, S(1))], cards, repo: "jkb" });
  assert.equal(r.suggestedKey, "new");
  assert.equal(r.suggestedWhy, undefined);
  assert.equal(r.choices[0].mine, false);
  // An unknown repository suggests nothing but a new session either.
  assert.equal(choicesOf({ targets: [target(1, S(1))], cards, repo: undefined }).suggestedKey, "new");
});

test("a session with no card is named by its terminal's title without the launch word, else its directory", () => {
  const r = choicesOf({ targets: [target(1, S(1), "Resume · fleet/deps · 8 of 8 groups open"), target(2, S(2), "Re-rank · jkb"), target(3, S(3), "", "/home/vscode/repos/jkb/sub")] });
  assert.deepEqual(r.choices.map((c) => c.name), ["fleet/deps · 8 of 8 groups open", "jkb", "…/jkb/sub"]);
  assert.ok(r.choices.every((c) => c.repo === null && c.lastWorkedMs === null && c.state === "unknown"), "with no card its state is not known, not idle");
  // A waiting notification is known without a card.
  const waiting = choicesOf({ targets: [target(1, S(1))], records: [{ session: S(1), tool: "", state: "awaiting_user", updatedAt: 1 }] });
  assert.equal(waiting.choices[0].state, "waiting");
});

test("a branch is left out of a choice only when its name carries the branch as a whole word", () => {
  const one = (title, branch) =>
    choicesOf({ targets: [target(1, S(1))], cards: new Map([[S(1), card(S(1), { name: { rung: "claude_title", title }, branch })]]) }).choices[0].branch;
  assert.equal(one("fleet/deps · 8 of 8 groups open", "fleet/deps"), null);
  assert.equal(one("main", "main"), null);
  assert.equal(one("Parser (feat/a)", "feat/a"), null);
  assert.equal(one("domain work", "main"), "main", "inside a word");
  assert.equal(one("fix-parser-v2", "fix-parser"), "fix-parser", "continued by a hyphen");
  assert.equal(one("release/1.2.3", "release/1.2"), "release/1.2", "continued by a dot");
  assert.equal(one("x/feat", "feat"), "feat", "continued by a slash");
  assert.equal(one("Straßefix", "fix"), "fix", "a letter of any script");
  assert.equal(one("domain, then main", "main"), null, "a later whole-word occurrence");
  assert.equal(ch.namesWord("anything", ""), false);
});

test("two sessions with the same name are told apart by their branch", () => {
  const cards = new Map([
    [S(1), card(S(1), { name: { rung: "claude_title", title: "Parser" }, branch: "feat/a" })],
    [S(2), card(S(2), { name: { rung: "claude_title", title: "Parser" }, branch: "feat/b" })],
  ]);
  const r = choicesOf({ targets: [target(1, S(1)), target(2, S(2))], cards });
  assert.deepEqual(r.choices.map((c) => [c.name, c.branch]), [["Parser · feat/a", null], ["Parser · feat/b", null]]);
});

test("when a session last worked is the later of its main agent's activity and its newest recorded step", () => {
  const one = (agentMs, stepMs) =>
    choicesOf({ targets: [target(1, S(1))], cards: new Map([[S(1), card(S(1), { summary: { ...card(S(1)).summary, last_event_ms: stepMs }, agents: [main({ last_active_ms: agentMs })] })]]) }).choices[0];
  assert.equal(one(at(10), at(20)).lastWorkedMs, at(10));
  assert.equal(one(at(20), at(10)).lastWorkedMs, at(10));
  assert.equal(one(null, at(10)).lastWorkedMs, at(10));
  assert.equal(one(at(10), null).lastWorkedMs, at(10));
  assert.equal(one(null, null).lastWorkedMs, null);
  assert.equal(one(at(3), null).state, "working");
  assert.equal(one(at(30), null).state, "idle");
  // A live agent is working however long ago its last step was.
  const live = choicesOf({ targets: [target(1, S(1))], cards: new Map([[S(1), card(S(1), { agents: [main({ live: true, last_active_ms: at(300) })] })]]) }).choices[0];
  assert.equal(live.state, "working");
});

test("the pick follows the suggestion until the operator picks, and the operator's pick is kept", () => {
  assert.deepEqual(ch.pickOf("new", undefined), { kind: "new" });
  assert.deepEqual(ch.pickOf(4, undefined), { kind: "session", key: 4 });
  assert.deepEqual(ch.pickOf(4, { kind: "new" }), { kind: "new" }, "the operator chose a new session; the facts arriving do not change it");
  assert.deepEqual(ch.pickOf("new", { kind: "session", key: 2 }), { kind: "session", key: 2 });
});

test("the facts are read once: one place read per checkout, then one summary with what was read", async () => {
  const places = [];
  const ops = [];
  const raw = { ...card(S(1), { repo: "jkb", branch: "feat/a" }) };
  const cards = await ch.loadAskFacts([target(1, S(1), "t", "/w/a"), target(2, S(2), "t", "/w/a"), target(3, S(3), "t", "/w/b"), target(4, S(1), "t", "/w/a")], {
    place: async (cwd) => {
      places.push(cwd);
      return cwd === "/w/a" ? { ok: true, value: { repo: "jkb", branch: "feat/a" } } : { ok: false, error: "not a repository" };
    },
    op: async (request) => {
      ops.push(request);
      return { ok: true, value: { result: "session_summaries", sessions: [raw] } };
    },
  });
  assert.deepEqual(places.sort(), ["/w/a", "/w/b"]);
  assert.deepEqual(ops, [{ op: "session.summary", sessions: [{ session: S(1), repo: "jkb", branch: "feat/a" }, { session: S(2), repo: "jkb", branch: "feat/a" }, { session: S(3) }] }]);
  assert.deepEqual([...cards.keys()], [S(1)]);
  assert.equal(cards.get(S(1)).repo, "jkb");
  // A failed op, a malformed answer, or a throw: an empty map, never a throw.
  const fails = [
    async () => ({ ok: false, error: { code: "busy", message: "busy" } }),
    async () => ({ ok: true, value: { result: "nope" } }),
    async () => {
      throw new Error("gone");
    },
  ];
  for (const op of fails) assert.equal((await ch.loadAskFacts([target(1, S(1))], { op, place: async () => ({ ok: false, error: "x" }) })).size, 0);
  assert.equal((await ch.loadAskFacts([], { op: fails[2], place: async () => ({ ok: false, error: "x" }) })).size, 0);
});

const escape = (t) => t.replace(/'/g, "&#x27;").replace(/"/g, "&quot;");
/** What the operator reads: the markup without its hidden explanations and its tags. */
const visible = (out) => out.replace(/<span[^>]*hidden=""[^>]*>[^<]*<\/span>/g, "").replace(/<[^>]+>/g, "");

const choicesHtml = async () =>
  load(
    path.join(renderer, "ask", "AskDialog.tsx"),
    `import { renderToStaticMarkup } from "react-dom/server";
     import { AskChoices } from "./AskDialog";
     export const render = (props) => renderToStaticMarkup(<AskChoices onPick={() => {}} newCwd="/w" newWhere="the repository jkb (/w)" now={${NOW}} {...props} />);`,
  );

test("each choice shows its name, then its repository, branch, that it runs here, its state and when it last worked", async () => {
  const { render } = await choicesHtml();
  const { EXPLAIN } = await load(path.join(renderer, "explain.ts"));
  const coordinator = card(S(1), { name: { rung: "work", onto: "fleet/deps", pr: null, plan: null, groups: 8, open: 8 }, repo: "example-rails-app", branch: "fleet/deps", agents: [main({ last_active_ms: at(1) })] });
  const own = card(S(2), { name: { rung: "claude_title", title: "Interlock firmware" }, repo: "interlock", branch: "main", agents: [main({ last_active_ms: at(90) })] });
  const r = choicesOf({ targets: [target(1, S(1)), target(2, S(2))], cards: new Map([[S(1), coordinator], [S(2), own]]), repo: "interlock", design: "design:i" });
  const out = render({ choices: r.choices, suggestedWhy: r.suggestedWhy, pick: ch.pickOf(r.suggestedKey, undefined), reading: false, grouped: true });
  assert.match(out, /Interlock firmware/);
  assert.match(visible(out), /interlock · main · running here · idle · last worked 2h ago/);
  assert.match(visible(out), /example-rails-app · running here · working · last worked 1m ago/);
  // Each state word explains itself.
  for (const t of [EXPLAIN.ask.state("idle"), EXPLAIN.ask.state("working")]) assert.ok(out.includes(escape(t)), t);
  // Both groups, in order, each explained; the suggestion marked and explained.
  assert.ok(out.indexOf("This repository") < out.indexOf("Interlock firmware"));
  assert.ok(out.indexOf("Interlock firmware") < out.indexOf("Other repositories"));
  assert.ok(out.indexOf("Other repositories") < out.indexOf("fleet/deps · 8 of 8"));
  for (const t of [EXPLAIN.ask.thisRepo, EXPLAIN.ask.otherRepos, EXPLAIN.ask.running, EXPLAIN.ask.suggested("recent")]) assert.ok(out.includes(escape(t)), t);
  assert.equal((out.match(/class="explained ask-suggested"/g) ?? []).length, 1);
  assert.match(out, /A new session, in the repository jkb/);
  assert.doesNotMatch(out, /No session is running/);
  // The suggested session is the pick.
  assert.match(out, /<input type="radio" name="ask-target" checked=""\/><span class="ask-choice"><span class="ask-choice-name"><span class="explained"[^>]*>Interlock firmware/);
  // One group only: no headings.
  const one = choicesOf({ targets: [target(2, S(2))], cards: new Map([[S(2), own]]), repo: "interlock" });
  const single = render({ choices: one.choices, suggestedWhy: one.suggestedWhy, pick: { kind: "new" }, reading: false, grouped: true });
  assert.doesNotMatch(single, /This repository|Other repositories/);
  // Before the facts arrive: the fallback name and "reading…".
  const early = choicesOf({ targets: [target(1, S(1), "Resume · fleet/deps · 8 of 8 groups open")], repo: "interlock" });
  const reading = render({ choices: early.choices, suggestedWhy: undefined, pick: { kind: "new" }, reading: true, grouped: true });
  assert.match(reading, /fleet\/deps · 8 of 8 groups open/);
  assert.match(reading, /reading…/);
  assert.doesNotMatch(reading, /Resume ·/);
});

test("a session whose repository is not yet known is never put under 'Other repositories'", async () => {
  const { render } = await choicesHtml();
  const { EXPLAIN } = await load(path.join(renderer, "explain.ts"));
  const props = (r, reading) => ({ choices: r.choices, suggestedWhy: r.suggestedWhy, pick: ch.pickOf(r.suggestedKey, undefined), reading, grouped: true });
  const targets = [target(1, S(1), "Discuss · Interlock"), target(2, S(2), "Resume · fleet/deps · 8 of 8 groups open")];
  // Reading: the cards are not here yet, so no heading over the design's own session.
  const early = choicesOf({ targets, repo: "interlock" });
  for (const out of [render(props(early, true)), render(props(early, false))]) {
    assert.doesNotMatch(out, /Other repositories|This repository|Repository not known/);
    assert.match(out, /Interlock/);
  }
  // A failed read: an empty map, the same.
  const failed = choicesOf({ targets, cards: new Map(), repo: "interlock" });
  assert.doesNotMatch(render(props(failed, false)), /Other repositories/);
  assert.ok(failed.choices.every((c) => c.state === "unknown"));
  assert.match(visible(render(props(failed, false))), /running here · state unknown/);
  assert.ok(render(props(failed, false)).includes(escape(EXPLAIN.ask.state("unknown"))));
  // A session known to be elsewhere is headed; one with no card is kept out of that group, under its own.
  const elsewhere = card(S(2), { repo: "example-rails-app", agents: [main({ last_active_ms: at(1) })] });
  const some = choicesOf({ targets, cards: new Map([[S(2), elsewhere]]), repo: "interlock" });
  const out = render(props(some, false));
  assert.ok(out.indexOf("Repository not known") < out.indexOf("Interlock"));
  assert.ok(out.indexOf("Interlock") < out.indexOf("Other repositories"));
  assert.ok(out.indexOf("Other repositories") < out.indexOf("example-rails-app"));
  assert.ok(out.includes(escape(EXPLAIN.ask.unknownRepo)));
  // While reading, even a known other session draws no heading.
  assert.doesNotMatch(render(props(some, true)), /Other repositories/);
});

// ---- The selection's button ------------------------------------------------------------------------

/** Enough of `document` for a tooltip's `create`: elements that keep their attributes and listeners. */
function fakeDocument() {
  const make = (tag) => {
    const el = {
      tag,
      className: "",
      textContent: "",
      type: "",
      disabled: false,
      dataset: {},
      attrs: {},
      children: [],
      listeners: {},
      setAttribute: (k, v) => (el.attrs[k] = v),
      addEventListener: (k, fn) => (el.listeners[k] = fn),
      appendChild: (c) => el.children.push(c),
    };
    return el;
  };
  return { createElement: make };
}

/** The tooltips `state` shows, created against a stand-in document. */
function tooltipsOf(cm, state) {
  const saved = globalThis.document;
  globalThis.document = fakeDocument();
  try {
    return state
      .facet(cm.showTooltip)
      .filter((t) => t !== null)
      .map((t) => t.create(null).dom);
  } finally {
    globalThis.document = saved;
  }
}

test("a selection in Code offers Ask a session…, which hands over the text, its lines and its side", async () => {
  const m = await load(
    path.join(renderer, "code", "editor.ts"),
    `export { askOnSelection } from "./editor";
     export { EditorState, EditorSelection } from "@codemirror/state";
     export { showTooltip } from "@codemirror/view";`,
  );
  const asked = [];
  const empty = m.EditorState.create({ doc: "one\ntwo\nthree\n", extensions: [m.askOnSelection("base", (s) => asked.push(s))] });
  assert.deepEqual(tooltipsOf(m, empty), [], "nothing is offered without a selection");
  const state = empty.update({ selection: m.EditorSelection.single(4, 14) }).state;
  const [dom] = tooltipsOf(m, state);
  const [button] = dom.children;
  assert.equal(button.dataset.action, "ask");
  assert.match(button.textContent, /Ask a session…/);
  assert.ok(button.attrs["aria-description"], "it explains itself");
  button.listeners.click();
  assert.deepEqual(asked, [{ side: "base", text: "two\nthree\n", fromLine: 2, toLine: 3 }]);
});

test("a selection in a design's document offers Ask a session… beside Comment, Approve and Discuss", async () => {
  const m = await load(
    path.join(renderer, "design", "editor.ts"),
    `export { selectionActions } from "./editor";
     export { EditorState, EditorSelection } from "@codemirror/state";
     export { showTooltip } from "@codemirror/view";`,
  );
  const asked = [];
  const noop = () => undefined;
  const ext = m.selectionActions(() => ({ comment: noop, approve: noop, discuss: noop, ask: (f, t) => asked.push([f, t]) }));
  const state = m.EditorState.create({ doc: "A passage here.", extensions: [ext] }).update({ selection: m.EditorSelection.single(2, 9) }).state;
  const [dom] = tooltipsOf(m, state);
  const buttons = dom.children.filter((c) => c.tag === "button");
  assert.deepEqual(
    buttons.map((b) => b.dataset.action),
    ["comment", "approve", "discuss", "ask"],
  );
  const ask = buttons.find((b) => b.dataset.action === "ask");
  assert.match(ask.textContent, /Ask a session…/);
  ask.listeners.click();
  assert.deepEqual(asked, [[2, 9]]);
});

// ---- The selection's colours -------------------------------------------------------------------------

/** The CSS rules an editor `extension` mounts, as `[selector, declarations]`. */
function themeRules(m, extension) {
  const state = m.EditorState.create({ doc: "x", extensions: [extension] });
  return state
    .facet(m.EditorView.styleModule)
    .flatMap((mod) => [...mod.getRules().matchAll(/([^{}]+)\{([^{}]*)\}/g)].map(([, sel, body]) => [sel.trim(), body.trim()]));
}

test("a selection's actions draw their ground, frame and ink from the tokens, outranking CodeMirror's light tooltip", async () => {
  const m = await load(
    path.join(renderer, "design", "editor.ts"),
    `export { selectionActions } from "./editor";
     export { askOnSelection } from "../code/editor";
     export { EditorState } from "@codemirror/state";
     export { EditorView } from "@codemirror/view";`,
  );
  const noop = () => undefined;
  const editors = {
    design: m.selectionActions(() => ({ comment: noop, approve: noop, discuss: noop, ask: noop })),
    code: m.askOnSelection("now", noop),
  };
  const tokens = fs.readFileSync(path.join(renderer, "styles", "tokens.css"), "utf8");
  const [light, dark] = tokens.split("@media (prefers-color-scheme: dark)");
  // Class-level selectors (classes, pseudo-classes, attributes, and what :has() holds), the part of
  // specificity every rule here differs in.
  const classes = (sel) => (sel.match(/\.[\w-]+|\[[^\]]+\]|:(?!has\b)[\w-]+/g) ?? []).length;
  for (const [name, ext] of Object.entries(editors)) {
    const rules = themeRules(m, ext);
    // CodeMirror's own light tooltip, which the app's dark mode never switches off.
    const base = rules.find(([sel, body]) => /^\.\S+ \.cm-tooltip$/.test(sel) && /background-color/.test(body));
    assert.ok(base, `${name}: CodeMirror's base theme paints .cm-tooltip (${base?.[1]})`);
    const rule = (suffix) => {
      const found = rules.find(([sel]) => sel.endsWith(` ${suffix}`));
      assert.ok(found, `${name}: a rule for ${suffix}`);
      assert.match(found[0], /^\.\S+ \.cm-/, `${name}: ${suffix} is scoped under the editor's class`);
      return found;
    };
    const [tooltipSel, tooltip] = rule(".cm-tooltip:has(.cm-selection-actions)");
    assert.ok(classes(tooltipSel) > classes(base[0]), `${name}: ${tooltipSel} outranks ${base[0]}`);
    assert.match(tooltip, /background-color: transparent/, `${name}: the tooltip's own light ground is cleared`);
    assert.match(tooltip, /border: 0/, `${name}: and its grey border`);
    const [, box] = rule(".cm-selection-actions");
    assert.match(box, /background-color: var\(--bg\)/, `${name}: the actions stand on the page's ground`);
    assert.match(box, /(^|;)\s*color: var\(--ink\)/, `${name}: in the page's ink`);
    assert.match(rule(".cm-selection-actions button")[1], /(^|;)\s*color: var\(--ink\)/, `${name}: each button has the page's ink`);
    let colours = 0;
    for (const [, body] of rules.filter(([sel]) => sel.includes("cm-selection"))) {
      for (const [, value] of body.matchAll(/(?:^|;)\s*(?:color|background-color|border)\s*:\s*([^;]+)/g)) {
        colours += 1;
        assert.doesNotMatch(value, /#|rgb|white|black/, `${name}: a colour is a token, never a literal (${value})`);
        for (const [, token] of value.matchAll(/var\((--[\w-]+)\)/g)) {
          assert.match(light, new RegExp(`${token}:`), `${token} has a light value`);
          if (!token.endsWith("-width")) assert.match(dark, new RegExp(`${token}:`), `${token} has a dark value`);
        }
      }
    }
    assert.ok(colours >= 6, `${name}: the colours were read (${colours})`);
  }
  // One copy: the stylesheet keeps the layout and sets none of these colours itself.
  const css = fs.readFileSync(path.join(renderer, "styles", "design.css"), "utf8");
  for (const [, sel, body] of css.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    if (!/cm-selection-(actions|note)/.test(sel)) continue;
    assert.doesNotMatch(body, /(^|;|\n)\s*(color|background|background-color|border-color)\s*:/, `design.css leaves ${sel.trim()}'s colours to the theme`);
  }
});

const codeEditor = () =>
  load(
    path.join(renderer, "code", "editor.ts"),
    `export { askAnchor, askOnSelection, readOnly } from "./editor";
     export { EditorState, EditorSelection } from "@codemirror/state";
     export { EditorView, showTooltip, tooltips } from "@codemirror/view";`,
  );

/** Class-level selectors (classes, pseudo-classes, attributes): the part of specificity these rules differ in. */
const classCount = (sel) => (sel.match(/\.[^\s.>:[]+|\[[^\]]+\]|:(?!has\b)[\w-]+/g) ?? []).length;

test("selected code reads in both modes: a token outranking CodeMirror's focused lavender, with or without Ask", async () => {
  const m = await codeEditor();
  // CodeMirror's own focused selection, from the installed @codemirror/view: its base theme is mounted
  // by the view, not carried by the state, so it is read from the package. `&light` is one class.
  const view = fs.readFileSync(require.resolve("@codemirror/view", { paths: [path.join(here, "..")] }), "utf8");
  const baseKey = view.match(/"(&light\.cm-focused[^"]*\.cm-selectionBackground)"/);
  assert.ok(baseKey, "CodeMirror's base theme has a focused, light-scoped selection rule");
  const baseSel = baseKey[1].replace("&light", ".base-light");
  assert.equal(classCount(baseSel), 5, baseSel);
  const tokens = fs.readFileSync(path.join(renderer, "styles", "tokens.css"), "utf8");
  const [light, dark] = tokens.split("@media (prefers-color-scheme: dark)");
  const noop = () => undefined;
  for (const [name, onAsk] of [["without Ask", undefined], ["with Ask", noop]]) {
    const rules = themeRules(m, m.readOnly("a.rs", "a.rs", "now", onAsk));
    const focused = rules.find(([sel]) => /\.cm-focused\b/.test(sel) && sel.endsWith(".cm-selectionBackground"));
    assert.ok(focused, `${name}: a focused selection rule`);
    assert.ok(classCount(focused[0]) > classCount(baseSel), `${name}: ${focused[0]} outranks ${baseSel}`);
    const unfocused = rules.find(([sel]) => !/\.cm-focused\b/.test(sel) && sel.endsWith(" .cm-selectionBackground"));
    assert.ok(unfocused, `${name}: an unfocused selection rule`);
    for (const [sel, body] of [focused, unfocused]) {
      const value = body.match(/background(?:-color)?\s*:\s*([^;]+)/)?.[1];
      assert.ok(value, `${name}: ${sel} sets a background`);
      const token = value.match(/^var\((--[\w-]+)\)$/)?.[1];
      assert.ok(token, `${name}: ${sel}'s colour is a token, never a literal (${value})`);
      assert.match(light, new RegExp(`${token}:`), `${token} has a light value`);
      assert.match(dark, new RegExp(`${token}:`), `${token} has a dark value`);
    }
  }
  // One copy: code.css sets no selection colour of its own, which lost to the base theme when focused.
  const css = fs.readFileSync(path.join(renderer, "styles", "code.css"), "utf8");
  assert.doesNotMatch(css, /cm-selectionBackground/);
});

test("Ask a session… sits at the selection's right edge on its first line, not at a long line's end", async () => {
  const m = await codeEditor();
  const line = "let value = compute(first_argument, second_argument, third_argument); // a long trailing comment";
  const doc = `${line}\nnext line\n`;
  const state = (from, to) => m.EditorState.create({ doc, selection: m.EditorSelection.single(from, to) });
  // In the middle of the long first line: just under its end, not the line's.
  assert.equal(m.askAnchor(state(4, 9)), 9);
  assert.equal(m.askAnchor(state(9, 4)), 9, "a backwards selection, the same");
  // Across lines: the end of the selected part of the first line, which is that line's end.
  assert.equal(m.askAnchor(state(4, line.length + 3)), line.length);
  // The tooltip itself is placed there.
  const asked = m.EditorState.create({ doc, extensions: [m.askOnSelection("now", noopAsk)] }).update({ selection: m.EditorSelection.single(4, 9) }).state;
  const [tip] = asked.facet(m.showTooltip).filter((t) => t !== null);
  assert.equal(tip.pos, 9);
  assert.equal(tip.above, false);
});

const noopAsk = () => undefined;

test("every Code editor keeps its tooltips inside the editor's pane, not the window", async () => {
  const m = await codeEditor();
  const facet = m.tooltips({}).facet;
  for (const onAsk of [undefined, noopAsk]) {
    const config = [m.readOnly("a.rs", "a.rs", "now", onAsk)].flat(Infinity).find((e) => e?.facet === facet);
    assert.ok(config, "the tooltips facet is set");
    const rect = { left: 1, top: 2, right: 3, bottom: 4 };
    assert.equal(config.value.tooltipSpace({ scrollDOM: { getBoundingClientRect: () => rect } }), rect, "the space is the editor's scroller");
  }
});
