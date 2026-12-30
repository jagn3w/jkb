//! Code Factory shows every task, in the built app, in Electron: the Design sidebar counts each
//! repo's unplanned tasks (`task.unplanned`) and lists them in an Unplanned fold; one opens in the
//! Task pane, whose *Move to sprint* › Open work › Inbox sends exactly one `task.move` and re-reads the
//! count; and in an open design's Tasks tab a review finding is drawn directly under the task it was
//! found in (`found_in`), marked and at no subtask depth, with the origin's pane listing it under its
//! round. Then Show finished (the one saved choice of whether finished work is shown): the Tasks tab
//! opens with it off, a done task absent from Queue, Milestones, Board and List; pressing it shows the task
//! in all four; a reload and a repository change keep it on; and a session's Work sub-tab leaves out a
//! landing branch whose work has all landed while it is off.
//
// The app talks to a stand-in `jkb serve` on loopback (lifecycle-smoke.test.mjs's pattern) answering
// `hello`, `design.list`, what the Design tab sends to open a design (`design.cat`, `design.state`,
// `design.threads`, `design.prompts`, `design.plans`, `workflow.strategies`, `role.whoami` and the
// design feed's `mq.*`), `task.show`, `task.unplanned` and `task.move`, and for Show finished
// `queue.show`, `task.board` (its finished card only when asked with `settled`) and a session's
// registry and summary (`session.list`, `notify.open_sessions`, `session.summary`, `exec.list`);
// anything else is refused.
// Every op it answers is checked against `Request::OPS` in crates/jkb-api/src/lib.rs, so a renamed
// or invented op fails here rather than passing against a fiction. The skip, and where a skip is a
// failure, are electron-harness.mjs's.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import test, { after, before } from "node:test";

import * as Y from "yjs";

import { launch, mainEntry, quit, shoot, SMOKE_TEST_MS, smokeSkip } from "./electron-harness.mjs";
import { realOps, startStandin } from "./standin-daemon.mjs";

const skip = smokeSkip();
// Every test's options: a stall fails as that test, by name, within the bound (electron-harness.mjs).
const opts = { skip, timeout: SMOKE_TEST_MS };
const TOKEN = "tasks-smoke-token";

const DESIGN = { uid: "design:shown", title: "Shown", namespace: "designs/jkb", seq: 1, topic: "design/design:shown" };
const TEXT = "Show every task.";
const VERSION = "v1";
/** The design's text as a Yjs update, the way `design.state` sends it. */
const STATE = (() => {
  const doc = new Y.Doc();
  doc.getText("body").insert(0, TEXT);
  return Buffer.from(Y.encodeStateAsUpdate(doc)).toString("base64");
})();

const planTask = (uid, title, over = {}) => ({
  uid,
  title,
  status: "open",
  priority: null,
  depth: 0,
  claimed_by: null,
  strategy: "default:design-reviewed",
  found_in: [],
  ...over,
});
const ORIGIN = planTask("task:origin", "Build the sidebar");
const OTHER = planTask("task:other", "Write the docs");
const FINDING = planTask("task:finding", "breaks on empty repos", { priority: 1, found_in: [{ uid: ORIGIN.uid, title: ORIGIN.title }] });
const ROUND = "repos/jkb/codereviews/r1";
const PLANS = {
  uid: DESIGN.uid,
  hidden: 0,
  tasks: [],
  plans: [
    {
      uid: "plan:p",
      title: "First cut",
      design: DESIGN.uid,
      archived: false,
      // The finding listed last, as `design.plans` lists a step's tasks by position: the Tasks tab
      // draws it under its origin.
      steps: [{ uid: "step:one", text: "Show it", spans: [], tasks: [ORIGIN, OTHER, FINDING], open: 3, cap: 10 }],
    },
  ],
};

// ---- Milestones: the design's plans as the Milestones view draws them ----------------------------------

