//! The work manager's Board and List views without a window: the columns of an answer, what a drop
//! would do, what a card waits on, the List's groups, the views drawn, and a source check that the
//! views send nothing but `task.board` and `workflow.fire`, every fire naming the stage it was read in.
//
// Bundled with esbuild and rendered with react-dom/server, as in queue.test.mjs and ask.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-board-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

let built = 0;
async function load(entry, contents) {
  const outfile = path.join(work, `${path.basename(entry)}-${built++}.cjs`);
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
const queueDir = path.join(renderer, "queue");
const rules = await load(path.join(queueDir, "board.ts"));

const strategy = (approvers = ["operator"]) => ({
  name: "design-reviewed",
  pinned: false,
  describe: "d",
  graph: "design-gate",
  phases: ["design", "design_review", "implement", "review", "landable", "landed"],
  toggles: [
    { name: "approves_design", label: "approves designs", roles: approvers, phases: [] },
    { name: "lands", label: "lands", roles: ["operator"], phases: [] },
  ],
  repeated_rounds: 2,
  repeated_scope: "file",
  self_approval: "refuse",
  from: "default",
  from_session: null,
});

const card = (uid, column, { hold = {}, ...over } = {}) => ({
  hold: {
    uid,
    title: `Task ${uid}`,
    status: "open",
    phase: ["landed", "cancelled", "unreadable"].includes(column) ? "landed" : column,
    claimed: false,
    claimed_at_ms: null,
    bound_agents: [],
    strategy: strategy(),
    unreadable: null,
    branch: null,
    onto: null,
    lead: null,
    pr: null,
    waits_on: [],
    review_rounds: 0,
    group: `task:${uid}`,
    group_agents: [],
    touched_ms: null,
    earlier: false,
    ...hold,
  },
  column,
  priority: null,
  claimed_by: null,
  repo: "jkb",
  design: { uid: "design:d", title: "The design" },
  plan: { uid: "plan:p", title: "The plan" },
  step: { uid: "step:s", text: "Build it", number: 2 },
  next_role: "implementer",
  moves: [],
  queue: { repo_position: 0, global_position: 0 },
  ...over,
});

const move = (event, to, allowed = true, refusal = null) => ({ event, to, needs_reason: event === "submit_systemic", allowed, refusal });

const COLUMNS = ["design", "design_review", "implement", "review", "systemic_review", "landable"];
const board = (cards, over = {}) => ({
  repo: "jkb",
  columns: COLUMNS,
  cards,
  unreadable: [],
  settled_counts: { landed: 0, cancelled: 0 },
  total: cards.length,
  truncated: 0,
  facets: { plans: [], no_plan: 0, steps: [], strategies: [], claimed: 0, unclaimed: 0 },
  queue_unreadable: null,
  ...over,
});

test("columnsOf keeps the answer's columns and order, and the settled cards apart", () => {
  const b = board([card("b", "implement"), card("a", "design"), card("c", "implement"), card("d", "landed"), card("e", "cancelled")]);
  const got = rules.columnsOf(b);
  assert.deepEqual(
    got.columns.map((c) => c.phase),
    COLUMNS,
  );
  assert.deepEqual(
    got.columns.find((c) => c.phase === "implement").cards.map((c) => c.hold.uid),
    ["b", "c"],
    "never re-sorted",
  );
  assert.deepEqual(
    got.settled.map((c) => c.hold.uid),
    ["d", "e"],
  );
});

test("a drop: one allowed move fires, two ask which, a role refusal says who may, no edge names the moves there are", () => {
  const c = card("a", "design_review", {
    moves: [move("approve_design", "implement"), move("reject_design", "design", false, "only the operator (allowed: operator)"), move("cancel", "cancelled")],
  });
  assert.deepEqual(rules.dropVerdict(c, "design_review"), { kind: "same" });
  assert.deepEqual(rules.dropVerdict(c, "implement"), { kind: "fire", move: c.moves[0] });
  const role = rules.dropVerdict(c, "design");
  assert.equal(role.kind, "role");
  assert.match(role.why, /allowed: operator/);
  const none = rules.dropVerdict(c, "landable");
  assert.equal(none.kind, "no_edge");
  assert.equal(none.from, "design_review");
  assert.equal(none.to, "landable");
  assert.deepEqual(
    none.moves.map((m) => m.event),
    ["approve_design", "reject_design", "cancel"],
  );
  // Two allowed moves into one column (no graph does this today): the confirm asks, never guesses.
  const two = card("b", "systemic_review", { moves: [move("submit_systemic", "implement"), move("rework", "implement")] });
  const choose = rules.dropVerdict(two, "implement");
  assert.equal(choose.kind, "choose");
  assert.equal(choose.moves.length, 2);
});

test("a card waits on you, else its dependencies, else the role that acts next", () => {
  // Waiting on the operator alone: approving its design.
  assert.deepEqual(rules.cardWaits(card("a", "design_review", { hold: { phase: "design_review" } })), { kind: "you", what: "approve its design" });
  // Not when a coordinator may approve too.
  const shared = card("b", "design_review", { next_role: "coordinator", hold: { phase: "design_review", strategy: strategy(["operator", "coordinator"]) } });
  assert.deepEqual(rules.cardWaits(shared), { kind: "next", role: "coordinator" });
  const deps = card("c", "implement", { hold: { waits_on: [{ uid: "t:1", title: "First" }, { uid: "t:2", title: "Second" }] } });
  const w = rules.cardWaits(deps);
  assert.deepEqual(w, { kind: "deps", first: "First", more: 1 });
  assert.equal(rules.depsWords(w), "waits on First +1");
  assert.deepEqual(rules.cardWaits(card("d", "implement")), { kind: "next", role: "implementer" });
  assert.deepEqual(rules.cardWaits(card("e", "landed")), { kind: "none" }, "a settled card waits on nothing");
  assert.deepEqual(rules.cardWaits(card("f", "unreadable", { hold: { strategy: null } })), { kind: "none" });
});

test("a card's place leaves out the plan the filter names, and its rules only when not the default", () => {
  const c = card("a", "implement");
  assert.equal(rules.placeWords(c, undefined), "The plan › 2. Build it");
  assert.equal(rules.placeWords(c, "plan:p"), "2. Build it");
  assert.equal(rules.placeWords(card("b", "implement", { plan: null, step: null }), undefined), "The design");
  assert.equal(rules.strategyMark(c), undefined);
  assert.equal(rules.strategyMark(card("c", "implement", { hold: { strategy: { ...strategy(), name: "team", from: "operator" } } })), "team");
});

const views = await load(
  path.join(queueDir, "BoardView.tsx"),
  `import { renderToStaticMarkup } from "react-dom/server";
   import { BoardView } from "./BoardView";
   import { ListView } from "./ListView";
   import { ViewSwitch } from "./WorkViews";
   import { MoveConfirm } from "./MoveConfirm";
   import { BoardRowView } from "../sessions/TaskRows";
   const none = () => {};
   export const rowHtml = (c) => renderToStaticMarkup(<ul><BoardRowView card={c} filteredPlan={undefined} onOpen={none} onMenu={none} notice={undefined} /></ul>);
   export const confirmHtml = (c, moves) => renderToStaticMarkup(<MoveConfirm card={c} moves={moves} onConfirm={none} onKeep={none} />);
   export const boardHtml = (b, dragging) => renderToStaticMarkup(<BoardView board={b} filteredPlan={undefined} dragging={dragging} refused={undefined} onDragStart={none} onDragEnd={none} onDrop={none} onOpen={none} onMenu={none} onShowSettled={none} showSettled={false} notices={new Map([["c", "the task is no longer in \`design\`"]])} />);
   export const listHtml = (b) => renderToStaticMarkup(<ListView board={b} filteredPlan={undefined} onOpen={none} onMenu={none} onShowSettled={none} showSettled={false} notices={new Map()} />);
   export const switchHtml = (v) => renderToStaticMarkup(<ViewSwitch view={v} onChange={none} />);`,
);

test("the view switch offers Queue, Board and List, the one on screen pressed", () => {
  const html = views.switchHtml("board");
  assert.deepEqual([...html.matchAll(/aria-pressed="(\w+)"[^>]*>(\w+)</g)].map((m) => [m[2], m[1]]), [
    ["Queue", "false"],
    ["Board", "true"],
    ["List", "false"],
  ]);
  assert.doesNotMatch(html, /role="tab"/, "not tabs: the tab bar's Queue tab stays the one tab of that name");
});

test("the board draws a column per stage, narrows an empty systemic review, and marks where a dragged card may go", () => {
  const a = card("a", "design", { moves: [move("submit_design", "design_review"), move("cancel", "cancelled", false, "no (allowed: operator)")] });
  const b = board([a, card("c", "implement", { priority: 1, claimed_by: "claude-session:x" })], { settled_counts: { landed: 3, cancelled: 1 } });
  const html = views.boardHtml(b, undefined);
  for (const p of ["designing", "awaiting design approval", "implementing", "in review", "ready to land"]) assert.match(html, new RegExp(`aria-label="${p}"`), p);
  assert.match(html, /aria-label="in systemic review" data-narrow="true"/);
  assert.match(html, /Finished: 3 landed, 1 cancelled/);
  assert.match(html, /p1/);
  assert.match(html, /● claude-session:x/);
  assert.match(html, /no longer in `design`/, "a refusal is shown on its card");
  const dragging = views.boardHtml(b, a);
  assert.match(dragging, /aria-label="awaiting design approval" data-drop="ok"/);
  assert.match(dragging, /aria-label="implementing" data-drop="refused"/);
  assert.match(dragging, /no move here/);
  assert.match(dragging, /not yours to move here/, "the settled strip: cancelling is not the designer's");
});

test("the list's groups and order are the board's columns", () => {
  const b = board([card("b", "implement"), card("a", "design"), card("c", "implement")]);
  const html = views.listHtml(b);
  const groups = [...html.matchAll(/<section class="board-list-group" aria-label="([^"]+)"/g)].map((m) => m[1]);
  assert.deepEqual(groups, ["designing", "awaiting design approval", "implementing", "in review", "in systemic review", "ready to land"]);
  const titles = [...html.matchAll(/class="link task-title"[^>]*>([^<]+)</g)].map((m) => m[1]);
  assert.deepEqual(titles, ["Task a", "Task b", "Task c"]);
});

test("the Board and List views send only task.board and workflow.fire, and every fire names its stage", () => {
  const files = ["WorkViews.tsx", "BoardView.tsx", "ListView.tsx", "FilterBar.tsx", "MoveConfirm.tsx", "board.ts"];
  const all = files.map((f) => fs.readFileSync(path.join(queueDir, f), "utf8")).join("\n");
  for (const banned of [/task\.(set|tag|edit|move|claim|release)\b/, /workflow\.(set|observe)\b/, /taskOps|planOps|queueOps/, /op:\s*"/]) {
    assert.doesNotMatch(all, banned, `${banned}`);
  }
  const ops = [...all.matchAll(/boardOps\.(\w+)\(/g)].map((m) => m[1]);
  assert.deepEqual([...new Set(ops)].sort(), ["board", "fire"]);
  const fires = [...all.matchAll(/boardOps\.fire\(([^)]*)\)/g)].map((m) => m[1].split(",").length);
  assert.ok(fires.length > 0 && fires.every((n) => n >= 3), "a fire passes the uid, the event and the stage it was read in");
});

test("a List row states only true facts: a claimed task being built reads as implementing, by its owner", () => {
  const c = card("a", "implement", { claimed_by: "claude-session:abc", hold: { phase: "implement", status: "in_progress", claimed: true } });
  const facts = rules.boardRow(c);
  assert.deepEqual(
    { ...facts, bar: undefined },
    { glyph: "●", claimLabel: "claimed by claude-session:abc", phase: "implementing", rawPhase: "implement", bar: undefined },
  );
  assert.equal(facts.bar.current, facts.bar.steps.indexOf("implement"), "the bar is on the stage shown");
  const html = views.rowHtml(c);
  assert.match(html, /aria-label="claimed by claude-session:abc"/);
  assert.match(html, />implementing</);
  for (const lie of [/not started/, /worked by an agent/, /this session/, /resume/]) assert.doesNotMatch(html, lie, `${lie}`);
});

test("a List row of an unclaimed task says so, and guesses nothing about who builds it", () => {
  const c = card("b", "implement", { hold: { phase: "implement" } });
  const facts = rules.boardRow(c);
  assert.equal(facts.glyph, "○");
  assert.equal(facts.claimLabel, "unclaimed");
  assert.equal(facts.phase, "implementing");
  const html = views.rowHtml(c);
  assert.match(html, /aria-label="unclaimed"/);
  assert.match(html, /No one has taken this task yet/);
  for (const lie of [/not started/, /worked by an agent/, /this session/]) assert.doesNotMatch(html, lie, `${lie}`);
});

test("a settled card's confirm and refused drop name the stage the fire sends, never its column", () => {
  // Marked done while its workflow still reads `design`: in the finished strip, with no moves.
  const done = card("d", "landed", { hold: { phase: "design", status: "done" }, moves: [] });
  const verdict = rules.dropVerdict(done, "implement");
  assert.equal(verdict.kind, "no_edge");
  assert.equal(verdict.from, "design", "the stage the card was read in");
  assert.equal(rules.readPhase(done), "design");
  // Parked at `cancelled`: its one move, reopen, confirmed from where the fire says it is.
  const parked = card("p", "cancelled", { hold: { phase: "cancelled", status: "open" }, moves: [move("reopen", "implement")] });
  assert.deepEqual(rules.dropVerdict(parked, "implement"), { kind: "fire", move: parked.moves[0] });
  const html = views.confirmHtml(parked, parked.moves);
  assert.match(html, /cancelled → implementing/);
  const shifted = { ...parked, column: "landed" };
  assert.match(views.confirmHtml(shifted, shifted.moves), /cancelled → implementing/, "the read stage, whatever the column");
});

test("a task marked done while its workflow still reads design is shown done everywhere in its row", () => {
  const done = card("d", "landed", { hold: { phase: "design", status: "done" }, moves: [] });
  assert.equal(rules.displayStage(done), "landed");
  const facts = rules.boardRow(done);
  assert.equal(facts.phase, "landed");
  assert.equal(facts.bar.current, null, "no step is current");
  assert.equal(facts.bar.done, facts.bar.steps.length, "every step done");
  const html = views.rowHtml(done);
  assert.doesNotMatch(html, /designing/);
  assert.doesNotMatch(html, /Being designed/);
  assert.match(html, />landed</);
  const gone = card("g", "cancelled", { hold: { phase: "design", status: "cancelled" }, moves: [] });
  assert.equal(rules.displayStage(gone), "cancelled");
  assert.doesNotMatch(views.rowHtml(gone), /designing|Being designed/);
  // A live row still reads its own stage.
  assert.equal(rules.displayStage(card("i", "implement")), "implement");
});

test("every card with a move is shown at the stage its fire is sent from", () => {
  // The displayed stage and the fire's from may differ only on a card with no move.
  const parked = card("p", "cancelled", { hold: { phase: "cancelled", status: "open" }, moves: [move("reopen", "implement")] });
  const live = card("l", "review", { moves: [move("cancel", "cancelled")] });
  for (const c of [parked, live]) assert.equal(rules.displayStage(c), rules.readPhase(c));
});

test("a column's hover claims the queue's order only when the queue was read", () => {
  const read = views.boardHtml(board([card("a", "design")]), undefined);
  assert.match(read, /in the queue&#x27;s order|in the queue's order/);
  const unread = views.boardHtml(board([card("a", "design")], { queue_unreadable: "queue queue:jkb has unreadable metadata" }), undefined);
  assert.doesNotMatch(unread, /in the queue&#x27;s order|in the queue's order/);
  assert.match(unread, /by priority, then age/);
});
