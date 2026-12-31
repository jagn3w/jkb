//! A design waiting on the operator is decided wherever its task opens, in the built app, in
//! Electron (the Code Factory design, "The Tasks pane is `task.show` and `task.edit`"): the Tasks
//! tab's Board card of a task in design review opens it in the Design tab's Tasks pane, which shows
//! the decision at its top with Approve enabled; Approve sends a `workflow.fire` naming
//! `approve_design`, `design_review` and the digest of the design read. The first is refused as
//! stale (the designer revised it meanwhile), and Approve is offered again only once the pane shows
//! the revised text; the second goes through, its answer drawn in place while the pane reads the
//! task again. Then a jump to a task the design does not list says so, rather than drawing an
//! empty pane.
//
// The app talks to a stand-in `jkb serve` on loopback (tasks-smoke.test.mjs's pattern) answering
// what the Tasks tab's Board and the Design tab send (`queue.show`, `task.board`, a session registry
// with no sessions, `design.list`, `design.cat`, `design.state`, `design.threads`, `design.prompts`,
// `design.plans`, `workflow.strategies`, `role.whoami`, the design feed's `mq.*`), `task.show`,
// `task.unplanned` (none), and the decision's `workflow.show` and `workflow.fire`; anything else is
// refused. Every op it answers is checked against `Request::OPS` in crates/jkb-api/src/lib.rs. The
// skip, and where a skip is a failure, are electron-harness.mjs's.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import test, { after, before } from "node:test";

import * as Y from "yjs";

import { launch, mainEntry, quit, shoot, SMOKE_TEST_MS, smokeSkip } from "./electron-harness.mjs";
import { FEED_OPS, feedAnswer, realOps, refusal, startStandin } from "./standin-daemon.mjs";

const skip = smokeSkip();
const opts = { skip, timeout: SMOKE_TEST_MS };
const TOKEN = "decision-smoke-token";

const DESIGN = { uid: "design:floor", title: "Work floor", namespace: "designs/jkb", seq: 1, topic: "design/design:floor" };
const VERSION = "v1";
const STATE = (() => {
  const doc = new Y.Doc();
  doc.getText("body").insert(0, "A live floor of what is happening now.");
  return Buffer.from(Y.encodeStateAsUpdate(doc)).toString("base64");
})();

const WAITING = { uid: "task:floor", title: "Work view: a live floor of what is happening now" };
const DESIGN_TEXT = "Design: one component over every staging branch\n\nSummary: the session's Work tab and the overall Work view are one component.\n\nOperator decisions: flagged (operator-flagged screens).";
const DIGEST = "d1gest";
/** The design as the designer revised it while the operator read the first: what a stale refusal brings. */
const REVISED_TEXT = "Design: one component, one lane per staging branch\n\nSummary: each staging branch is a lane of its own.";
const REVISED_DIGEST = "d2gest";
/** The design jkb has now, and its digest: the first until the first Approve is refused as stale. */
let designNow = { text: DESIGN_TEXT, digest: DIGEST };
const body = () => `${WAITING.title}\n\nThe operator asked for a live floor.\n\n${designNow.text}\n`;
const planTask = { uid: WAITING.uid, title: WAITING.title, status: "open", priority: 1, depth: 0, claimed_by: null, strategy: "default:design-reviewed", found_in: [] };
const PLANS = {
  uid: DESIGN.uid,
  hidden: 0,
  tasks: [],
  plans: [{ uid: "plan:floor", title: "Live floor", design: DESIGN.uid, archived: false, steps: [{ uid: "step:floor", text: "Build the floor", spans: [], tasks: [planTask], open: 1, cap: 10 }] }],
};

