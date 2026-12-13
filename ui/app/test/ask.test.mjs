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

test("the sessions offered are the running Claude sessions of the Sessions pane, with how each stands", () => {
  const other = "1f8fad5b-d9cb-469f-a165-70867728950e";
  const third = "2f8fad5b-d9cb-469f-a165-70867728950e";
  const entries = [
    entry(),
    entry({ key: 2, spec: { ...entry().spec, sessionUuid: other, title: "Play · Build" } }),
    entry({ key: 3, spec: { ...entry().spec, sessionUuid: third, title: "Resume · x" } }),
    entry({ key: 4, status: { kind: "starting" }, spec: { ...entry().spec, sessionUuid: "3f8fad5b-d9cb-469f-a165-70867728950e" } }),
    entry({ key: 5, status: { kind: "exited", exitCode: 0 } }),
    entry({ key: 6, placement: "shells", spec: { ...entry().spec, sessionUuid: undefined, title: "shell" } }),
    entry({ key: 7, spec: { ...entry().spec, sessionUuid: undefined, title: "Contribute" } }),
  ];
  const records = [
    { session: UUID, tool: "", state: "awaiting_user", updatedAt: 1 },
    { session: other, tool: "Bash", state: "awaiting_tool", updatedAt: 1 },
  ];
  assert.deepEqual(a.askTargets(entries, records), [
    { key: 1, session: UUID, title: "Discuss · The Code tab", waiting: { kind: "prompt" } },
    { key: 2, session: other, title: "Play · Build", waiting: { kind: "permission", tool: "Bash" } },
    { key: 3, session: third, title: "Resume · x", waiting: { kind: "unknown" } },
  ]);
});


const watch = (records = [], over = {}) => ({ records, loaded: true, problem: undefined, ...over });

