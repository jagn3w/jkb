//! A session's *Settings* (the Sessions tab design, "Settings change only on an explicit Save"): the
//! draft and what it would change, the refusal checked before any call, the review's words, Apply's
//! order and where it stops, and source checks that nothing writes on select — only Apply does.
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
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-settings-"));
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
const st = await load(path.join(src, "sessions", "settings.ts"));

const S = "5b0a2f3e-0000-4000-8000-00000000000c";
const saved = (over = {}) => ({ strategy: null, repos: ["jkb"], gate: "local", autonomy: { on: false, idleMin: 15 }, ...over });
const kinds = (changes) => changes.map((c) => c.kind);

test("what jkb holds: the card's strategy and scope, the gate read, autonomy with its idle time while on", () => {
  const watch = { on: true, state: "watching", repo: "jkb", idle_after_ms: 20 * 60_000 };
  assert.deepEqual(st.savedSettings({ strategy: "autonomous", grant: { repos: ["jkb", "site"] }, repo: "jkb", autonomy: watch }, "ci", ["jkb", "site"]), {
    strategy: "autonomous",
    repos: ["jkb", "site"],
    gate: "ci",
    autonomy: { on: true, idleMin: 20 },
  });
  assert.deepEqual(st.savedSettings({ strategy: null, grant: null, repo: "jkb", autonomy: null }, "local", ["jkb"]), saved(), "an older jkb's card: off, the default idle time");
});

test("changesOf: an untouched draft changes nothing, and a field set back to what jkb holds is no change", () => {
  assert.deepEqual(st.changesOf(saved(), {}), []);
  assert.deepEqual(st.changesOf(saved(), { strategy: null, gate: "local", repos: ["jkb"], autonomy: { on: false, idleMin: 15 } }), []);
  assert.deepEqual(st.changesOf(saved({ strategy: "x", repos: ["a", "b"] }), { repos: ["b", "a"] }), [], "the same repositories in another order");
  assert.deepEqual(st.changesOf(saved(), { autonomy: { on: false, idleMin: 40 } }), [], "switched off, the idle time is no setting");
});

test("changesOf: a strategy with its repositories is one change; the repositories alone, with the same strategy, are their own", () => {
  assert.deepEqual(st.changesOf(saved(), { strategy: "autonomous", repos: ["jkb", "site"] }), [
    { kind: "strategy", from: null, to: "autonomous", repos: ["jkb", "site"] },
  ]);
  // The case the old picker could not save: narrowing or widening where the current strategy applies.
  assert.deepEqual(st.changesOf(saved({ strategy: "autonomous" }), { repos: ["jkb", "site"] }), [
    { kind: "repos", strategy: "autonomous", from: ["jkb"], to: ["jkb", "site"] },
  ]);
  assert.deepEqual(st.changesOf(saved({ strategy: "autonomous" }), { strategy: null }), [{ kind: "strategy", from: "autonomous", to: null, repos: [] }], "the app default names none");
  assert.deepEqual(st.changesOf(saved(), { repos: ["site"] }), [], "the app default takes no repositories, so they alone change nothing");
  assert.deepEqual(
    kinds(st.changesOf(saved(), { autonomy: { on: true, idleMin: 15 }, gate: "ci", strategy: "coordinated" })),
    ["strategy", "gate", "autonomy"],
    "in the order Apply calls them",
  );
  assert.deepEqual(kinds(st.changesOf(saved({ autonomy: { on: true, idleMin: 15 } }), { autonomy: { on: true, idleMin: 30 } })), ["autonomy"], "on, a new idle time is a change");
});

test("a card read while editing updates every field the draft did not touch, and never one it did", () => {
  const before = saved();
  const after = saved({ strategy: "coordinated", gate: "ci" });
  assert.equal(st.shownSettings(after, { autonomy: { on: true, idleMin: 15 } }).strategy, "coordinated", "a draft that touched only autonomy shows the new saved strategy");
  assert.equal(st.shownSettings(after, { strategy: "autonomous" }).strategy, "autonomous", "a draft that touched the strategy wins");
  assert.equal(st.shownSettings(after, { strategy: "autonomous" }).gate, "ci");
  assert.deepEqual(kinds(st.changesOf(after, { strategy: "coordinated" })), [], "a draft jkb has caught up with changes nothing");
  assert.deepEqual(kinds(st.changesOf(before, { strategy: "coordinated" })), ["strategy"]);
});