const wire = (name) => JSON.parse(fs.readFileSync(path.join(import.meta.dirname, "..", "..", "core", "test", "fixtures", name), "utf8"));
const BOARD_WIRE = wire("board-wire.json").board.board;
const QUEUE_WIRE = wire("queue-wire.json").queues;
const STEP = { uid: "step:floor", text: "Build the floor", number: 1, finished: false };
function card() {
  const c = structuredClone(BOARD_WIRE.cards[0]);
  c.hold = { ...c.hold, uid: WAITING.uid, title: WAITING.title, waits_on: [], phase: "design_review", claimed: false, claimed_at_ms: null };
  c.column = "design_review";
  c.claimed_by = null;
  delete c.work;
  c.design = { uid: DESIGN.uid, title: DESIGN.title };
  c.plan = { uid: "plan:floor", title: "Live floor" };
  c.step = STEP;
  c.lane = { kind: "step", plan: "plan:floor", step: STEP.uid };
  return c;
}
const board = (req) => ({
  result: "board",
  board: {
    ...BOARD_WIRE,
    repo: req.repo ?? null,
    cards: [card()],
    unreadable: [],
    settled_counts: { landed: 0, cancelled: 0 },
    total: 1,
    truncated: 0,
    queue_unreadable: null,
    plans: [{ uid: "plan:floor", title: "Live floor", design: DESIGN.uid, steps: [STEP], sessions: [] }],
    finished_plans: 0,
    offset: 0,
  },
});
/** A task the queue lists under the design, which the design's plans do not hold. */
const ELSEWHERE = { uid: "task:elsewhere", title: "Filed under it, in none of its milestones" };
const queueView = (global) => {
  const e = structuredClone(QUEUE_WIRE.global.entries[0]);
  Object.assign(e, { uid: "plan:floor", design: DESIGN.uid, title: "Live floor", pinned: false, moved_from: null });
  const t = structuredClone(QUEUE_WIRE.global.entries[2]);
  Object.assign(t, { uid: ELSEWHERE.uid, design: DESIGN.uid, title: ELSEWHERE.title, pinned: false, moved_from: null });
  return { ...QUEUE_WIRE.global, global, repo: global ? null : "jkb", stale: false, stale_because: [], proposal: null, entries: [e, t] };
};

/** Where the task stands: design review until Approve is fired, implement after. */
let phase = "design_review";
const fires = [];
const shows = [];
function workflow(uid) {
  if (uid !== WAITING.uid) return undefined;
  const waiting = phase === "design_review";
  return {
    result: "workflow",
    workflow: {
      uid,
      phase,
      may_fire: waiting ? ["approve_design", "reject_design", "cancel"] : ["cancel"],
      operator_only: waiting ? [{ kind: "flagged", describe: "it changes a screen you flagged" }] : [],
      design: waiting
        ? designNow.digest === DIGEST
          ? { text: DESIGN_TEXT, summary: "the session's Work tab and the overall Work view are one component.", decisions_text: "Operator decisions: flagged (operator-flagged screens).", digest: DIGEST, earlier: [] }
          : { text: REVISED_TEXT, summary: "each staging branch is a lane of its own.", decisions_text: null, digest: REVISED_DIGEST, earlier: [DESIGN_TEXT] }
        : null,
    },
  };
}
function show(uid) {
  if (uid !== WAITING.uid) return undefined;
  shows.push(uid);
  return {
    result: "task",
    task: {
      item: { id: 1, uid, kind: "task", status: phase === "design_review" ? "open" : "in_progress", priority: 1, due: null, namespace: "tasks/repos/jkb/inbox", content: body(), tags: [] },
      transitions: phase === "design_review" ? [] : [{ at: "2026-12-30T12:00:00.000Z", event: "approve_design", to: "implement", branch: null, pr: null }],
      subtasks: [],
    },
  };
}