const done = (uid, title) => planTask(uid, title, { status: "done" });
const many = Array.from({ length: 10 }, (_, i) => planTask(`task:full-${i}`, `Batch piece ${i + 1}`));
/** `design.plans` for DESIGN once the milestones test asks: its plan above, and one of three sprints
 *  — one done, one full, one with room. */
const MILESTONES = {
  ...PLANS,
  plans: [
    ...PLANS.plans,
    {
      uid: "plan:next",
      title: "Next cut",
      design: DESIGN.uid,
      archived: false,
      steps: [
        { uid: "step:n1", text: "Scaffold", spans: [], tasks: [done("task:n1a", "Lay out the crate"), done("task:n1b", "Wire the op")], finished: true, open: 0, cap: 10 },
        { uid: "step:n2", text: "Build the views", spans: [], tasks: many, finished: false, open: 10, cap: 10 },
        { uid: "step:n3", text: "Polish", spans: [], tasks: [planTask("task:n3a", "Tidy the hovers")], finished: false, open: 1, cap: 10 },
      ],
    },
  ],
};
let plansNow = PLANS;

// ---- Show finished: one live plan holding an open task and a done one ------------------------------

const wire = (name) => JSON.parse(fs.readFileSync(path.join(import.meta.dirname, "..", "..", "core", "test", "fixtures", name), "utf8"));
const BOARD_WIRE = wire("board-wire.json").board.board;
const QUEUE_WIRE = wire("queue-wire.json").queues;
const QUEUED = "design:queued";
const LIVE = planTask("task:live", "Still to build");
const LANDED = planTask("task:landed", "Landed piece", { status: "done" });
const STEP = { uid: "step:build", text: "Build it", number: 1, finished: false };
const QUEUED_PLANS = {
  uid: QUEUED,
  hidden: 0,
  tasks: [],
  plans: [{ uid: "plan:q", title: "Ship the queue", design: QUEUED, archived: false, steps: [{ uid: STEP.uid, text: STEP.text, spans: [], tasks: [LIVE, LANDED], finished: false, open: 1, cap: 10 }] }],
};
const card = (t, settled) => {
  const c = structuredClone(BOARD_WIRE.cards[0]);
  c.hold = { ...c.hold, uid: t.uid, title: t.title, waits_on: [], ...(settled ? { phase: "landed", status: "done", claimed: false, claimed_at_ms: null } : {}) };
  c.column = settled ? "landed" : c.column;
  c.design = { uid: QUEUED, title: "Queued" };
  c.plan = { uid: "plan:q", title: "Ship the queue" };
  c.step = STEP;
  c.lane = { kind: "step", plan: "plan:q", step: STEP.uid };
  if (settled) {
    c.moves = [];
    c.queue = null;
    c.claimed_by = null;
    delete c.work;
  }
  return c;
};
const boards = [];
function board(req) {
  boards.push(req);
  const settled = req.settled === true;
  return {
    result: "board",
    board: {
      ...BOARD_WIRE,
      repo: req.repo ?? null,
      cards: settled ? [card(LIVE, false), card(LANDED, true)] : [card(LIVE, false)],
      unreadable: [],
      settled_counts: { landed: 1, cancelled: 0 },
      total: settled ? 2 : 1,
      truncated: 0,
      queue_unreadable: null,
      plans: [{ uid: "plan:q", title: "Ship the queue", design: QUEUED, steps: [STEP], sessions: [] }],
      finished_plans: 0,
      offset: 0,
    },
  };
}
const queueView = (global) => {
  const e = structuredClone(QUEUE_WIRE.global.entries[0]);
  Object.assign(e, { uid: "plan:q", design: QUEUED, title: "Ship the queue", pinned: false, moved_from: null });
  e.facts = { ...e.facts, steps_total: 1, steps_done: 0, open: 1, in_progress: 0, finished: 1, unblocks: 0, unblocks_entries: [], must_fix: 0 };
  return { ...QUEUE_WIRE.global, global, repo: global ? null : "jkb", stale: false, stale_because: [], proposal: null, entries: [e] };
};

