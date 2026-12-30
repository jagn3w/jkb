//! The explanation pass's rules, checked across the whole renderer (the shell design, "Every derived
//! word explains itself, for operators at every level" and "A link and an explanation look
//! different, and nothing else reacts to the pointer"):
//! - every plain hover explanation lives in `explain.ts`, and every key the UI asks it for exists;
//! - the explanations read plainly: no jkb jargon a newcomer cannot read;
//! - only the explanation look opens a hover card, and it has the dotted underline and help cursor,
//!   from the `--look-*` tokens;
//! - no native `title=` tooltip is left, but for a short allowlist with its reasons.
//
// The renderer's modules are bundled with esbuild, as in shell.test.mjs; its sources are read as text.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-explain-"));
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

const renderer = path.join(here, "..", "src", "renderer", "src");
const sources = fs
  .readdirSync(renderer, { recursive: true })
  .filter((f) => /\.tsx?$/.test(f))
  .map((f) => ({ file: f, text: fs.readFileSync(path.join(renderer, f), "utf8") }));
const tsx = sources.filter((s) => s.file.endsWith(".tsx"));
const css = fs
  .readdirSync(path.join(renderer, "styles"))
  .filter((f) => f.endsWith(".css"))
  .map((f) => ({ file: f, text: fs.readFileSync(path.join(renderer, "styles", f), "utf8") }));
const { EXPLAIN, FACTS, explainFact, nameSource } = await load(path.join(renderer, "explain.ts"));
const hover = await load(path.join(renderer, "hoverCard.ts"));

/** The JSX expression in braces that starts at `open` (the index of its `{`), braces balanced. */
function braced(text, open) {
  let depth = 0;
  for (let i = open; i < text.length; i++) {
    if (text[i] === "{") depth++;
    else if (text[i] === "}" && --depth === 0) return text.slice(open + 1, i);
  }
  throw new Error(`unbalanced braces at ${open}`);
}

/** Each `attr={…}` expression in the sources, with its file and the element or component it is on. */
function attributeValues(attr) {
  const out = [];
  for (const { file, text } of tsx) {
    for (const m of text.matchAll(new RegExp(`\\s${attr}=`, "g"))) {
      const at = m.index + m[0].length;
      const tag = /<([A-Za-z][\w.]*)[^<]*$/.exec(text.slice(0, m.index))?.[1];
      out.push({ file, tag, value: text[at] === "{" ? braced(text, at) : text.slice(at, text.indexOf(text[at], at + 1) + 1) });
    }
  }
  return out;
}

/** The string literals in a JS expression, in order (a template's text without its `${…}` holes). */
function literals(expr) {
  const out = [];
  for (let i = 0; i < expr.length; i++) {
    const q = expr[i];
    if (q !== '"' && q !== "'" && q !== "`") continue;
    let s = "";
    for (i++; i < expr.length && expr[i] !== q; i++) {
      if (expr[i] === "\\") s += expr[++i];
      else if (q === "`" && expr[i] === "$" && expr[i + 1] === "{") i = expr.indexOf("}", i);
      else s += expr[i];
    }
    out.push(s);
  }
  return out;
}

/** Whether a JSX expression writes prose itself: a string literal with a space in it. */
function writesProse(expr) {
  return literals(expr).some((s) => s.includes(" "));
}

// ---- every explanation is in explain.ts ---------------------------------------------------------

/**
 * Text that is jkb's own sentence about a thing it defines — an op class's, a role's or an agent
 * template's `describe` — is said as jkb says it, beside the thing, never rewritten here.
 */
const JKB_SENTENCES = [/^o\.describe$/, /^r\.describe$/, /^`\$\{a\.workflow\}: \$\{a\.describe\}`$/];

/** The side panel's fact labels are looked up by name (`explainFact`, in explain.ts). */
const LOOKED_UP = new Set([`${path.join("workflows", "MachinePanel.tsx")}: explained`]);

test("every hover explanation and button description is asked of explain.ts, never written inline", () => {
  const texts = attributeValues("text").filter((v) => v.tag === "Explained");
  assert.ok(texts.length > 60, `the pass covers the app: ${texts.length} explained terms`);
  for (const { file, value } of texts) {
    const ok = value.startsWith("EXPLAIN.") || JKB_SENTENCES.some((r) => r.test(value.trim())) || LOOKED_UP.has(`${file}: ${value}`);
    assert.ok(ok, `${file}: <Explained text={${value}}> is not an EXPLAIN entry`);
  }
  for (const { file, value } of attributeValues("aria-description")) {
    if (JKB_SENTENCES.some((r) => r.test(value.trim()))) continue;
    assert.ok(!writesProse(value), `${file}: aria-description={${value}} writes its own words; put them in explain.ts`);
    assert.ok(/EXPLAIN\.|describe|escapeArg\(blocked\)/.test(value), `${file}: aria-description={${value}} is not an EXPLAIN entry`);
  }
  // The old homes are gone: one module, so a term is explained once and the same everywhere.
  assert.equal(fs.existsSync(path.join(renderer, "executions", "historyExplain.tsx")), false);
  for (const { file, text } of sources) {
    if (file === "explain.ts") continue;
    assert.doesNotMatch(text, /\b(?:HISTORY_EXPLAIN|GROUP_STATE_EXPLAIN|badgeWords|nameSource)\b/, `${file} keeps an explanation of its own`);
    assert.doesNotMatch(text, /^const EXPLAIN = /m, `${file} defines its own EXPLAIN`);
  }
});