test("saveRefusal: a strategy other than the app default needs a repository; the app default needs none", () => {
  assert.equal(st.saveRefusal({ strategy: "autonomous", repos: [] }), "Choose at least one repository this strategy applies in.");
  assert.equal(st.saveRefusal({ strategy: "autonomous", repos: ["jkb"] }), undefined);
  assert.equal(st.saveRefusal({ strategy: null, repos: [] }), undefined);
});

test("the review names the session, each change from → to, the repositories, and the tasks that would stop waiting on you", () => {
  const widens = [
    { uid: "a", title: "Fix the parser", phase: "design_review", now: "operator", after: "coordinator" },
    { uid: "b", title: "Ship the lexer", phase: "landable", now: "operator", after: "coordinator" },
    { uid: "c", title: "C", phase: "implement", now: "implementer", after: "implementer" },
  ];
  const changes = st.changesOf(saved(), { strategy: "autonomous", repos: ["jkb", "site"], gate: "ci", autonomy: { on: true, idleMin: 20 } });
  const words = st.confirmWords("Parser work", changes, widens, "design-reviewed");
  const [head, strategy, gate, autonomy, ...rest] = words.split("\n\n");
  assert.equal(head, "Change these settings of session Parser work?");
  assert.equal(rest.length, 0, "one paragraph per change");
  assert.match(strategy, /^Strategy: the app default \(design-reviewed\) → autonomous\./);
  assert.match(strategy, /in jkb, site\./);
  assert.match(strategy, /2 tasks waiting on you now would stop waiting: Fix the parser; Ship the lexer\./);
  assert.doesNotMatch(strategy, /\bC\b\./, "a task that waited on no one is not named");
  assert.match(gate, /^How landings are checked: the whole check, before every landing → the quick check now, the full set on CI\./);
  assert.ok(gate.includes(st.GATE_CI_WORDS), "moving to CI says what that means");
  assert.match(autonomy, /^Work autonomously: off → on, after 20 idle minutes\./);
  assert.match(autonomy, /20 minutes/);
  // Only what changes is named.
  const one = st.confirmWords("Parser work", st.changesOf(saved({ strategy: "autonomous" }), { repos: ["site"] }), [], "design-reviewed");
  assert.match(one, /Applies in: jkb → site\./);
  assert.match(one, /No task waiting on you now would stop waiting\./);
  assert.doesNotMatch(one, /How landings|Work autonomously|Strategy:/);
  const back = st.confirmWords("Parser work", st.changesOf(saved({ gate: "ci" }), { gate: "local" }), [], "design-reviewed");
  assert.doesNotMatch(back, /pauses/, "back to the whole check says nothing of CI");
  const dflt = st.confirmWords("Parser work", st.changesOf(saved({ strategy: "autonomous" }), { strategy: null }), [], "design-reviewed");
  assert.match(dflt, /Strategy: autonomous → the app default \(design-reviewed\)\./);
});

test("the preview asks jkb about the strategy or its repositories, and nothing when neither changes", () => {
  assert.deepEqual(st.previewOf(S, st.changesOf(saved(), { strategy: "autonomous" })), { op: "session.strategy", session: S, strategy: "autonomous", repos: ["jkb"], preview: true });
  assert.deepEqual(st.previewOf(S, st.changesOf(saved({ strategy: "x" }), { repos: ["a"] })), { op: "session.strategy", session: S, strategy: "x", repos: ["a"], preview: true });
  assert.equal(st.previewOf(S, st.changesOf(saved(), { gate: "ci" })), undefined);
});