// A session that landed one branch's work and still builds on another.
const SESSION = "11111111-aaaa-4bbb-8ccc-0000000000aa";
const NOW = Date.now();
const sessionHold = (t, onto, done) => ({
  uid: t.uid,
  title: t.title,
  status: done ? "done" : "in_progress",
  phase: done ? "landed" : "implement",
  claimed: !done,
  claimed_at_ms: done ? null : NOW,
  bound_agents: [],
  strategy: null,
  unreadable: null,
  branch: `task/${t.uid.slice(5)}`,
  onto,
  lead: null,
  pr: null,
  waits_on: [],
  review_rounds: 0,
  group: `task:${t.uid}`,
  group_agents: [],
  touched_ms: NOW,
  earlier: false,
});
const sessionSummary = { session: SESSION, state: "live", cwd: "/w", started_at_ms: NOW - 3_600_000, ended_at_ms: null, claims: 1, last_event_ms: NOW, stalled: false, stalled_for_ms: null };
const SESSION_CARD = {
  summary: sessionSummary,
  name: { rung: "operator", name: "Finish the queue" },
  branch: "fleet/open",
  repo: "jkb",
  prompt: null,
  holds: [sessionHold(LIVE, "fleet/open", false), sessionHold(LANDED, "fleet/merged", true)],
  agents: [],
  strategy: null,
  process_started_ms: NOW - 3_600_000,
};
const SESSION_HOLDER = { session: SESSION, pid: "1", instance: "host#boot", cwd: "/w", started_at: NOW - 3_600_000, start_source: null, seen_at: NOW, ended_at: null, end_reason: null };

let unplanned = [
  planTask("task:u1", "Loose one"),
  planTask("task:u2", "Loose two"),
];
const moves = [];

function show(uid) {
  const all = [ORIGIN, OTHER, FINDING, ...unplanned];
  const t = all.find((x) => x.uid === uid);
  if (t === undefined) return undefined;
  const task = {
    item: { id: 1, uid, kind: "task", status: t.status, priority: t.priority, due: null, namespace: "tasks/repos/jkb/inbox", content: t.title, tags: [] },
    transitions: [],
    subtasks: [],
  };
  if (uid === ORIGIN.uid) {
    task.review = { reviewed: "abc", namespaces: [ROUND] };
    task.findings = [
      { uid: FINDING.uid, title: FINDING.title, status: "open", priority: 1, round: ROUND, must_fix: true, step: "step:one", step_title: "Shown › Show it", design: DESIGN.uid },
    ];
  }
  if (uid === FINDING.uid) task.found_in = [{ uid: ORIGIN.uid, title: ORIGIN.title }];
  return { result: "task", task };
}