test("every key the renderer asks explain.ts for exists", () => {
  const asked = new Set();
  for (const { text } of sources) for (const m of text.matchAll(/\bEXPLAIN((?:\.[A-Za-z_][A-Za-z0-9_]*)+)/g)) asked.add(m[1].slice(1));
  assert.ok(asked.size > 80, `${asked.size} keys asked for`);
  for (const key of asked) {
    let at = EXPLAIN;
    for (const part of key.split(".")) {
      assert.ok(at !== undefined && typeof at === "object" && Object.hasOwn(at, part), `EXPLAIN.${key} does not exist`);
      at = at[part];
    }
    assert.ok(typeof at === "string" || typeof at === "function" || typeof at === "object", `EXPLAIN.${key} is not an explanation`);
  }
  // The side panel's facts are looked up by label: every label it draws has an explanation.
  const panel = sources.find((s) => s.file === path.join("workflows", "MachinePanel.tsx")).text;
  const labels = [...panel.matchAll(/<Fact name="([^"]+)"/g)].map((m) => m[1]).concat(["step of", "status of"]);
  assert.ok(labels.length > 10);
  for (const l of labels) assert.equal(typeof explainFact(l), "string", `the fact "${l}" has no explanation`);
  assert.equal(explainFact("toString"), undefined, "only its own labels");
});

// ---- the explanations read plainly ----------------------------------------------------------------