test("Apply calls the ops in order, stops at the first refusal, and leaves the refused and later fields drafted", async () => {
  const ok = {
    "session.strategy": { result: "session_strategy", strategy: "autonomous", repos: ["jkb"], applied: true, widens: [], known: ["jkb"] },
    "session.gate.set": { result: "session_gate", gate: "ci" },
    "session.autonomy": { result: "session_autonomy", session: S, watch: { on: true, state: "watching", why: null, since: 1, next_at: null, last_nudge_ms: null, settings: { repo: "jkb", idle_after_ms: 1_200_000 } } },
  };
  const draft = { strategy: "autonomous", gate: "ci", autonomy: { on: true, idleMin: 20 } };
  const changes = st.changesOf(saved(), draft);
  const calls = [];
  const stub = (refuse) => async (req) => {
    calls.push(req);
    return req.op === refuse ? { ok: false, error: { code: "forbidden", message: "only the operator may" } } : { ok: true, value: ok[req.op] };
  };
  const all = await st.applyChanges(S, changes, "jkb", stub(undefined));
  assert.deepEqual(all, { applied: ["strategy", "gate", "autonomy"] });
  assert.deepEqual(
    calls.map((c) => c.op),
    ["session.strategy", "session.gate.set", "session.autonomy"],
  );
  assert.equal(calls[0].preview, false, "Apply writes: no preview");
  assert.deepEqual(calls[2], { op: "session.autonomy", session: S, on: true, repo: "jkb", idle_after_min: 20 });
  assert.deepEqual(st.withoutApplied(draft, all.applied), {}, "everything applied: the draft is empty");
  calls.length = 0;
  const part = await st.applyChanges(S, changes, "jkb", stub("session.gate.set"));
  assert.deepEqual(part, { applied: ["strategy"], refused: { kind: "gate", message: "only the operator may" } });
  assert.deepEqual(calls.map((c) => c.op), ["session.strategy", "session.gate.set"], "nothing after the refusal is called");
  assert.deepEqual(st.withoutApplied(draft, part.applied), { gate: "ci", autonomy: { on: true, idleMin: 20 } }, "what did not apply is still a draft");
  assert.deepEqual(st.withoutApplied({ strategy: "x", repos: ["a"] }, ["strategy"]), {}, "the strategy's repositories go with it");
});