/** What the stand-in answers each op, as `jkb_api::Response` serializes it; `undefined`: refused. */
function answer(req) {
  // Only what SERVED names, which the first test holds to `Request::OPS`.
  if (!SERVED.includes(req.op)) return undefined;
  switch (req.op) {
    case "design.list":
      return { result: "designs", designs: req.retired ? [] : [DESIGN] };
    case "design.cat":
      return req.uid === DESIGN.uid
        ? { result: "design_text", design: { ...DESIGN, text: TEXT, version: VERSION, spans: [] } }
        : undefined;
    case "design.state":
      return req.uid === DESIGN.uid ? { result: "design_update", update: STATE, version: VERSION, seq: 1 } : undefined;
    case "design.threads":
      return { result: "design_thread_list", threads: [], version: VERSION };
    case "design.prompts":
      return { result: "design_prompts", prompts: [] };
    case "design.plans":
      return req.uid === DESIGN.uid ? { result: "design_plans", list: plansNow } : req.uid === QUEUED ? { result: "design_plans", list: QUEUED_PLANS } : undefined;
    case "queue.show":
      return { result: "queues", global: queueView(true), queues: [queueView(false)] };
    case "task.board":
      return board(req);
    case "session.list":
      return { result: "claude_sessions", sessions: [SESSION_HOLDER], next: null };
    case "notify.open_sessions":
      return { result: "sessions", sessions: [] };
    case "session.summary":
      return { result: "session_summaries", sessions: [SESSION_CARD] };
    case "exec.list":
      return { result: "exec_requests", requests: [] };
    case "workflow.strategies":
      return { result: "strategies", default: "design-reviewed", strategies: [{ name: "design-reviewed", preset: true, describe: "d", defined_at: null }] };
    case "role.whoami":
      return { result: "who_am_i", whoami: { label: "operator", roles: ["operator"], task: null } };
    case "task.show":
      return show(req.uid);
    case "task.unplanned":
      return {
        result: "unplanned",
        count: unplanned.length,
        repos: unplanned.length === 0 ? [] : [{ repo: "jkb", count: unplanned.length, tasks: unplanned.map((task) => ({ task, namespace: "tasks/repos/jkb/inbox" })) }],
      };
    case "task.move":
      moves.push(req);
      unplanned = unplanned.filter((t) => t.uid !== req.uid);
      return { result: "task_moved", moved: { moved: true, under: req.under } };
    case "mq.group_create":
      return { result: "created", created: true };
    case "mq.poll":
      return { result: "messages", messages: [] };
    case "mq.group_delete":
      return { result: "group_deleted", deleted: true };
    default:
      return undefined;
  }
}

/** Every op the stand-in answers. */
const SERVED = [
  "design.list",
  "design.cat",
  "design.state",
  "design.threads",
  "design.prompts",
  "design.plans",
  "workflow.strategies",
  "role.whoami",
  "task.show",
  "task.unplanned",
  "task.move",
  "queue.show",
  "task.board",
  "session.list",
  "notify.open_sessions",
  "session.summary",
  "exec.list",
  "mq.group_create",
  "mq.poll",
  "mq.group_delete",
];

test("every op the stand-in answers is one jkb serve has (Request::OPS)", { timeout: SMOKE_TEST_MS }, () => {
  const ops = realOps();
  assert.ok(ops.has("task.unplanned") && ops.has("task.move"), "the list was read");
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
  standin = await startStandin({ token: TOKEN, served: SERVED, answer, prefix: "jkb-app-tasks-smoke-" });
  ({ app, page } = await launch(standin.env));
  await page.waitForSelector('[role="tablist"]');
  await page.locator("#tab-design").click();
  await page.locator(".design-sidebar .design-tree").waitFor();
});

after(async () => {
  if (app !== undefined) await quit(app);
  if (standin !== undefined) await standin.close();
});

const sidebar = () => page.locator(".design-sidebar");

test("the repo row counts its unplanned tasks, and the fold lists them", opts, async () => {
  await sidebar().locator(".tree-repo .tree-unplanned", { hasText: "unplanned 2" }).waitFor();
  await sidebar().getByRole("button", { name: "Unfold unplanned tasks of jkb" }).click();
  const fold = sidebar().getByRole("group", { name: "Unplanned tasks of jkb" });
  await fold.getByRole("button", { name: "Loose one" }).waitFor();
  await fold.getByRole("button", { name: "Loose two" }).waitFor();
});

test("an unplanned task opens in the Task pane", opts, async () => {
  await sidebar().getByRole("group", { name: "Unplanned tasks of jkb" }).getByRole("button", { name: "Loose one" }).click();
  await page.locator(".unplanned-view .task-pane h2", { hasText: "Loose one" }).waitFor();
});