/** Samples for the explanations that take facts; anything else is called with plain words. */
const KINDS = [{ kind: "security", describe: "it touches security boundaries (credentials, the sandbox, the firewall, or who may land or publish branches)" }];
const SAMPLES = {
  "find.count": [[0, 0, false], [1, 0, false], [12, 3, false], [1, 1, false], [4, 4, false], [10000, 2, true]],
  "find.field": [["⌘F", "Enter or ⌘G", "Shift+Enter or ⇧⌘G"], ["Ctrl+F", "Enter or F3", "Shift+Enter or Shift+F3"]],
  "find.elsewhere": [[1, 0, "⌘F", "⌘F"], [0, 1, "Ctrl+F", "Ctrl+Shift+F"], [2, 3, "Ctrl+F", "Ctrl+Shift+F"]],
  "find.terminalResult": [[true], [false]],
  "find.prev": [["Shift+Enter or ⇧⌘G"]],
  "find.next": [["Enter or F3"]],
  "find.terminalField": [["Shift+Enter"]],
  "ask.suggested": [["design"], ["recent"]],
  "ask.state": [["working"], ["waiting"], ["idle"], ["unknown"]],
  "previews.group": [[null, null], ["jkb", null], ["jkb", "fix-parser"]],
  "previews.process": [[null, null, null], ["node", 412, "/home/vscode/repos/site"], ["astro", null, null]],
  "previews.forwarded": [[4321, 4321], [53012, 4321]],
  "previews.connections": [[0, 0], [3, 1], [64, 5]],
  "previews.lastError": [["2026/12/26 E connect(5, AF=2 127.0.0.1:4321, 16): Connection refused"]],
  "previews.unreachable": [["172.17.0.2"]],
  "agents.operatorDecisions": [[undefined], [[]], [KINDS]],
  "agents.decisionText": [["approve_design", undefined], ["approve_operator_design", KINDS]],
  "sessions.strategy": [["design-reviewed", []], ["design-reviewed", [{ title: "Fix the parser", runs: "autonomous", why: "pinned by you" }, { title: "Old task", runs: null, why: "a newer jkb's strategy" }]]],
  "sessions.branchRead": [[60_000, false], [60_000, true]],
  "sessions.branchSeen": [[undefined], [{ at: 60_000, current: true }], [{ at: 60_000, current: false }]],
  "history.before": [[1], [25]],
  "history.after": [[1], [3]],
  "history.sessionLane": [[""], ["3 runs · 2 prompts · 1 open problem"]],
  "history.merged": [[["10:00 Ran a", "10:01 Ran b"]], [Array.from({ length: 9 }, (_, i) => `10:0${i} Ran x`)]],
  "history.mark": [[[{ text: "10:00 Ran a — exit 1", problem: "open" }]], [[{ text: "10:00 Ran a", problem: "resolved" }]], [[{ text: "a", problem: null }, { text: "b", problem: null }]]],
  "history.hiddenLanes": [[1], [30]],
  "history.folded": [[3, ["Fix the parser", "Test the parser", "Ship it"]]],
  "history.lane": [["Fix the parser"]],
  "work.rowPhase": [[true, "implement", null], [false, "implement", "design-reviewed"]],
  "sessions.badge": [["terminal", { kind: "count", n: 2, alert: true }], ["work", { kind: "count", n: 1, alert: true }], ["history", { kind: "dot" }]],
  "requests.checked": [[{ confirmed: false, checkedAt: 0, computedAt: 0 }], [{ confirmed: true, checkedAt: 60_000, computedAt: 0 }], [{ confirmed: true, checkedAt: 0, computedAt: 0 }]],
  "history.chipLabels": [[{ moves: "Moves", reviews: "Reviews", runs: "Runs", prompts: "Prompts", problems: "Problems" }, ["moves", "reviews", "runs", "prompts", "problems"]]],
  "container.actions": [[[{ label: "Build", summary: "Builds the image.", why: undefined }, { label: "Start", summary: "Starts it.", why: "it runs" }]]],
  "agents.actsAs": [["the container credential", undefined], ["x", []], ["x", ["implementer"]]],
  "terminals.status": [["exit 1", undefined], ["failed", "no such file"], ["may still run", undefined], ["ending", undefined], ["starting", undefined]],
  "terminals.target": [["host"], ["container"]],
  "requests.target": [["host"], ["container"]],
  "requests.pinMode": [["base"], ["filed"]],
  "requests.chainState": [["pending"], ["approved"], ["finished"], ["stopped"], ["declined"], ["expired"], ["something_new"]],
  "requests.baseUnreached": [["the remote did not answer within 10 seconds"]],
  "requests.baseSaid": [[{ kind: "checking" }], [{ kind: "not_asked" }], [{ kind: "unreached", why: "the remote did not answer within 10 seconds" }], [{ kind: "unverified" }], [{ kind: "verified" }]],
  "design.sync": [["live", undefined], ["saving", undefined], ["retrying", "gone"], ["failed", "refused"], ["connecting", undefined]],
  "design.next": [[undefined], ["Another design"]],
  "design.restore": [[true], [false]],
  "design.rowCounts": [["12", undefined], [undefined, 1], ["<1", 3]],
  "workflows.contribute": [["dirty"], ["same"], ["ready"]],
  "workflows.stays": [[["reopened"]], [["reopened", "its owner went away"]]],
  "workflows.actsHere": [["you or coordinator"]],
  "workflows.changedFrom": [["you"]],
  "workflows.bundle": [[6]],
  "agents.lastActive": [[undefined], ["3m ago"]],
  "work.phase": [["implement", "design-reviewed"], ["review", null]],
  "work.end": [["landed"], ["cancelled"]],
  "sessions.endedAt": [["3h"]],
  "sessions.landedOn": [[1, "fleet/x"], [3, null]],
  "sessions.landedPr": [[87]],
  "sessions.landedBranches": [[[{ onto: "fleet/x", landed: 2, pr: 87 }, { onto: null, landed: 1, pr: null }]]],
  "workflows.strategyGraph": [["A written design goes straight to implementation."]],
  "workflows.graphPath": [["design → implement → review"]],
  "history.processes": [[3400, 3400], [2, 1], [3, 0], [0, 3]],
  "history.muted": [[null], [{ started: 3400, ended: 3400 }]],
  "history.event": [["Ran ./scripts/check.sh — exit 1 in 2m"], ["Task A moved to review."], ["Ran it — exit 1", "open"], ["Ran it — exit 1", "resolved"]],
  "sessions.name": [
    [{ rung: "task", uid: "t", title: "x", more: 2 }, "Write the parser"],
    [{ rung: "operator", name: "n" }, "n"],
    [{ rung: "work", onto: "fleet/batch", pr: 87, plan: { uid: "plan:p", title: "Sessions feedback" }, groups: 5, open: 2 }, "fleet/batch (PR #87) · 2 of 5 groups open", [{ onto: "fleet/old", landed: 3, pr: 80 }]],
    [{ rung: "work", onto: null, pr: null, plan: { uid: "plan:p", title: "Sessions feedback" }, groups: 2, open: 0 }, "Plan: Sessions feedback · 2 groups"],
  ],
  "container.imageId": [["sha256:0123456789abcdef"]],
  "container.source": [["0123456789abcdef"], [null]],
  "container.args": [["a1b2c3", "d4e5f6"], [null, "d4e5f6"]],
  "container.sectionDot": [["docker"], ["missing"], ["stopped"], ["verify"]],
  "app.setupDot": [["docker"], ["missing"], ["stopped"], ["verify"]],
  "code.status": [["A"], ["M"], ["D"], ["R", "src/old.rs"], ["C", "src/a.rs"], ["T"], ["I"], ["X"]],
  "code.base": [["0123456789abcdef0123456789abcdef01234567", true], ["0123456789abcdef0123456789abcdef01234567", false]],
  "code.layout": [[true], [false]],
  "code.link": [["outside"], ["missing"]],
  "code.masks": [[1], [10]],
  "code.unverified": [["git ls-remote failed"]],
  "code.changesFailed": [["jkb code changes failed (exit 1)"]],
  "full.name": [["Write the parser"]],
  "full.command": [["git push origin task/parser"]],
  "full.dir": [["/workspaces/jkb"]],
  "full.where": [["task:a", "/workspaces/jkb"], [null, "/w"]],
  "queue.moved": [["up", 2], ["down", 1], ["new", 0]],
  "queue.staleCount": [["added"], ["changed"], ["gone"], ["reordered"]],
  "workState.active": [["jkb-implementer in session 'fleet coordinator'", "14:02", true, 0], ["session 'x'", null, false, 2]],
  "workState.claimed": [["session 'fleet coordinator'", "2h"], ["claude-session:abc", null]],
  "workState.ended": [["session 'fleet coordinator'"]],
  "workState.sent": [["fleet coordinator", "5m"]],
  "workState.plan": [[2, 1, 5], [1, 0, 0]],
  "workState.of": [
    [{ state: "active", who: "session 'x'", since: "14:02", inCall: false, more: 0 }],
    [{ state: "claimed", holder: "session 'x'", idle: "3m", ended: false, sentTo: null, sentAgo: null }],
    [{ state: "claimed", holder: "session 'x'", idle: null, ended: true, sentTo: null, sentAgo: null }],
    [{ state: "claimed", holder: "session 'x'", idle: null, ended: false, sentTo: "y", sentAgo: "2m" }],
    [{ state: "waiting" }],
  ],
  "queue.kind": [["plan"], ["task"]],
  "queue.progress": [[1, 3], [0, 1]],
  "queue.facts": [[2, 1, 3, "on 2026-12-01"], [0, 0, 1, "at an unknown time"]],
  "queue.proposal": [["claude"]],
  "queue.diffMove": [["up", 2, 3], ["down", 1, 1], ["same", 0, 4]],
  "board.view": [["queue"], ["plans"], ["board"], ["list"]],
  "board.laneMore": [[1], [30]],
  "board.lane": [["step"], ["open_work"], ["no_plan"]],
  "plans.stages": [[[]], [["2 design", "1 implement"]]],
  "finished.button": [
    ["queue", false, 12, 0, 0, 0],
    ["plans", false, 1, 2, 3, 0],
    ["plans", true, 7, 0, 1, 0],
    ["board", false, 0, 0, 0, 0],
    ["list", true, 50, 0, 0, 0],
    ["work", false, 9, 0, 0, 4],
    ["work", true, 1, 0, 0, 1],
  ],
  "finished.stepsHidden": [[1], [3]],
  "board.column": [["design", true], ["systemic_review", true], ["landable", false], ["something_new", false]],
  "board.settled": [[3, 1], [1, 0]],
  "board.priority": [[1]],
  "board.claim": [["claude-session:abc"]],
  "board.next": [["systemic_reviewer"], ["implementer"]],
  "board.strategy": [["team"]],
  "board.refusedRole": [["this task's strategy does not let this caller (allowed: operator, coordinator)"], ["only the operator."]],
  "board.noEdge": [["designing", "ready to land", ["submit design", "cancel"]], ["landed", "designing", []]],
  "board.event": [["submit_design"], ["cancel"], ["something_new"]],
  "board.truncated": [[1], [30]],
  "board.stage": [["implement"], ["something_new"]],
  "board.holder": [[null], ["claude-session:abc"]],
  "sendTo.choice": [[[], 0, false, true], [["a", "b", "c", "d"], 2, true, false]],
  "execute.hover": [["Starts its work.", undefined], ["Starts its work.", { kind: "plan", inFlight: 2, waiting: 1 }]],
  "execute.wouldRefuse": [
    [{ kind: "active", who: "jkb-implementer in session 'fleet'" }],
    [{ kind: "claimed", holder: "session 'night'" }],
    [{ kind: "ended", holder: "session 'night'" }],
    [{ kind: "sent" }],
    [{ kind: "plan", inFlight: 1, waiting: 0 }],
    [{ kind: "session", name: "coordinator", since: "14:02", waiting: 2 }],
    [{ kind: "session", name: "coordinator", since: null, waiting: 0 }],
  ],
  "execute.confirmWaitingAlongside": [[["coordinator"]], [["a", "b"]]],
  "board.queueUnreadable": [["queue queue:jkb has unreadable metadata: expected value"], ["it broke."]],
  "sessions.running": [
    [[{ name: "jkb-implementer", task: "Fix the parser", started_ms: 0, last_active_ms: 60_000, live: true }], 120_000],
    [Array.from({ length: 20 }, (_, i) => ({ name: "jkb-designer", task: null, started_ms: null, last_active_ms: i * 60_000, live: false })), 200 * 3_600_000],
  ],
  "work.time": [[{ step: 0, touched: 60_000, claimed: 0 }], [{ step: null, touched: 60_000, claimed: null }], [{ step: 0, touched: null, claimed: null }]],
  "work.lag": [["designing"]],
  "work.onlyYou": [
    [["security", "cost"], [{ kind: "security", describe: "it touches security boundaries" }, { kind: "cost", describe: "it adds cost or infrastructure" }]],
    [["undeclared"], undefined],
    [["revisit", "flagged"], undefined],
  ],
  "work.youWhy": [
    [[], undefined],
    [["security"], [{ kind: "security", describe: "it touches security boundaries" }]],
  ],
  "agents.waitingWhy": [
    [[], undefined],
    [["undeclared"], undefined],
  ],
  "agents.waitingFrom": [["from this session"], ["from another session"], ["from no running session"]],
  "work.adopted": [["worktree-agent-ac51ef3292f04cb2e", "fleet/next"], ["worktree-agent-ab", null]],
  "work.inTrunk": [[91], [null]],
  "work.landingReason": [
    [{ kind: "landing_now", state: "running", since_ms: 0, for: "4 min" }],
    [{ kind: "landing_now", state: "pending", since_ms: 0 }],
    [{ kind: "slot_held", by_branch: "swarm-task/ui-gate", since_ms: 0, for: "2 h" }],
    [{ kind: "waits_on", task: { uid: "task:x", title: "Fix the ui gate" } }],
    [{ kind: "you" }],
    [{ kind: "review_not_clean", task: { uid: "task:x", title: "Fix the ui gate" }, round: 2 }],
    [{ kind: "next" }],
  ],
};

