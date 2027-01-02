//! A design only you may decide, in the app: the hold's `operator_only` (jkb's rule, carried on the
//! card) makes it wait on you whatever its strategy's toggles or the session's grant name — in the
//! row's words, the rail, the "N need you" count and the Work badge — with a hover that says which of
//! your decisions it touches; and the Decisions page's *Designs waiting for you*, every such design
//! in any session (`workflow.waiting`).
//
// Bundled with esbuild, as in session-page.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-waiting-"));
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
const w = await load(path.join(renderer, "sessions", "work.ts"));
const { EXPLAIN } = await load(path.join(renderer, "explain.ts"));
const core = await load(path.join(here, "..", "..", "core", "src", "index.ts"));

const PHASES = ["design", "design_review", "implement", "review", "landable", "landed"];
const toggles = (approves, lands = ["operator"]) => [
  { name: "approves_design", label: "approves designs", roles: approves },
  { name: "lands", label: "lands", roles: lands },
];
const strategy = (name, approves) => ({
  name,
  pinned: true,
  describe: "d",
  graph: "design-gate",
  phases: PHASES,
  toggles: toggles(approves),
  repeated_rounds: 2,
  repeated_scope: "file",
  from: "default",
  from_session: null,
});
/** A hold as an older daemon sends it: no `operator_only`. */
const hold = (uid, over = {}) => ({
  uid,
  title: `Task ${uid}`,
  status: "in_progress",
  phase: "design_review",
  claimed: false,
  claimed_at_ms: null,
  bound_agents: [],
  strategy: strategy("coordinated", ["operator", "coordinator"]),
  unreadable: null,
  branch: null,
  onto: null,
  lead: null,
  pr: null,
  waits_on: [],
  review_rounds: 0,
  ...over,
});
const MAIN = { agent_id: null, agent_type: null, role: "coordinator", role_from: "credential", assumed: false, grant: null, task: null, task_title: null, live: false, last_event_ms: null };
const LISTED = [
  { kind: "security", describe: "it touches security boundaries (credentials, the sandbox)" },
  { kind: "cost", describe: "it adds cost or infrastructure" },
  { kind: "reversal", describe: "it reverses an operator decision" },
  { kind: "flagged", describe: "it changes a surface the operator has flagged" },
];

test("a design jkb keeps for you waits on you whatever its toggles, or the session's widened ones, name", () => {
  const theirs = hold("a", { operator_only: ["security", "cost"] });
  assert.deepEqual(w.decisionOf(theirs), { key: "approve_design", what: "approve its design" });
  const wide = { applies: true, why: null, describe: null, toggles: toggles(["operator", "coordinator"], ["operator", "coordinator"]) };
  assert.deepEqual(w.decisionOf({ ...theirs, grant: wide }), { key: "approve_design", what: "approve its design" }, "no grant widens past jkb's rule");
  assert.equal(w.rowPhaseWords(theirs, false), "awaiting your design approval");
  // With none, the old answer: the coordinator may approve it, so it waits on nobody here.
  assert.equal(w.decisionOf(hold("b", { operator_only: [] })), undefined);
  assert.equal(w.rowPhaseWords(hold("b", { operator_only: [] }), false), "awaiting design approval: coordinator or you");
  // An older daemon sends none: as before.
  assert.equal(w.decisionOf(hold("c")), undefined);
  assert.equal(w.rowPhaseWords(hold("c"), false), "awaiting design approval: coordinator or you");
  // Only in design review: a landing still reads its own toggle.
  assert.equal(w.decisionOf(hold("d", { phase: "implement", operator_only: ["security"] })), undefined);
  assert.deepEqual(w.onlyYouKinds(theirs), ["security", "cost"]);
  assert.deepEqual(w.onlyYouKinds(hold("d", { phase: "implement", operator_only: ["security"] })), []);
});