test("Move to sprint › Open work › Inbox sends exactly one task.move, and the count is read again", opts, async () => {
  const pane = page.locator(".unplanned-view .task-pane");
  await pane.getByRole("combobox", { name: "Move to" }).selectOption("inbox");
  await pane.getByRole("button", { name: "Move", exact: true }).click();
  await sidebar().locator(".tree-repo .tree-unplanned", { hasText: "unplanned 1" }).waitFor();
  assert.deepEqual(moves, [{ op: "task.move", uid: "task:u1", under: "step:inbox@jkb" }]);
});

test("a finding sits under its origin, marked and at no subtask depth, and the origin's pane lists it", opts, async () => {
  await sidebar().getByRole("button", { name: DESIGN.title, exact: true }).click();
  await page.locator("#view-tasks").click();
  const rows = page.locator("#view-pane-tasks .plan-tasks > li");
  await rows.nth(2).waitFor();
  const drawn = await rows.evaluateAll((lis) =>
    lis.map((li) => {
      const b = li.querySelector("button.plan-task");
      return {
        title: li.querySelector(".task-title")?.textContent,
        finding: li.classList.contains("task-finding"),
        of: b?.getAttribute("data-finding-of") ?? null,
        marker: li.querySelector(".finding-marker") !== null,
        pad: b?.style.paddingLeft,
      };
    }),
  );
  assert.deepEqual(
    drawn.map((r) => [r.title, r.finding, r.of, r.marker]),
    [
      [ORIGIN.title, false, null, false],
      [FINDING.title, true, ORIGIN.uid, true],
      [OTHER.title, false, null, false],
    ],
  );
  assert.equal(drawn[1].pad, drawn[0].pad, "the finding is at its own depth (0), not a subtask's");

  await rows.nth(0).locator("button.plan-task").click();
  const findings = page.locator("#view-pane-tasks .task-pane .task-findings");
  await findings.waitFor();
  assert.equal(await findings.locator(".finding-round h4").first().textContent(), ROUND);
  assert.match(await findings.locator("li").first().textContent(), /must-fix.*breaks on empty repos/);
});

test("the Milestones view reads each milestone's progress and each sprint's size against jkb's cap", opts, async () => {
  plansNow = MILESTONES;
  try {
    await page.locator("#view-plans").click();
    const view = page.locator("#view-pane-plans .plans-view");
    await view.getByRole("button", { name: "Refresh milestones" }).click();
    const cards = view.locator(".plan-card");
    await cards.nth(1).waitFor();
    assert.match(await view.locator("h2").first().innerText(), /^Milestones/);
    // The tab's words, not their uppercase look (the label style is CSS).
    assert.match(await page.locator("#view-plans").textContent(), /^Milestones/, "the view's tab");
    const one = await cards.nth(0).innerText();
    assert.match(one, /0 of 3 tasks done/, "one sprint: its tasks, not \"0 of 1\"");
    assert.doesNotMatch(one, /sprint 1\./, "a lone sprint has no ordinal");
    assert.match(one, /3 of 10 open/);
    const next = await cards.nth(1).innerText();
    assert.match(next, /1 of 3 sprints done/);
    assert.match(next, /sprint 2\. Build the views/);
    assert.match(next, /10 of 10 open/);
    assert.equal(await cards.nth(1).locator('.sprint-size[data-full="true"]').count(), 1, "only the full sprint is marked");
    await shoot(page, "design-milestones");
  } finally {
    plansNow = PLANS;
  }
  await page.locator("#view-pane-plans").getByRole("button", { name: "Refresh milestones" }).click();
  await page.locator("#view-pane-plans .plan-card").nth(1).waitFor({ state: "detached" });
});