/** Every explanation the module can say, by key. */
function said() {
  const out = [];
  const walk = (node, key) => {
    if (typeof node === "string") out.push({ key, text: node });
    else if (typeof node === "function") {
      for (const args of SAMPLES[key] ?? [Array.from({ length: node.length }, (_, i) => (i === 0 ? "the thing" : 2))]) {
        const text = node(...args);
        assert.equal(typeof text, "string", `EXPLAIN.${key}(${JSON.stringify(args)})`);
        out.push({ key, text });
      }
    } else for (const [k, v] of Object.entries(node)) walk(v, key === "" ? k : `${key}.${k}`);
  };
  walk(EXPLAIN, "");
  for (const [label, text] of Object.entries(FACTS)) out.push({ key: `FACTS.${label}`, text });
  return out;
}

/**
 * jkb's own words that a newcomer cannot read, and that an explanation must say plainly instead: the
 * store's (uid, rung, registry, namespace, binding, changelog), the daemon's (op, topic, notify, jkb
 * serve), the workflow engine's (phase, toggle, attested, span, FSM) and the machine's (argv, hash,
 * worktree, daemon).
 */
const JARGON = /\b(?:uid|uids|rung|registry|namespaces?|bindings?|bound|changelog|ops?|topic|notify|jkb serve|phases?|toggles?|attest(?:ed|ation)?|spans?|FSM|argv|hash(?:es)?|worktrees?|daemon|tombstone|CRDT|Yjs|upsert)\b/i;