test("the row's phase words follow the toggles in effect, so a row and the rail cannot disagree", () => {
  // The task's own toggle names you alone, but the session's grant applies and widens it.
  const own = hold("a", { strategy: strategy("design-reviewed", ["operator"]), grant: { applies: true, why: null, describe: null, toggles: toggles(["operator", "coordinator"]) } });
  assert.equal(w.decisionOf(own), undefined, "the session may approve it");
  assert.equal(w.rowPhaseWords(own, false), "awaiting design approval: coordinator or you");
  assert.equal(w.rowPhaseWords(hold("b", { strategy: strategy("design-reviewed", ["operator"]) }), false), "awaiting your design approval");
});

test("the reported case: a released, submitted design touching your decisions lands on the rail and counts", () => {
  // As the Work view task stood: coordinated (operator or coordinator approves), declared
  // security, cost and flagged, in design review, unclaimed, its designer bound.
  const reported = hold("task:work-view", {
    title: "Work view: a live floor",
    claimed: false,
    bound_agents: ["designer-1"],
    operator_only: ["security", "cost", "flagged"],
  });
  const card = { agents: [MAIN], holds: [reported, hold("task:other")] };
  const rail = w.railOf({ session: "s", open: [], ended: [], unseen: () => false, card });
  assert.deepEqual(
    rail.designs.map((r) => [r.uid, r.right.what]),
    [["task:work-view", "approve its design"]],
  );
  assert.deepEqual(rail.tasks, [], "a design is Read & decide's, not Run requests'");
  assert.equal(rail.count, 1, "the header's N need you");
  assert.equal(w.railOpens(rail.designs[0]), "design", "it opens the design");
  assert.deepEqual(w.subTabBadges(rail).work, { kind: "count", n: 1, alert: true });
  assert.equal(w.taskRow(reported, [MAIN]).phase, "awaiting your design approval");
});

test("the hover says why only you, each kind in the listing's words, undeclared and revisit in their own", () => {
  assert.equal(
    EXPLAIN.work.onlyYou(["security"], LISTED),
    "Only you can approve this design: it touches security boundaries (credentials, the sandbox), so the session's rules cannot approve it for you.",
  );
  assert.equal(
    EXPLAIN.work.onlyYou(["security", "cost", "flagged"], LISTED),
    "Only you can approve this design: it touches security boundaries (credentials, the sandbox); it adds cost or infrastructure; and it changes a surface the operator has flagged, so the session's rules cannot approve it for you.",
  );
  assert.match(EXPLAIN.work.onlyYou(["undeclared"], LISTED), /: it did not say which of your decisions it touches, so/);
  assert.match(EXPLAIN.work.onlyYou(["revisit", "reversal"], LISTED), /: you asked to see it again; and it reverses an operator decision, so/);
  assert.match(EXPLAIN.work.onlyYou(["security"], undefined), /: it touches one of your decisions \(security\), so/, "before the listing is read: the kind by name");
  assert.match(EXPLAIN.work.onlyYou(["from_the_future"], LISTED), /one of your decisions \(from the future\)/);
  assert.equal(EXPLAIN.work.youWhy([], LISTED), EXPLAIN.work.you, "no kinds: what waiting on you means");
  assert.equal(EXPLAIN.work.youWhy(["cost"], LISTED), EXPLAIN.work.onlyYou(["cost"], LISTED));
  assert.equal(EXPLAIN.agents.waitingWhy([], LISTED), EXPLAIN.agents.waitingStrategyOnly);
  // The rail and the Work rows both explain "waiting on you" through the one component.
  const read = (...p) => fs.readFileSync(path.join(renderer, ...p), "utf8");
  assert.match(read("executions", "RequestsPane.tsx"), /<WaitingOnYou hold=\{t\.hold\} \/>: \{t\.right\.what\}/);
  assert.match(read("sessions", "TaskRows.tsx"), /<WaitingOnYou hold=\{row\.hold\} \/>: \{row\.right\.what\}/);
  assert.match(read("sessions", "WaitingOnYou.tsx"), /EXPLAIN\.work\.youWhy\(onlyYouKinds\(hold\), kinds\)/);
});

