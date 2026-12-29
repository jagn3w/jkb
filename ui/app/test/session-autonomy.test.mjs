//! A session's *Work autonomously* switch (the Sessions design, "jkb nudges an idle session"): the op
//! it sends, the answer it decodes, why it is disabled for a session jkb cannot reach, the state and
//! its reason on the header line, and the wiring: a field of the Settings page, saved with the rest.
//
// Bundled with esbuild and rendered to a string with react-dom/server, as in approved.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-autonomy-"));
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
const core = await load(path.join(here, "..", "..", "core", "src", "index.ts"));
const a = await load(path.join(src, "sessions", "autonomy.ts"));
const ex = await load(path.join(src, "explain.ts"));

const S = "5b0a2f3e-0000-4000-8000-00000000000b";
const watch = (over = {}) => ({
  on: true,
  state: "watching",
  settings: { repo: "jkb", idle_after_ms: 15 * 60_000 },
  since: 1,
  why: "idle 6 of 15 minutes",
  next_at: 2,
  last_nudge_ms: null,
  nudges_today: 0,
  inbox: true,
  ...over,
});

test("the op: a read without `on`, on with the checkout's repo and the idle time, off with neither", () => {
  assert.deepEqual(core.sessionAutonomyOp(S), { op: "session.autonomy", session: S });
  assert.deepEqual(core.sessionAutonomyOp(S, true, "jkb", 20), { op: "session.autonomy", session: S, on: true, repo: "jkb", idle_after_min: 20 });
  assert.deepEqual(core.sessionAutonomyOp(S, true, null, 15), { op: "session.autonomy", session: S, on: true, idle_after_min: 15 });
  assert.deepEqual(core.sessionAutonomyOp(S, false, "jkb", 20), { op: "session.autonomy", session: S, on: false });
});

test("the answer decodes, and an off switch from an older shape reads as off with no inbox", () => {
  const ok = core.decodeSessionAutonomy({ ok: true, value: { result: "session_autonomy", session: S, watch: watch() } });
  assert.ok(ok.ok);
  assert.equal(ok.value.repo, "jkb");
  assert.equal(ok.value.idle_after_ms, 15 * 60_000);
  assert.equal(ok.value.why, "idle 6 of 15 minutes");
  const off = core.decodeAutonomyWatch({ on: false, state: "off" });
  assert.deepEqual([off.on, off.inbox, off.repo, off.nudges_today], [false, false, null, 0]);
  assert.equal(core.decodeSessionAutonomy({ ok: true, value: { result: "applied" } }).ok, false);
  assert.equal(core.decodeAutonomyWatch({ on: "yes", state: "off" }), undefined);
});

test("a session jkb cannot reach has its switch disabled, with the reason; one that is on can always be switched off", () => {
  assert.equal(a.autonomyDisabled(watch({ on: false, state: "off", inbox: false, why: null }), true), ex.EXPLAIN.sessions.autonomyNoInbox);
  assert.match(ex.EXPLAIN.sessions.autonomyNoInbox, /host/);
  assert.equal(a.autonomyDisabled(watch({ on: false, state: "off", inbox: true, why: null }), true), undefined);
  assert.equal(a.autonomyDisabled(watch({ inbox: false, why: "no inbox jkb can reach: host session" }), true), undefined, "on: off is allowed");
  assert.match(a.autonomyDisabled(null, true), /older/);
  assert.match(a.autonomyDisabled(watch(), false), /jkb serve/);
  assert.equal(a.clampIdle(2), 5);
  assert.equal(a.clampIdle(999), 240);
  assert.equal(a.clampIdle(Number.NaN), 5);
  assert.equal(a.clampIdle(20.4), 20);
});