test("the explanations read plainly: no jkb jargon, a sentence or a few, and each one ends", () => {
  const all = said();
  assert.ok(all.length > 150, `${all.length} explanations said`);
  for (const { key, text } of all) {
    // A raw phase name is quoted when it is the thing explained ("jkb calls it \"implement\"").
    const words = text.replace(/"[^"]*"/g, "");
    assert.doesNotMatch(words, JARGON, `EXPLAIN.${key}: ${text}`);
    assert.ok(text.length > 10, `EXPLAIN.${key} says almost nothing`);
    if (key !== "container.actions" && key !== "history.chipLabels") assert.ok(text.length <= 420, `EXPLAIN.${key} is ${text.length} characters: keep it to a sentence or two`);
    assert.match(text.trim(), /[.!?)]$/, `EXPLAIN.${key} ends mid-sentence: ${text}`);
  }
  // The first case the design names, word for word.
  assert.equal(
    EXPLAIN.sessions.lastStep,
    "The last time this session or its agents moved a task, recorded a review, or filed a run request. Typing and tool calls in the terminal don't count.",
  );
  // A folded run of process starts and ends says how many, and why an older session has so many.
  assert.match(EXPLAIN.history.processes(3400, 3400), /process started 3,400 times and ended 3,400 times here.*Before 11 Dec 2026/);
  assert.match(EXPLAIN.history.processes(3, 0), /process started 3 times here,/);
  assert.equal(EXPLAIN.history.muted(null), EXPLAIN.history.fold);
  // Where a session's name came from (moved here from @jkb/core with the rest).
  assert.match(nameSource({ rung: "operator", name: "Parser work" }), /The name you gave this session/);
  assert.match(nameSource({ rung: "claude_title", title: "Fix the lexer" }), /Claude Code's own title/);
  assert.match(nameSource({ rung: "first_message", text: "please fix" }), /first line of your first message/);
  assert.match(nameSource({ rung: "task", uid: "t", title: "x", more: 2 }), /with 2 more/);
  assert.match(nameSource({ rung: "other", name: "newer" }), /newer jkb/);
});

test("\"last event\" is \"last recorded step\" everywhere", () => {
  for (const { file, text } of tsx) assert.doesNotMatch(text, /last events?\b/i, `${file} still says last event`);
  const area = tsx.find((s) => s.file === path.join("sessions", "TerminalArea.tsx")).text;
  assert.match(area, /<Explained text=\{EXPLAIN\.sessions\.lastStep\}>last recorded step<\/Explained>/);
});

// ---- the three looks ---------------------------------------------------------------------------------

const tokens = css.find((c) => c.file === "tokens.css").text;
const looks = css.find((c) => c.file === "looks.css").text;
const rule = (sheet, selector) => {
  const at = sheet.indexOf(`\n${selector} {`);
  assert.notEqual(at, -1, `${selector} has a rule`);
  return sheet.slice(at, sheet.indexOf("}", at));
};