test("a hold decodes operator_only, and one from an older daemon has none", () => {
  const wire = {
    uid: "task:a",
    title: "A",
    status: "open",
    phase: "design_review",
    claimed: false,
    claimed_at_ms: null,
    bound_agents: [],
    strategy: null,
    unreadable: "newer",
  };
  assert.deepEqual(core.decodeHold({ ...wire, operator_only: ["security", "flagged"] })?.operator_only, ["security", "flagged"]);
  assert.deepEqual(core.decodeHold(wire)?.operator_only, []);
  assert.equal(core.decodeHold({ ...wire, operator_only: [1] }), undefined, "malformed: refused");
});

test("workflow.waiting decodes, and a malformed row is refused", () => {
  const row = { task: { uid: "task:a", title: "A" }, repo: "jkb", submitted_at: "2026-12-30T10:00:00Z", submitted_by: "designer@d1", session: null, operator_only: ["cost"] };
  assert.deepEqual(core.waitingOp(), { op: "workflow.waiting" });
  const ok = core.decodeWaiting({ ok: true, value: { result: "waiting", designs: [row, { ...row, operator_only: undefined, repo: undefined }] } });
  assert.equal(ok.ok, true);
  assert.deepEqual(ok.value[0], row);
  assert.deepEqual([ok.value[1].operator_only, ok.value[1].repo], [[], null], "absent read as none");
  assert.equal(core.decodeWaiting({ ok: true, value: { result: "waiting", designs: [{ ...row, submitted_at: 3 }] } }).ok, false);
  assert.equal(core.decodeWaiting({ ok: true, value: { result: "approvals", designs: [] } }).ok, false);
});