test("an opened queue milestone lists its sprint with its size, and its row reads its progress in tasks", opts, async () => {
  await page.locator("#tab-tasks").click();
  await viewTo("Queue");
  const entry = tasks().locator(".queue-row").first();
  await entry.waitFor();
  assert.equal((await entry.locator(".queue-kind").innerText()).trim(), "milestone");
  assert.match(await entry.locator(".queue-progress").innerText(), /\d+ of \d+ tasks done/, "one sprint: counted in tasks");
  await entry.getByRole("button", { name: "▸" }).click();
  await entry.locator(".queue-steps .sprint-size").waitFor();
  assert.match(await entry.locator(".queue-steps").innerText(), /1 of 10 open/);
  await shoot(page, "queue-milestone-sprints");
  await entry.getByRole("button", { name: "▾" }).click();
  await page.locator("#tab-design").click();
});

// ---- Show finished ------------------------------------------------------------------------------------

const tasks = () => page.locator("#pane-tasks");
const showFinished = () => tasks().getByRole("button", { name: /^Show finished/ });
const viewTo = async (name) => tasks().getByRole("group", { name: "View" }).getByRole("button", { name, exact: true }).click();
const pressed = async (button) => (await button.getAttribute("aria-pressed")) === "true";

/**
 * A task's row in `within`, by its title: the button that opens it, by its whole accessible name. Never
 * by text: every cut title carries a hidden hover sentence ("The full name: …") that a text locator
 * also matches, and a hidden match neither shows nor proves the row is drawn.
 */
const row = (within, t) => within.getByRole("button", { name: t.title, exact: true });
/** The same in an opened queue plan, whose rows (the design's task rows) name the status first. */
const planRow = (within, t) => within.getByRole("button", { name: `${t.status} ${t.title}`, exact: true });

/** Whether the done task is drawn in the view on screen, waiting for the live one first. */
async function landedDrawn(view) {
  let within = tasks();
  let find = row;
  if (view === "Queue") {
    within = tasks().locator(".queue-steps");
    find = planRow;
    if ((await within.count()) === 0) await tasks().locator(".queue-row").first().getByRole("button", { expanded: false }).click();
  }
  await find(within, LIVE).first().waitFor();
  await page.waitForTimeout(200);
  return (await find(within, LANDED).count()) > 0;
}

test("Tasks opens with Show finished off: the done task is in none of the four views, and the button counts it", opts, async () => {
  await page.locator("#tab-tasks").click();
  await tasks().locator(".queue-row").first().waitFor();
  const button = showFinished();
  assert.equal(await pressed(button), false, "off by default");
  assert.equal((await button.textContent()).trim(), "Show finished (1)");
  assert.match(await button.getAttribute("aria-description"), /Finished work is hidden: 1 task that landed on its branch/);
  // The button never moves between views (review r1): its left edge is measured in each.
  const lefts = {};
  for (const view of ["Queue", "Milestones", "Board", "List"]) {
    await viewTo(view);
    assert.equal(await landedDrawn(view), false, `${view} leaves the done task out`);
    lefts[view] = (await showFinished().boundingBox())?.x;
    await shoot(page, `tasks-${view.toLowerCase()}-finished-off`);
  }
  assert.ok(typeof lefts.Queue === "number", "the button is drawn");
  assert.deepEqual(Object.values(lefts), [lefts.Queue, lefts.Queue, lefts.Queue, lefts.Queue], `the same place in every view: ${JSON.stringify(lefts)}`);
  assert.ok(boards.length > 0 && boards.every((b) => b.settled !== true), "finished work was never asked for");
  assert.equal(await tasks().getByRole("button", { name: /Finished too/ }).count(), 0, "the filter bar's Finished too is gone");
});

test("pressing Show finished shows the done task in all four views, under the same label", opts, async () => {
  await viewTo("Queue");
  await showFinished().click();
  assert.equal(await pressed(showFinished()), true);
  assert.equal((await showFinished().textContent()).trim(), "Show finished (1)", "the label stays while pressed");
  for (const view of ["Queue", "Milestones", "Board", "List"]) {
    await viewTo(view);
    if (view !== "Queue") await row(tasks(), LANDED).first().waitFor();
    assert.equal(await landedDrawn(view), true, `${view} shows the done task`);
    await shoot(page, `tasks-${view.toLowerCase()}-finished-on`);
  }
  assert.equal(boards.at(-1).settled, true, "the board asked for the finished work");
});