test("the three looks are design tokens, and each class takes its look from them", () => {
  for (const [token, value] of [
    ["--look-link-line", "solid"],
    ["--look-link-cursor", "pointer"],
    ["--look-link-leaves", '" ↗"'],
    ["--look-explain-ink", "var(--ink-muted)"],
    ["--look-explain-line", "dotted"],
    ["--look-explain-cursor", "help"],
    ["--look-explain-delay", "400ms"],
    ["--look-button-frame", "var(--line-width) solid var(--line)"],
  ]) {
    assert.match(tokens, new RegExp(`\\s${token}: ${value.replace(/[()|]/g, "\\$&")};`), token);
  }
  const link = rule(looks, ".link");
  assert.match(link, /text-decoration-style: var\(--look-link-line\)/);
  assert.match(link, /cursor: var\(--look-link-cursor\)/);
  assert.match(rule(looks, ".link[data-leaves]::after"), /content: var\(--look-link-leaves\)/, "a link that leaves the tab ends in ↗");
  const explained = rule(looks, ".explained");
  assert.match(explained, /text-decoration-style: var\(--look-explain-line\)/);
  assert.match(explained, /text-decoration-color: var\(--look-explain-ink\)/);
  assert.match(explained, /cursor: var\(--look-explain-cursor\)/);
  const mark = rule(looks, ".explained-mark");
  assert.match(mark, /outline: var\(--hairline-width\) var\(--look-explain-line\) var\(--look-explain-ink\)/, "a glyph carries a dotted ring");
  assert.match(mark, /cursor: var\(--look-explain-cursor\)/);
  // One card, on the viewport: nothing about it is placed relative to the element it explains, so no
  // scrolling or clipping container can cut it off.
  const card = rule(looks, ".explain-card");
  assert.match(card, /position: fixed;/);
  assert.doesNotMatch(explained, /position:/, "an explained element is not the card's frame");
  assert.doesNotMatch(mark, /position:/);
  assert.doesNotMatch(looks.replace(/\/\*[\s\S]*?\*\//g, ""), /\.explained[^{}]*\.explain-card/, "no selector puts the card inside an explained element");
  // The description a screen reader reads is a `hidden` node: no box at all, so no stylesheet places
  // it (a positioned one escaped its scroller and grew a second scrollbar).
  for (const { file, text } of css) assert.doesNotMatch(text, /\.explain-text/, `${file} styles the hidden description`);
  // The delay the card waits is the token's.
  assert.equal(`${hover.EXPLAIN_DELAY_MS}ms`, /--look-explain-delay: (\d+ms);/.exec(tokens)[1]);
  assert.match(rule(css.find((c) => c.file === "design.css").text, ".bar-button"), /border: var\(--look-button-frame\)/, "a button has its frame");
  // No other sheet makes its own link, help cursor or hover card.
  for (const { file, text } of css) {
    if (file === "looks.css" || file === "tokens.css") continue;
    assert.doesNotMatch(text, /cursor: help/, `${file}: the help cursor is the explanation look's alone`);
    // A layout rule may place an explained element (`h2 > .explained`); its look and card are looks.css's.
    assert.doesNotMatch(text, /\.explain-card|\.explained(?:-mark)?:(?:hover|focus)|^\.explained(?:-mark)? \{/m, `${file}: the explanation look is looks.css's`);
    assert.doesNotMatch(text, /^(?:button\.link|\.link-button|\.work-link) \{/m, `${file}: a link of its own`);
    // Nothing makes an explained element a frame for something positioned in it.
    for (const m of text.replace(/\/\*[\s\S]*?\*\//g, "").matchAll(/([^{}]+)\{([^}]*)\}/g)) {
      if (/\.explained|\.explain-/.test(m[1])) assert.doesNotMatch(m[2], /position:/, `${file}: ${m[1].trim()} positions an explained element`);
    }
  }
});

test("only the explanation look opens a hover card: one card, at the root, for every explained element", async () => {
  // In the sources: `ExplainCard` draws the one card; nothing else draws a card or reacts to the
  // pointer resting on it.
  for (const { file, text } of sources) {
    if (file !== "ExplainCard.tsx") assert.doesNotMatch(text, /explain-card|role="tooltip"|"tooltip"/, `${file} draws a hover card of its own`);
    assert.doesNotMatch(text, /onMouseEnter=|onMouseOver=|onPointerEnter=|onPointerOver=/, `${file}: only the app's one card reacts to the pointer resting`);
  }
  const app = sources.find((s) => s.file === "App.tsx").text;
  assert.match(app, /<\/TerminalProvider>\s*<ExplainCard \/>\s*<\/>/, "the card is the root's last child, outside every pane");
  // Rendered: an explained element carries the look and its text (for aria-describedby), no card;
  // it takes the focus unless it sits in a control that takes it.
  const { html } = await load(
    path.join(renderer, "explain-render-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { Explained } from "./Explained";
     import { EXPLAIN } from "./explain";
     import { TargetBadge } from "./terminal/TerminalChrome";
     export const html = {
       text: renderToString(<Explained text={EXPLAIN.work.landed}>landed</Explained>),
       mark: renderToString(<Explained text={EXPLAIN.work.glyph} mark>●</Explained>),
       inTab: renderToString(<TargetBadge target="host" />),
       inBar: renderToString(<TargetBadge target="container" focusable />),
     };`,
  );
  assert.match(html.text, /^<span class="explained" tabindex="0" aria-describedby="([^"]+)">landed<span id="\1" class="explain-text" hidden="">Tasks that have finished, landed or cancelled/);
  assert.match(html.mark, /^<span class="explained explained-mark" tabindex="0" aria-describedby="([^"]+)">●<span id="\1" class="explain-text" hidden="">/);
  assert.match(html.inTab, /^<span class="explained" aria-describedby="([^"]+)"><span class="target-badge" data-target="host">host<\/span><span id="\1" class="explain-text" hidden="">[^<]*full access/);
  assert.match(html.inBar, /^<span class="explained" tabindex="0" aria-describedby=/);
  for (const h of Object.values(html)) assert.doesNotMatch(h, /explain-card/, "no element draws a card of its own");
});

/** A stand-in element: enough of the DOM for what the card reads (`hoverCard.ts`). */
function el(classes, children = []) {
  const node = {
    classes: new Set(classes.split(" ").filter((c) => c !== "")),
    children,
    textContent: "",
    parent: null,
    classList: { contains: (c) => node.classes.has(c) },
    matches: (sel) => sel === ".explained" && node.classes.has("explained"),
    closest: (sel) => (node.matches(sel) ? node : (node.parent?.closest(sel) ?? null)),
    querySelectorAll: (sel) => node.children.flatMap((c) => [...(c.matches(sel) ? [c] : []), ...c.querySelectorAll(sel)]),
  };
  for (const c of children) c.parent = node;
  return node;
}
const said_ = (text) => Object.assign(el("explain-text"), { textContent: text });
const explainedEl = (text, inner = []) => el("explained", [...inner, said_(text)]);

test("the card says one explained element's text on hover, and one card with all of a control's parts on focus", () => {
  const count = explainedEl("2 things wait on you.");
  const dot = explainedEl("A run failed.");
  const label = el("chip-name");
  const button = el("subtab", [label, count, dot]);
  // The pointer: the innermost explained element around what it is over, and only that one.
  assert.equal(hover.explainedAt(count.children[0]), count);
  assert.equal(hover.explainedAt(label), undefined, "plain text opens nothing");
  assert.equal(hover.textOf(count), "2 things wait on you.");
  const nested = explainedEl("inner.");
  const outer = explainedEl("outer.", [nested]);
  assert.equal(hover.explainedAt(nested.children[0]), nested, "the innermost wins, never two");
  assert.equal(hover.textOf(outer), "outer.", "an element's own text, not its parts'");
  // The keyboard: an explained element's own text; a control's focus, ONE card with each part, in order.
  assert.equal(hover.focusText(count), "2 things wait on you.");
  assert.equal(hover.focusText(button), "2 things wait on you. A run failed.");
  assert.equal(hover.focusText(el("bar-button", [label])), undefined, "a control with nothing explained opens nothing");
});

test("the pointer leaving the window closes the card", () => {
  assert.equal(hover.leftWindow({ relatedTarget: null }), true, "moved onto nothing: out of the window");
  assert.equal(hover.leftWindow({ relatedTarget: {} }), false, "moved onto another element");
  const card = sources.find((s) => s.file === "ExplainCard.tsx").text;
  assert.match(card, /const onOut = \(e: PointerEvent\): void => \{\s*if \(leftWindow\(e\)\) close\(\);/);
  assert.match(card, /document\.addEventListener\("pointerout", onOut\);/);
  assert.match(card, /document\.removeEventListener\("pointerout", onOut\);/);
});

/**
 * The classes that cut their text with an ellipsis (`text-overflow`), read from the stylesheets: an
 * ellipsis works only on the flex item itself, so such a class goes on the explained element.
 */
const ELLIPSIS = new Set(
  css.flatMap(({ text }) =>
    [...text.replace(/\/\*[\s\S]*?\*\//g, "").matchAll(/([^{}]+)\{([^}]*)\}/g)]
      .filter((m) => /text-overflow/.test(m[2]))
      .flatMap((m) => m[1].split(","))
      .map((sel) => /\.([\w-]+)\s*$/.exec(sel.trim())?.[1])
      .filter((c) => c !== undefined),
  ),
);

test("a name cut short is the explained element itself, never a span nested inside one", () => {
  for (const c of ["chip-name", "prompt-title", "terminal-title", "session-name", "task-title", "finished-title", "task-link"]) assert.ok(ELLIPSIS.has(c), `${c} cuts with an ellipsis`);
  let wrapped = 0;
  for (const { file, text } of tsx) {
    for (const m of text.matchAll(/<Explained\b/g)) {
      // The opening tag's end: the first ">" outside braces.
      let depth = 0;
      let end = m.index;
      for (; end < text.length; end++) {
        if (text[end] === "{") depth++;
        else if (text[end] === "}") depth--;
        else if (text[end] === ">" && depth === 0) break;
      }
      if (text[end - 1] === "/") continue;
      wrapped++;
      const child = /^\s*<(\w+)\b([^>]*)>/.exec(text.slice(end + 1));
      const classes = child === null ? [] : (/className="([^"]+)"/.exec(child[2])?.[1].split(" ") ?? []);
      for (const c of classes) assert.ok(!ELLIPSIS.has(c), `${file}: .${c} cuts with an ellipsis inside an explained wrapper; give it to Explained as className`);
    }
  }
  assert.ok(wrapped > 60, `${wrapped} explained elements read`);
  // The run request's command is the explained element too: `code`, as the stylesheet cuts it.
  const pane = sources.find((s) => s.file === path.join("executions", "RequestsPane.tsx")).text;
  assert.match(pane, /<p className="request-command">\s*<Explained as="code" /);
});

test("the card stands under what it explains, above it when there is no room below, and inside the window", () => {
  const view = { width: 1000, height: 800 };
  const size = { width: 300, height: 60 };
  const box = (left, top, height = 16) => ({ left, top, right: left + 50, bottom: top + height });
  assert.deepEqual(hover.placeCard(box(100, 100), size, view), { left: 100, top: 116 + hover.CARD_GAP }, "under it");
  assert.deepEqual(hover.placeCard(box(100, 760), size, view), { left: 100, top: 760 - hover.CARD_GAP - 60 }, "above it at the bottom");
  assert.equal(hover.placeCard(box(900, 100), size, view).left, 1000 - hover.CARD_MARGIN - 300, "kept inside on the right");
  assert.equal(hover.placeCard(box(-20, 100), size, view).left, hover.CARD_MARGIN, "and on the left");
  const tall = { width: 300, height: 790 };
  const t = hover.placeCard(box(10, 400), tall, view);
  assert.ok(t.top >= 0 && t.top + 790 <= 800, "a card taller than either side still stays in the window");
});

test("a multi-line explanation stands its card beside the line under the pointer, over neither the paragraph nor the heading after it", () => {
  // Operator screenshot 2026-12-18: the Work tab's landed paragraph's card stood under the whole
  // paragraph, over the next heading; under the hovered line it then covered the paragraph's own
  // later lines (the Tasks tab pass, point 5).
  const view = { width: 1000, height: 800 };
  const size = { width: 300, height: 60 };
  const line = (top) => ({ left: 100, top, right: 600, bottom: top + 16 });
  const lines = [line(100), line(116), line(132)];
  const whole = { left: 100, top: 100, right: 600, bottom: 148 };
  assert.deepEqual(
    hover.placeCard(whole, size, view, { lines, pointer: { x: 200, y: 105 } }),
    { left: 600 + hover.CARD_GAP, top: 100 },
    "to the right of the paragraph, level with line 1",
  );
  assert.equal(hover.placeCard(whole, size, view, { lines, pointer: { x: 200, y: 140 } }).top, 132, "the pointer on line 3: level with it");
  assert.equal(hover.placeCard(whole, size, view, { lines }).top, 100, "on focus, the first line");
  assert.equal(hover.placeCard(whole, size, view, { lines, pointer: { x: 0, y: 123 } }).top, 116, "between lines: the nearest");
  const wide = { left: 8, top: 100, right: 992, bottom: 148 };
  assert.equal(hover.placeCard(wide, size, view, { lines: [{ ...wide, bottom: 116 }, { ...wide, top: 116 }] }).top, 148 + hover.CARD_GAP, "no room beside: under the whole paragraph");
  const one = { left: 100, top: 100, right: 300, bottom: 116 };
  assert.deepEqual(hover.placeCard(one, size, view, { lines: [one], pointer: { x: 150, y: 108 } }), hover.placeCard(one, size, view), "one line places as before");
  const card = fs.readFileSync(path.join(renderer, "ExplainCard.tsx"), "utf8");
  assert.match(card, /getClientRects\(\)/, "the card is handed the anchor's line boxes");
});

test("a hover card never covers what it explains, wherever that is in the window", () => {
  const view = { width: 1200, height: 800 };
  const overlaps = (a, b) => a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
  let seed = 7;
  const rnd = (n) => {
    seed = (seed * 1103515245 + 12345) % 2147483648;
    return seed % n;
  };
  for (let i = 0; i < 2000; i++) {
    const w = 10 + rnd(500);
    const h = 12 + rnd(120);
    const left = rnd(view.width - w);
    const top = rnd(view.height - h);
    const anchor = { left, top, right: left + w, bottom: top + h };
    const size = { width: 120 + rnd(240), height: 30 + rnd(150) };
    const lineCount = h > 32 ? 2 + rnd(3) : 1;
    const lines = Array.from({ length: lineCount }, (_, k) => ({ left, top: top + (k * h) / lineCount, right: left + w, bottom: top + ((k + 1) * h) / lineCount }));
    const at = hover.placeCard(anchor, size, view, { lines, pointer: { x: left + 1, y: top + 1 } });
    const card = { left: at.left, top: at.top, right: at.left + size.width, bottom: at.top + size.height };
    // Whenever any side has room, the card takes it: it then never covers the anchor.
    const room =
      anchor.bottom + hover.CARD_GAP + size.height <= view.height - hover.CARD_MARGIN ||
      anchor.top - hover.CARD_GAP - size.height >= hover.CARD_MARGIN ||
      anchor.right + hover.CARD_GAP + size.width <= view.width - hover.CARD_MARGIN ||
      anchor.left - hover.CARD_GAP - size.width >= hover.CARD_MARGIN;
    if (room) assert.ok(!overlaps(card, anchor), `card ${JSON.stringify(card)} over its anchor ${JSON.stringify(anchor)}`);
    assert.ok(card.left >= 0 && card.right <= view.width && card.top >= 0 && card.bottom <= view.height, "inside the window");
  }
});

// ---- no native tooltips ---------------------------------------------------------------------------------

/**
 * The native tooltips kept, each for a reason the design gives:
 * - *Back*'s names where it returns ("Back to *Fix argv root*"): the shell design's Back section says
 *   its tooltip names the place, and a button opens no hover card of ours;
 * - the connection status's says where jkb was asked and why it failed: the only place that detail
 *   is shown, read by the smoke test when jkb is unreachable.
 */
const TITLE_ALLOWED = new Set(["App.tsx: button", "DaemonStatus.tsx: button"]);

test("no native title tooltip is left in the renderer, but the allowlisted two", () => {
  const found = [];
  for (const { file, text } of tsx) {
    for (const m of text.matchAll(/\stitle=/g)) {
      const tag = /<([A-Za-z][\w.]*)[^<]*$/.exec(text.slice(0, m.index))?.[1];
      // A component's own `title` prop (ConfirmEnd's, a panel's heading) is not an HTML attribute.
      if (tag === undefined || /^[A-Z]/.test(tag)) continue;
      found.push(`${file}: ${tag}`);
    }
    assert.doesNotMatch(text, /<title>/, `${file}: an SVG <title> is a native tooltip too`);
  }
  // The editor builds some of its DOM itself: no title set there either.
  for (const { file, text } of sources) {
    assert.doesNotMatch(text, /\b(?:el|button|dom|node|span|div|marker)\.title\s*=|setAttribute\(\s*["']title["']/, `${file} sets a native tooltip`);
  }
  assert.deepEqual(found.filter((f) => !TITLE_ALLOWED.has(f)), [], "a native tooltip opens on hover with no explanation look");
  assert.deepEqual(new Set(found), TITLE_ALLOWED, "the allowlist is exactly what is left");
});

test("Execute's hover says a session is already running the plan, before the click", () => {
  assert.equal(
    EXPLAIN.execute.wouldRefuse({ kind: "session", name: "X", since: "14:02", waiting: 3 }),
    "A session is already running this milestone: session 'X', since 14:02. Open it or send it work instead. Execute starts a second one only for the 3 tasks nobody holds, after you confirm.",
  );
  assert.equal(
    EXPLAIN.execute.wouldRefuse({ kind: "session", name: "X", since: null, waiting: 0 }),
    "A session is already running this milestone: session 'X'. Open it or send it work instead.",
    "with nothing waiting, it promises no waiting-only start",
  );
  assert.match(EXPLAIN.execute.hover("Starts its work.", { kind: "session", name: "X", since: null, waiting: 1 }), /^Starts its work\. A session is already running this milestone: session 'X'\. .*only for the 1 task nobody holds/);
  assert.match(EXPLAIN.execute.confirmWaitingAlongside(["X"]), /alongside session 'X', which is already running this work/);
});