function answer(req) {
  if (!SERVED.includes(req.op)) return undefined;
  if (FEED_OPS.includes(req.op)) return feedAnswer(req);
  switch (req.op) {
    case "design.list":
      return { result: "designs", designs: req.retired ? [] : [DESIGN] };
    case "design.cat":
      return req.uid === DESIGN.uid ? { result: "design_text", design: { ...DESIGN, text: "A live floor of what is happening now.", version: VERSION, spans: [] } } : undefined;
    case "design.state":
      return req.uid === DESIGN.uid ? { result: "design_update", update: STATE, version: VERSION, seq: 1 } : undefined;
    case "design.threads":
      return { result: "design_thread_list", threads: [], version: VERSION };
    case "design.prompts":
      return { result: "design_prompts", prompts: [] };
    case "design.plans":
      return req.uid === DESIGN.uid ? { result: "design_plans", list: PLANS } : undefined;
    case "queue.show":
      return { result: "queues", global: queueView(true), queues: [queueView(false)] };
    case "task.board":
      return board(req);
    case "session.list":
      return { result: "claude_sessions", sessions: [], next: null };
    case "notify.open_sessions":
      return { result: "sessions", sessions: [] };
    case "session.summary":
      return { result: "session_summaries", sessions: [] };
    case "exec.list":
      return { result: "exec_requests", requests: [] };
    case "workflow.strategies":
      return { result: "strategies", default: "design-reviewed", strategies: [{ name: "design-reviewed", preset: true, describe: "d", defined_at: null }] };
    case "role.whoami":
      return { result: "who_am_i", whoami: { label: "operator", roles: ["operator"], task: null } };
    case "task.show":
      return show(req.uid);
    case "task.unplanned":
      return { result: "unplanned", count: 0, repos: [] };
    case "workflow.show":
      return workflow(req.uid);
    case "workflow.fire":
      fires.push(req);
      // The first Approve names the design the operator first read, which the designer has since
      // revised: jkb refuses it as stale, as `workflow.fire` does a digest it no longer has.
      if (fires.length === 1) {
        designNow = { text: `${DESIGN_TEXT}\n\n${REVISED_TEXT}`, digest: REVISED_DIGEST };
        return refusal(409, "stale", "the design changed since it was read");
      }
      if (req.design_digest !== designNow.digest) return refusal(409, "stale", "the design changed since it was read");
      phase = "implement";
      return { result: "workflow_moved", outcome: { moved: true, phase: "implement", event: "approve_design", refusal: null, revoked: 0 } };
    default:
      return undefined;
  }
}

const SERVED = [
  "design.list",
  "design.cat",
  "design.state",
  "design.threads",
  "design.prompts",
  "design.plans",
  "queue.show",
  "task.board",
  "session.list",
  "notify.open_sessions",
  "session.summary",
  "exec.list",
  "workflow.strategies",
  "role.whoami",
  "task.show",
  "task.unplanned",
  "workflow.show",
  "workflow.fire",
  ...FEED_OPS,
];

test("every op the stand-in answers is one jkb serve has (Request::OPS)", { timeout: SMOKE_TEST_MS }, () => {
  const ops = realOps();
  assert.ok(ops.has("workflow.show") && ops.has("workflow.fire"), "the list was read");
  assert.deepEqual(
    SERVED.filter((op) => !ops.has(op)),
    [],
    "the stand-in serves an op jkb does not",
  );
});

let standin;
let app;
let page;

before(async () => {
  if (skip !== undefined) return;
  assert.ok(fs.existsSync(mainEntry), `${mainEntry} is missing: run pnpm run build first`);
  standin = await startStandin({ token: TOKEN, served: SERVED, answer, prefix: "jkb-app-decision-smoke-" });
  ({ app, page } = await launch(standin.env));
  await page.waitForSelector('[role="tablist"]');
});

after(async () => {
  if (app !== undefined) await quit(app);
  if (standin !== undefined) await standin.close();
});

/** Save the page in the light scheme and the dark one. */
async function shootBoth(name) {
  for (const colorScheme of ["light", "dark"]) {
    await page.emulateMedia({ colorScheme });
    await shoot(page, `${name}-${colorScheme}`);
  }
  await page.emulateMedia({ colorScheme: null });
}

const pane = () => page.locator("#view-pane-tasks .task-pane");