test("Designs waiting for you: each row's session words and hover, the empty state, and a title opens the design", async () => {
  const { render, WaitingForYou, WaitingRow } = await load(
    path.join(renderer, "waiting-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { WaitingForYou, WaitingRow } from "./sessions/WaitingForYou";
     export { WaitingForYou, WaitingRow };
     export const render = (p) => renderToString(<WaitingForYou {...p} />).replaceAll("<!-- -->", "");`,
  );
  const S = "5b0a2f3e-0000-4000-8000-00000000000a";
  const NOW = Date.parse("2026-12-30T12:00:00Z");
  const d = (uid, session, operator_only = []) => ({ task: { uid, title: `Title ${uid}` }, repo: "jkb", submitted_at: "2026-12-30T11:00:00Z", submitted_by: "designer@d1", session, operator_only });
  const designs = [d("task:mine", S, ["security"]), d("task:theirs", "6c0a2f3e-0000-4000-8000-00000000000b"), d("task:nobody", null, ["undeclared"])];
  const opened = [];
  const props = { designs, error: undefined, session: S, now: NOW, kinds: LISTED, onDesign: (uid, title) => opened.push(["design", uid, title]), onTask: (uid) => opened.push(["task", uid]) };
  const html = render(props);
  const rows = [...html.matchAll(/data-waiting-task="([^"]+)"[\s\S]*?<\/li>/g)].map((m) => m[0]);
  assert.equal(rows.length, 3);
  assert.match(rows[0], /Title task:mine[\s\S]* · jkb · submitted 1h ago · [\s\S]*from this session/);
  assert.match(rows[0], /it touches security boundaries/);
  assert.match(rows[1], /from another session/);
  assert.match(rows[1], new RegExp(EXPLAIN.agents.waitingStrategyOnly.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")));
  assert.match(rows[2], /from no running session/);
  assert.match(rows[2], /did not say which of your decisions it touches/);
  assert.match(render({ ...props, designs: [] }), /data-waiting="none">No designs are waiting for you\./);
  assert.match(render({ ...props, designs: undefined }), /Reading the designs waiting for you…/);
  assert.match(render({ ...props, designs: undefined, error: "jkb serve is down" }), /class="error">jkb serve is down/);

  // A title opens the design, through openRow's design branch, as the rail's does.
  const find = (el, pred) => {
    if (el === null || typeof el !== "object") return undefined;
    if (Array.isArray(el)) {
      for (const c of el) {
        const f = find(c, pred);
        if (f !== undefined) return f;
      }
      return undefined;
    }
    if (pred(el)) return el;
    return find(el.props?.children, pred);
  };
  // Each row is the shared WaitingRow, the one the rail's Read & decide draws.
  const tree = WaitingForYou(props);
  const row = find(tree, (el) => el.type === WaitingRow && el.props?.design?.task.uid === "task:theirs");
  assert.notEqual(row, undefined, "the page's row is WaitingRow");
  const drawn = WaitingRow(row.props);
  const title = find(drawn, (el) => el.type === "button" && el.props?.className === "link task-link");
  assert.notEqual(title, undefined);
  title.props.onClick();
  assert.deepEqual(opened, [["design", "task:theirs", "Title task:theirs"]]);
  const decide = find(drawn, (el) => el.type === "button" && el.props?.className === "bar-button primary");
  assert.equal(decide?.props.children, "Read & decide");
  decide.props.onClick();
  assert.deepEqual(opened.at(-1), ["design", "task:theirs", "Title task:theirs"], "Read & decide opens the design too");
});

test("the rail's Read & decide draws the Decisions page's row: the same markup for the same design", async () => {
  const { page, rail } = await load(
    path.join(renderer, "waiting-row-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { WaitingForYou, WaitingRow } from "./sessions/WaitingForYou";
     const strip = (h) => h.replaceAll("<!-- -->", "");
     export const page = (p) => strip(renderToString(<WaitingForYou {...p} />));
     export const rail = (p) => strip(renderToString(<ul className="approved-list"><WaitingRow {...p} /></ul>));`,
  );
  const S = "5b0a2f3e-0000-4000-8000-00000000000a";
  const NOW = Date.parse("2026-12-30T12:00:00Z");
  const d = { task: { uid: "task:x", title: "Title x" }, repo: "jkb", submitted_at: "2026-12-30T11:00:00Z", submitted_by: "designer@d1", session: S, operator_only: ["security"] };
  const common = { session: S, now: NOW, kinds: LISTED, onDesign: () => {}, onTask: () => {} };
  const onPage = page({ ...common, designs: [d], error: undefined });
  const onRail = rail({ ...common, design: { ...d, here: true } });
  const li = (h) => h.match(/<li[\s\S]*<\/li>/)?.[0].replace(/_R_[A-Za-z0-9]+_/g, "id");
  assert.equal(li(onRail), li(onPage));
  assert.match(li(onRail), />Read &amp; decide</);
  // Held here only: no submission time is known, and the row still reads.
  const held = rail({ ...common, design: { task: { uid: "task:h", title: "Held" }, repo: null, submitted_at: null, session: S, operator_only: [] } });
  assert.match(held, /Held<\/button><span class="muted"> · <span[^>]*>from this session/);
});

test("the Decisions page reads workflow.waiting on opening and after a Revisit, and passes onDesign from the tab", () => {
  const read = (...p) => fs.readFileSync(path.join(renderer, ...p), "utf8");
  const page = read("sessions", "DecisionsPage.tsx");
  assert.match(page, /<Section title="Designs waiting for you" answers="Every design, in any session, that only you can approve\.">/);
  assert.match(page, /useEffect\(\(\) => \{\s*void readWaiting\(\);\s*\}, \[\]\);/);
  assert.match(page, /await readApprovals\(session\);\s*await readWaiting\(\);/);
  assert.match(read("tabs", "SessionsTab.tsx"), /<DecisionsPage[\s\S]*?onDesign=\{openDesign\}/);
});