test("the notifications block a session asking to use a tool, and every one not at its prompt while unread", () => {
  const rec = (state, tool = "Bash") => ({ session: UUID, tool, state, updatedAt: 1 });
  assert.match(a.notifyBlocked(UUID, watch([rec("awaiting_tool")])), /asking you to allow Bash: answer that in its terminal first/);
  assert.match(a.notifyBlocked(UUID, watch([rec("awaiting_tool", "")])), /allow a tool/);
  assert.equal(a.notifyBlocked(UUID, watch([rec("awaiting_user")])), undefined);
  assert.equal(a.notifyBlocked(UUID, watch()), undefined, "no record, watch read: nothing known against it");
  // A watch not read yet, or failing, cannot say a prompt is not there.
  for (const w of [watch([], { loaded: false }), watch([], { problem: "unreachable" })]) {
    assert.match(a.notifyBlocked(UUID, w), /not reading the sessions' notifications/);
    assert.equal(a.notifyBlocked(UUID, { ...w, records: [rec("awaiting_user")] }), undefined, "known to be at its prompt");
    assert.match(a.notifyBlocked(UUID, { ...w, records: [rec("awaiting_tool")] }), /allow Bash/);
  }
});

test("the app says when a session reads the question", () => {
  const at = (waiting) => ({ key: 1, session: UUID, title: "Play · Build", waiting });
  assert.equal(a.sentWords(at({ kind: "prompt" })), "Typed into Play · Build. It was waiting at its prompt, so it reads your question now.");
  assert.equal(a.sentWords(at({ kind: "unknown" })), "Typed into Play · Build. If it is in the middle of a turn, it reads your question when that turn ends.");
});

/** Claude Code's permission prompt, as its screen draws it. */
const PERMISSION = [
  " Bash command",
  "   rm -rf build",
  " Do you want to proceed?",
  " ❯ 1. Yes",
  "   2. Yes, and don't ask again for rm commands in /repo",
  "   3. No, and tell Claude what to do differently (esc)",
];
const INPUT = ["● Done.", "", "╭────────────╮", "│ > Try again │", "╰────────────╯", "  ? for shortcuts"];

test("Claude Code's choices are seen on its screen; its input and its transcript are not taken for one", () => {
  assert.equal(a.choiceOnScreen(PERMISSION), true);
  assert.equal(a.choiceOnScreen([" Do you want to make this edit to main.rs?"]), true);
  assert.equal(a.choiceOnScreen(["│ ❯ 1. Yes"]), true);
  assert.equal(a.choiceOnScreen(["  2. No"]), true);
  assert.equal(a.choiceOnScreen([" Would you like to proceed?"]), true);
  assert.equal(a.choiceOnScreen(INPUT), false);
  assert.equal(a.choiceOnScreen(["1. Yesterday's build", "Do you want this", "step 1. run it"]), false);
});

/** A terminal's keyboard that records what is typed, with its screen and time run by hand. */
function keyboard({ id = 7, bracketed = true } = {}) {
  const typed = [];
  const timers = [];
  const kb = {
    now: id,
    shown: INPUT,
    id: () => kb.now,
    bracketed: () => bracketed,
    keys: (to, data) => typed.push([to, data]),
    screen: () => kb.shown,
    later: (fn, ms) => timers.push({ fn, ms }),
  };
  return { kb, typed, timers, tick: () => timers.splice(0).forEach((t) => t.fn()) };
}

/** `typeQuestion` with nothing blocking it but what is passed, recording how the Enter went. */
function type(kb, message, blocked = () => undefined) {
  const outcomes = [];
  const answer = a.typeQuestion(kb, message, blocked, (o) => outcomes.push(o));
  return { answer, outcomes };
}

test("a question is typed into a running session as one prompt: pasted whole, then Enter", () => {
  const { kb, typed, timers, tick } = keyboard();
  const { answer, outcomes } = type(kb, "About x:\r\n\nq\x1b[201~\r");
  assert.deepEqual(answer, { ok: true });
  // The paste first, cleaned (the escape that would end it early is gone), its lines as Returns
  // between the markers, and no Enter yet.
  assert.deepEqual(typed, [[7, "\x1b[200~About x:\r\rq[201~\r\x1b[201~"]]);
  assert.deepEqual(outcomes, []);
  assert.equal(timers[0].ms, a.ENTER_DELAY_MS);
  tick();
  assert.deepEqual(typed.at(-1), [7, "\r"]);
  assert.deepEqual(outcomes, [{ sent: true }]);
  assert.equal(a.bracketedPaste("a\nb\r\nc"), "\x1b[200~a\rb\rc\x1b[201~");
});

test("a permission prompt that appears between the paste and the Enter keeps the Enter back", () => {
  const { kb, typed, tick } = keyboard();
  const { answer, outcomes } = type(kb, "q");
  assert.equal(answer.ok, true);
  kb.shown = PERMISSION; // Drawn within the delay, before its notification has arrived.
  tick();
  assert.deepEqual(typed, [[7, "\x1b[200~q\x1b[201~"]], "no Enter: it would have picked Yes");
  assert.equal(outcomes.length, 1);
  assert.equal(outcomes[0].sent, false);
  assert.match(outcomes[0].why, /asking you to choose something on its screen.*Enter was not pressed/);
});

test("a notification that a prompt is up, arriving between the paste and the Enter, keeps the Enter back", () => {
  const { kb, typed, tick } = keyboard();
  let state = watch();
  const { outcomes } = type(kb, "q", () => a.notifyBlocked(UUID, state));
  // Read at the Enter, not at the click: the record arrives meanwhile.
  state = watch([{ session: UUID, tool: "Bash", state: "awaiting_tool", updatedAt: 2 }]);
  tick();
  assert.deepEqual(typed, [[7, "\x1b[200~q\x1b[201~"]]);
  assert.match(outcomes[0].why, /allow Bash.*Enter was not pressed/);
});

test("nothing is typed while a choice is on the screen, or the notifications block it", () => {
  const shown = keyboard();
  shown.kb.shown = PERMISSION;
  const r = type(shown.kb, "q");
  assert.equal(r.answer.ok, false);
  assert.match(r.answer.why, /asking you to choose something.*Nothing was typed/);
  assert.deepEqual(shown.typed, []);
  const told = keyboard();
  const t = type(told.kb, "q", () => "It is asking you to allow Bash.");
  assert.equal(t.answer.ok, false);
  assert.deepEqual(told.typed, []);
  assert.deepEqual(told.timers, []);
});

test("the Enter goes only to the program the paste went to", () => {
  const { kb, typed, tick } = keyboard();
  const { outcomes } = type(kb, "q");
  kb.now = 8; // The terminal was restarted meanwhile.
  tick();
  assert.deepEqual(typed, [[7, "\x1b[200~q\x1b[201~"]]);
  assert.equal(outcomes[0].sent, false);
});

test("nothing is typed into a program that is not at Claude's input, or into a terminal not running", () => {
  const off = keyboard({ bracketed: false });
  assert.equal(type(off.kb, "q").answer.ok, false);
  assert.match(type(off.kb, "q").answer.why, /not reading a prompt now/);
  assert.deepEqual(off.typed, []);
  const gone = keyboard();
  gone.kb.now = undefined;
  assert.deepEqual(type(gone.kb, "q").answer, { ok: false, why: "Its terminal is not running." });
  assert.deepEqual(gone.typed, []);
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
  const out = await html({ ref: code(), selection: "fn main() {}", newCwd: "/home/vscode/repos/jkb", newWhere: "/Users/me/repos/jkb" });
  assert.match(out, /role="dialog"/);
  assert.match(out, /In src\/a.rs, lines 4–9/);
  assert.match(out, /<pre class="ask-selection">fn main\(\) \{\}<\/pre>/);
  assert.match(out, /Your question<textarea/);
  assert.match(out, /A new session, in \/Users\/me\/repos\/jkb/);
  assert.match(out, /No session is running in this app, so a new one is started/);
  assert.match(out, /disabled="">Start the session<\/button>/, "nothing to send before the question is written");
  // A place the container does not see cannot start one.
  const outside = await html({ ref: code(), selection: "x", newCwd: undefined, newWhere: "/elsewhere" });
  assert.match(outside, /not under the repos folder the container sees/);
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