test("nothing writes on select: in Settings only Apply calls applyChanges, and only applyChanges writes", () => {
  const page = read("sessions", "SettingsPage.tsx");
  assert.doesNotMatch(page, /sessionStrategyOp\([^)]*false\)/, "no strategy write in the page");
  assert.doesNotMatch(page, /sessionGateOp\(session, /, "no gate write in the page");
  assert.doesNotMatch(page, /sessionAutonomyOp|window\.confirm/, "no autonomy write, and no native confirm");
  assert.equal(page.match(/applyChanges\(/g)?.length, 1, "one call");
  const apply = page.slice(page.indexOf("const apply = async"), page.indexOf("const cancel ="));
  assert.match(apply, /applyChanges\(session, review\.changes/, "and it is the Apply handler's");
  assert.match(page, /data-apply="true"[^>]*onClick=\{\(\) => void apply\(\)\}/, "which only the review's Apply button calls");
  // Save… checks the refusal, then the preview, then shows the review: never a write.
  const save = page.slice(page.indexOf("const save = async"), page.indexOf("const apply = async"));
  const refusal = save.indexOf("saveRefusal(shown)");
  const preview = save.indexOf("previewOf(session, changes)");
  const review = save.indexOf("setReview({ changes, widens })");
  assert.ok(refusal > 0 && preview > refusal && review > preview, "refusal, then preview, then the review");
  assert.doesNotMatch(save, /applyChanges/);
  // Every control's onChange only drafts: the choosers hand the value up, the page touches the draft.
  const handlers = [...page.matchAll(/onChange=\{([^}]*(?:\{[^}]*\}[^}]*)*)\}/g)].map((m) => m[1]);
  assert.ok(handlers.length >= 8, `found ${handlers.length} onChange handlers`);
  for (const h of handlers) assert.match(h, /^\(?\w*\)? => (onChange|toggle|touch)\(/, `an onChange that does more than draft: ${h}`);
  assert.match(page, /const touch = \(patch: SettingsDraft\): void => setDraft\(\(d\) => \(\{ \.\.\.d, \.\.\.patch \}\)\);/);
  assert.match(page, /const toggle = \(repo: string, on: boolean\): void => onChange\(/);
  // In settings.ts, the ops that write are called only from applyChanges.
  const pure = read("sessions", "settings.ts");
  const body = pure.slice(pure.indexOf("export async function applyChanges"));
  const outside = pure.slice(0, pure.indexOf("export async function applyChanges"));
  assert.doesNotMatch(outside, /sessionStrategyOp\([^)]*false\)|sessionGateOp\(|sessionAutonomyOp\(/);
  assert.match(outside, /sessionStrategyOp\(session, c\.to, c\.repos, true\)/, "the preview, which writes nothing");
  for (const call of ["sessionStrategyOp(session, c.to, c.repos, false)", "sessionGateOp(session, c.to)", "sessionAutonomyOp(session, c.to.on, repo, c.to.idleMin)"]) assert.ok(body.includes(call), call);
});

test("the Settings page renders its four fields with nothing drafted, and Decisions links to it", async () => {
  const { render } = await load(
    path.join(src, "settings-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { SettingsPage } from "./sessions/SettingsPage";
     export const render = (card, listing) => renderToString(<SettingsPage card={card} name="Parser work" onChanged={async () => {}} strategies={listing} />).replaceAll("<!-- -->", "");`,
  );
  const toggles = (approves) => [
    { name: "approves_design", label: "approves designs", roles: approves, phases: [] },
    { name: "lands", label: "lands", roles: ["operator"], phases: [] },
  ];
  const listing = {
    default: "design-reviewed",
    strategies: [
      { name: "design-reviewed", preset: true, describe: "The operator approves each design.", toggles: toggles(["operator"]) },
      { name: "coordinated", preset: true, describe: "The coordinator may approve designs.", toggles: toggles(["operator", "coordinator"]) },
    ],
  };
  const card = (over = {}) => ({
    summary: { session: S, state: "live", cwd: "/w", started_at_ms: 1, ended_at_ms: null, claims: 0, last_event_ms: null, stalled: false, stalled_for_ms: null },
    name: { rung: "operator", name: "Parser work" },
    branch: null,
    repo: "jkb",
    prompt: null,
    strategy: null,
    grant: null,
    process_started_ms: 1,
    holds: [],
    agents: [],
    approved: [],
    autonomy: { on: false, state: "off", repo: null, idle_after_ms: null, since: null, why: null, next_at: null, last_nudge_ms: null, nudges_today: 0, inbox: false },
    ...over,
  });
  globalThis.window = { jkb: {}, localStorage: { getItem: () => null, setItem: () => {} } };
  try {
    const html = render(card(), listing);
    assert.match(html, /data-strategy="design-reviewed" data-checked="true"/, "following the app default, its entry is checked");
    assert.match(html, /<fieldset class="session-strategy-scope" disabled="" aria-label="Repositories it applies in">/, "the app default names no repository");
    assert.match(html, /The app default applies wherever/);
    assert.match(html, /Reading how this session&#x27;s landings are checked…/);
    assert.match(html, /<fieldset class="session-autonomy-setting" disabled="" aria-label="Work autonomously">/, "no inbox: the switch is disabled");
    assert.match(html, /jkb can only remind a session through its inbox/, "and says why");
    assert.doesNotMatch(html, /Save…|Cancel|Review the changes/, "nothing drafted, nothing to save");
    const on = render(card({ strategy: "coordinated", grant: { strategy: "coordinated", source: "coordinated", repos: ["jkb"], set_at: "x", inert: null }, autonomy: { ...card().autonomy, on: true, state: "watching", idle_after_ms: 30 * 60_000, inbox: true } }), listing);
    assert.match(on, /data-strategy="coordinated" data-checked="true"/);
    assert.match(on, /<input type="checkbox" checked=""\/> <span class="explained"[^>]*>Remind this session/);
    assert.match(on, /type="number"[^>]*value="30"/, "its idle time while on");
  } finally {
    delete globalThis.window;
  }
  const tab = read("tabs", "SessionsTab.tsx");
  assert.match(tab, /onSettings=\{\(\) => nav\.openSession\(row\.session, \{ sub: "settings" \}\)\}/);
  assert.match(tab, /<SettingsPage\s+key=\{row\.session\}/, "a fresh draft per session: switching discards it");
  assert.match(tab, /onDirty=\{setSettingsDirty\}/);
  assert.doesNotMatch(tab, /AgentsRules/);
});