test("the Board card of a task waiting on the operator opens its pane with the decision, and Approve fires it", opts, async () => {
  await page.locator("#tab-tasks").click();
  const tasks = page.locator("#pane-tasks");
  await tasks.getByRole("group", { name: "View" }).getByRole("button", { name: "Board", exact: true }).click();
  const title = tasks.locator("button.task-card-title", { hasText: WAITING.title });
  await title.waitFor();
  await shootBoth("decision-tasks-board");
  await title.click();

  await pane().locator("h2", { hasText: WAITING.title }).waitFor();
  await pane().locator(".task-transitions, .task-notes").first().waitFor();
  await shootBoth("decision-pane-opened");
  const bar = pane().getByRole("region", { name: "The design decision" });
  await bar.waitFor();
  const approve = bar.getByRole("button", { name: "Approve", exact: true });
  assert.equal(await approve.isEnabled(), true, "Approve is offered: jkb's may_fire has it");
  assert.equal(await bar.getByRole("button", { name: "Reject", exact: true }).isEnabled(), false, "Reject waits for a note");
  assert.match(await bar.innerText(), /Summary: the session's Work tab/);
  assert.match(await bar.locator(".decision-kind").first().innerText(), /flagged/);
  // The bar heads itself with an explanation, and Read the design selects the design's heading.
  assert.equal((await bar.locator(".decision-bar-title").innerText()).trim().startsWith("Waiting on you: approve this design"), true);
  await bar.getByRole("button", { name: "Read the design" }).click();
  const selected = await pane().getByRole("textbox", { name: "Task text" }).evaluate((t) => t.value.slice(t.selectionStart, t.selectionEnd));
  assert.equal(selected, "Design: one component over every staging branch");
  await shootBoth("decision-pane-waiting");

  // The designer revised the design meanwhile: jkb refuses the Approve as stale. Approve comes back
  // only once the pane shows the revised text, never while it still shows the text first read.
  await approve.click();
  await bar.locator(".request-said", { hasText: "the design changed since it was read" }).waitFor();
  assert.deepEqual(fires[0], { op: "workflow.fire", uid: WAITING.uid, event: "approve_design", from: "design_review", design_digest: DIGEST });
  await page.waitForFunction(
    () => {
      const b = [...document.querySelectorAll("#view-pane-tasks .decision-bar button")].find((x) => x.textContent?.trim() === "Approve");
      return b !== undefined && !b.disabled;
    },
    null,
    { timeout: 10_000 },
  );
  const onScreen = await pane().getByRole("textbox", { name: "Task text" }).inputValue();
  assert.ok(onScreen.includes(REVISED_TEXT), `Approve is offered again only with the revised design on screen; the pane shows:\n${onScreen}`);
  await bar.locator(".design-decision-changed").waitFor();
  await shootBoth("decision-pane-stale");

  const showsBefore = shows.length;
  await approve.click();
  await bar.locator(".request-started", { hasText: "Approved: the task is now waiting to be built." }).waitFor();
  assert.equal(fires.length, 2, "the refused fire and the one that went through");
  assert.deepEqual(fires[1], { op: "workflow.fire", uid: WAITING.uid, event: "approve_design", from: "design_review", design_digest: REVISED_DIGEST });
  // The bar stays to say what happened, with nothing left to decide; the pane read the task again.
  await bar.locator(".decision-bar-title", { hasText: "Design decision" }).waitFor();
  assert.equal(await bar.getByRole("button", { name: "Approve", exact: true }).count(), 0, "nothing left to decide: no buttons");
  assert.ok(shows.length > showsBefore, "the pane read the task again after the decision");
  await pane().locator(".task-transitions", { hasText: "approve_design" }).waitFor();
  await shootBoth("decision-pane-approved");
});

test("a jump to a task the design does not list says so, instead of an empty pane", opts, async () => {
  await page.locator("#tab-tasks").click();
  const tasks = page.locator("#pane-tasks");
  await tasks.getByRole("group", { name: "View" }).getByRole("button", { name: "Queue", exact: true }).click();
  const title = tasks.getByRole("button", { name: ELSEWHERE.title, exact: true });
  await title.waitFor();
  await title.click();
  await page.locator(".design-notice", { hasText: `${ELSEWHERE.uid} is not in ${DESIGN.title}'s milestones, so it cannot be shown here.` }).waitFor();
  await pane().locator(".plan-hint").waitFor();
});