test("the choice outlives a reload and a repository change", opts, async () => {
  await page.reload();
  await page.waitForSelector('[role="tablist"]');
  await page.locator("#tab-tasks").click();
  await showFinished().waitFor();
  assert.equal(await pressed(showFinished()), true, "kept across a reload");
  await tasks().getByRole("combobox", { name: "Repository" }).selectOption({ label: "Every repository" });
  await page.waitForTimeout(200);
  assert.equal(await pressed(showFinished()), true, "kept across a repository change");
});

test("a session's Work sub-tab leaves out a landing whose work has all landed while Show finished is off", opts, async () => {
  // The repository's answer, known: fleet/open has work trunk lacks; fleet/merged is spent — every
  // commit already in trunk, every task landed. Main's checkout and branch reads answer through
  // stand-in handlers (the host jkb is never run); an UNKNOWN branch is never folded, so this case
  // needs a known spent state.
  const sha = "a".repeat(40);
  const facts = (name, ahead) => ({
    name, local: sha, remote: sha, exists: "both", ahead, unpushed: 0,
    merged: { evidence: "none", commit: null, pr: null, reason: null }, pr: null,
  });
  const branches = { state: "read", top: "/home/vscode/repos/jkb", trunk: { name: "main", ref: "origin/main" }, branches: [facts("fleet/open", 2), facts("fleet/merged", 0)] };
  await app.evaluate(({ ipcMain }, fx) => {
    ipcMain.removeHandler("jkb:sessions:place");
    ipcMain.handle("jkb:sessions:place", () => ({ ok: true, value: fx.place }));
    ipcMain.removeHandler("jkb:code:branches");
    ipcMain.handle("jkb:code:branches", (_e, _dir, names) => ({ ok: true, value: { ...fx.branches, branches: fx.branches.branches.filter((b) => names.includes(b.name)) } }));
  }, { place: { root: branches.top, repo: "jkb", branch: "fleet/open" }, branches });
  await page.getByRole("tab", { name: "Sessions", exact: true }).click();
  const pane = page.locator("#pane-sessions");
  // Read the checkouts again, through the stand-in.
  await pane.getByRole("button", { name: "Refresh", exact: true }).click();
  await pane.locator(".session-chip").first().click();
  await pane.getByRole("tablist", { name: "Session", exact: true }).getByRole("tab", { name: "Work", exact: true }).click();
  // The staging frame is the list view; the sub-tab opens on the floor.
  await pane.getByRole("button", { name: "Everything as a list", exact: true }).click();
  const work = pane.locator(".work-tree");
  // The staging frame names each branch's section by the branch (WorkPage's BranchSection).
  await work.getByRole("region", { name: "Staging branch fleet/open" }).waitFor();
  const button = work.getByRole("button", { name: /^Show finished/ });
  assert.equal(await pressed(button), true, "the Tasks tab's choice, shared");
  await work.locator('[aria-label="Staging branch fleet/merged"][data-state="open"]').waitFor();
  assert.match(await work.getByRole("region", { name: "Staging branch fleet/merged" }).innerText(), /0 commits not in main yet/, "its state is known: spent");
  await shoot(page, "work-finished-on");
  await button.click();
  assert.equal(await pressed(button), false);
  assert.equal(await work.getByRole("region", { name: "Staging branch fleet/merged" }).count(), 0, "the landed branch is not drawn");
  assert.equal(await work.getByRole("region", { name: "Staging branch fleet/open" }).count(), 1, "the branch with open work still is");
  assert.equal((await button.textContent()).trim(), "Show finished (1)");
  await shoot(page, "work-finished-off");
  await page.locator("#tab-tasks").click();
  assert.equal(await pressed(showFinished()), false, "and the Tasks tab follows");
});