test("the header line shows the switch's state with its reason on hover; off shows nothing", async () => {
  const { render } = await load(
    path.join(src, "autonomy-header-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { SessionHeader } from "./tabs/SessionsTab";
     export const render = (f) => renderToString(<SessionHeader row={f.row} card={f.card} name="Parser work" need={undefined} count={0} onRole={() => {}} onAutonomy={async () => undefined} />).replaceAll("<!-- -->", "");`,
  );
  const card = (autonomy) => ({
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
    autonomy,
  });
  const row = { session: S, live: true, holders: [], cwd: "/w", startedAt: 1, seenAt: 2, endedAt: null, endReason: null, notify: null, needsInput: false, prompt: null };
  globalThis.window = { jkb: {}, localStorage: { getItem: () => null, setItem: () => {} } };
  try {
    const on = render({ row, card: card(core.decodeAutonomyWatch(watch())) });
    assert.match(on, /data-autonomy="watching"/);
    assert.match(on, />autonomous</);
    assert.match(on, /Not now: idle 6 of 15 minutes\./, "the reason, in plain words, on hover");
    const nudged = render({ row, card: card(core.decodeAutonomyWatch(watch({ state: "nudged", last_nudge_ms: Date.now() - 3 * 60_000, why: "nudged 3 minutes ago" }))) });
    assert.match(nudged, /autonomous · reminded 3 min ago/);
    const off = render({ row, card: card(core.decodeAutonomyWatch(watch({ on: false, state: "off", settings: null, why: null }))) });
    assert.doesNotMatch(off, /data-autonomy/);
  } finally {
    delete globalThis.window;
  }
});

test("the switch is a Settings field, saved with the rest; the header's ⋯ menu opens Settings and switches nothing", () => {
  const tab = read("tabs", "SessionsTab.tsx");
  const header = tab.slice(tab.indexOf("export function SessionHeader"), tab.indexOf("export function TerminalHeader"));
  const menu = header.slice(header.indexOf('className="session-menu"'));
  assert.doesNotMatch(menu, /Work autonomously|menuitemcheckbox|type="number"/, "no switch, no idle input in the menu");
  assert.match(menu, /role="menuitem"[\s\S]*?onSettings\?\.\(\);[\s\S]*?Settings…/, "Settings… opens the Settings sub-tab");
  assert.doesNotMatch(tab, /sessionAutonomyOp|onAutonomy/, "the tab calls no session.autonomy of its own");
  assert.match(tab, /onSettings=\{\(\) => nav\.openSession\(row\.session, \{ sub: "settings" \}\)\}/);
  // The header still says where the switch stands.
  assert.match(header, /data-autonomy=\{watch\.state\}/);
  // Settings carries it, and only Apply writes it, with the checkout's repo.
  const settings = read("sessions", "settings.ts");
  assert.match(settings, /decodeSessionAutonomy\(await call\(sessionAutonomyOp\(session, c\.to\.on, repo, c\.to\.idleMin\)\)\)/);
  assert.match(read("sessions", "SettingsPage.tsx"), /applyChanges\(session, review\.changes, card\.repo \?\? null, op\)/);
  // Not in Decisions, Agents, nor the Work sub-tab.
  for (const page of ["DecisionsPage.tsx", "AgentsPage.tsx", "WorkPage.tsx"]) assert.doesNotMatch(read("sessions", page), /session\.autonomy|sessionAutonomyOp/, page);
});

test("History words a reminder and each switch change plainly", async () => {
  const j = await load(path.join(here, "..", "..", "core", "src", "journal.ts"));
  assert.match(j.autonomyWords({ event: "nudge", detail: "nudge-3 · idle 22 minutes, 4 ready" }), /^jkb reminded the session to keep working: it sat idle with ready work \(nudge-3/);
  assert.equal(j.autonomyWords({ event: "autonomy_off", detail: "" }), "Work autonomously switched off");
  assert.match(j.autonomyWords({ event: "autonomy_on", detail: "repo jkb · idle after 15 minutes" }), /^Work autonomously switched on \(repo jkb/);
  const rows = j.journalRows(
    [{ at_ms: 5, source: "autonomy", id: 2, task: null, event: "nudge", from: null, to: null, actor: "jkb", role: null, reason: null, detail: "nudge-1 · idle 16 minutes, 1 ready", refused: false, argv: null, outcome: null, exit: null, duration_ms: null, design: null, subject: null, quote: null, processes: null }],
    new Map(),
  );
  assert.equal(rows.length, 1);
  assert.match(j.rowText(rows[0]), /jkb reminded the session/);
});
