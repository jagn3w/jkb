//! A session's history as one journal (the Sessions tab design, "A session's history is one journal,
//! drawn three ways"): the sentences, the merged and folded rows, the quiet gaps and day breaks, the
//! filters, and the three groupings. Runs against `dist/`.

import assert from "node:assert/strict";
import test from "node:test";

import {
  ALL_CHIPS,
  cutAtWord,
  marksSummary,
  mergeMarks,
  MIN_MARK_PX,
  problemStates,
  byTask,
  dayLabel,
  decodeSessionTimeline,
  foldedProcesses,
  heldLine,
  historyView,
  journal,
  journalRows,
  lanesOf,
  DEFAULT_LANE_RANGE,
  FIRST_PAGE,
  LANE_RANGES,
  laneRange,
  MAX_TICKS,
  PROCESSES_EVENT,
  QUIET_AFTER_MS,
  rawLines,
  readOldestFirst,
  readSessionHistory,
  refusesNewest,
  rowShown,
  rowText,
  rowsBetween,
  stateWords,
  timelineOps,
} from "../dist/index.js";

const MIN = 60_000;
const H = 60 * MIN;
const D = 24 * H;
/** 2027-01-15T00:00:00Z, a Friday. */
const MIDNIGHT = 1_800_000_000_000 - 8 * H;
const NOW = MIDNIGHT + 15 * H;
const UTC = 0;

let id = 0;
/** An event as the decoder hands it on: every field. */
const ev = (over = {}) => ({
  at_ms: NOW - H,
  source: "workflow",
  id: (id += 1),
  task: "task:a",
  event: "submit_work",
  from: "implement",
  to: "review",
  actor: "swarm-implementer@agent-x",
  role: "implementer",
  reason: null,
  detail: null,
  refused: false,
  argv: null,
  outcome: null,
  exit: null,
  duration_ms: null,
  design: null,
  subject: null,
  quote: null,
  processes: null,
  ...over,
});

const titles = new Map([
  ["task:a", "Fix argv root"],
  ["task:b", "Second task"],
]);
const text = (events) => journalRows(events, titles).map(rowText);
const task = (uid, holds_claim = true) => ({ uid, title: titles.get(uid) ?? uid, status: "in_progress", holds_claim, claimed_at_ms: null, bound_agents: [] });

test("each event reads as a sentence naming who acted and what it touched", () => {
  assert.deepEqual(text([ev({ event: "approve_design", from: "design_review", to: "implement", actor: "operator", role: "operator" })]), [
    "Design approved by you — Fix argv root",
  ]);
  assert.deepEqual(text([ev({ source: "review", event: "recorded", detail: "reviews/task-a/r3: 2 must-fix", actor: "operator" })]), [
    "Review round 3: 2 must-fix — Fix argv root",
  ]);
  assert.deepEqual(text([ev({ source: "review", event: "recorded", detail: "reviews/x/r1: 0 must-fix" })]), ["Review round 1: clean — Fix argv root"]);
  assert.deepEqual(text([ev({ source: "review", event: "waived", detail: null })]), ["Review waived — Fix argv root"]);
  assert.deepEqual(text([ev({ source: "exec", task: null, event: "finished", argv: ["./scripts/check.sh"], outcome: "exited", exit: 1 })]), [
    "Ran ./scripts/check.sh — exit 1",
  ]);
  // A finished run says how long it ran.
  assert.deepEqual(text([ev({ source: "exec", task: null, event: "finished", argv: ["make"], outcome: "exited", exit: 0, duration_ms: 3 * MIN })]), ["Ran make — exit 0 in 3m"]);
  assert.deepEqual(text([ev({ source: "exec", task: null, event: "pending", argv: ["git", "commit", "-m", "a b"] })]), ['Asked to run git commit -m "a b"']);
  assert.deepEqual(text([ev({ source: "exec", task: null, event: "refused", argv: ["make"], outcome: "tree_changed", refused: true })]), [
    "Refused to run make — tree changed",
  ]);
  assert.deepEqual(text([ev({ source: "prompt", task: null, event: "discuss", detail: "Discuss: x", design: "design:d", quote: "the passage" })]), [
    "Started to discuss a passage — the passage",
  ]);
  assert.deepEqual(text([ev({ source: "status", event: "start", from: "open", to: "in_progress", role: null })]), ["Started — Fix argv root"]);
  // A phase this app has no words for still reads: its states, humanized.
  assert.deepEqual(text([ev({ event: "fire", from: "design_review", to: "implement", role: null, actor: null })]), [
    "Design review → implement — Fix argv root",
  ]);
  // A source this app does not know is kept, by its names.
  assert.deepEqual(text([ev({ source: "landing_v9", event: "grafted" })]), ["Landing v9: grafted — Fix argv root"]);
  // A title not known is the uid.
  assert.deepEqual(text([ev({ task: "task:z", role: null })]), ["Work submitted for review — task:z"]);
});

test("a workflow move and the status move it caused are one row, and nothing is lost by the wording", () => {
  const w = ev({ at_ms: NOW - H, event: "submit_work", from: "implement", to: "review", role: null });
  const s = ev({ source: "status", at_ms: NOW - H + 3, event: "submit_for_review", from: "in_progress", to: "needs_review", actor: "agent:x", role: null });
  // Another task's status move at the same moment is its own row.
  const other = ev({ source: "status", task: "task:b", at_ms: NOW - H + 1, event: "start", from: "open", to: "in_progress", role: null });
  const rows = journalRows([s, other, w], titles);
  assert.equal(rows.length, 2);
  const merged = rows.find((r) => r.task === "task:a");
  assert.deepEqual(merged.events, [s, w], "newest first");
  assert.equal(rowText(merged), "Work submitted for review — Fix argv root");
  assert.deepEqual(merged.link, { kind: "task", uid: "task:a" });
  const raw = rawLines(merged);
  assert.equal(raw.length, 2);
  assert.match(raw[0], /^status · submit_for_review · in_progress → needs_review · by agent:x/);
  assert.match(raw[1], /^workflow · submit_work · implement → review · by swarm-implementer@agent-x/);
  // Too far apart: two rows.
  assert.equal(journalRows([w, { ...s, at_ms: NOW - H + 10_000 }], titles).length, 2);
});

test("a refused move is never paired with a move beside it: it stays its own alert row, in its own words", () => {
  const w = ev({ at_ms: NOW - H, event: "submit_work", from: "implement", to: "review", role: null, actor: null });
  const refused = ev({ source: "status", at_ms: NOW - H + 500, event: "land", from: "in_progress", to: "in_progress", refused: true, role: null, actor: null });
  const rows = journalRows([w, refused], titles);
  assert.deepEqual(
    rows.map((r) => [rowText(r), r.alert, r.events.length]),
    [
      ["Refused: Landed — Fix argv root", true, 1],
      ["Work submitted for review — Fix argv root", false, 1],
    ],
  );
  // A refused workflow row is not paired with a status move either.
  const wRefused = { ...w, refused: true };
  const s = ev({ source: "status", at_ms: NOW - H + 1, event: "submit_for_review", from: "in_progress", to: "needs_review", role: null, actor: null });
  assert.deepEqual(
    journalRows([wRefused, s], titles).map((r) => [rowText(r), r.alert]),
    [
      ["Submitted for review — Fix argv root", false],
      ["Refused: Work submitted for review — Fix argv root", true],
    ],
  );
});

test("a refused move and a failed run are problems; a clean run is not", () => {
  const rows = journalRows(
    [
      ev({ source: "status", event: "land", from: "needs_review", to: "needs_review", refused: true, at_ms: NOW - 3 * MIN }),
      ev({ source: "exec", event: "finished", argv: ["x"], outcome: "exited", exit: 2, at_ms: NOW - 2 * MIN }),
      ev({ source: "exec", event: "finished", argv: ["x"], outcome: "timed_out", exit: null, at_ms: NOW - MIN - 1 }),
      ev({ source: "exec", event: "finished", argv: ["y"], outcome: "exited", exit: 0, at_ms: NOW - MIN }),
    ],
    titles,
  );
  assert.deepEqual(
    rows.map((r) => [r.kind, r.alert]),
    [
      ["runs", false],
      ["runs", true],
      ["runs", true],
      ["moves", true],
    ],
  );
  assert.match(rowText(rows[3]), /^Refused: Landed/);
  assert.match(rowText(rows[1]), /— timed out — Fix argv root$/);
  assert.match(rowText(rows[2]), /^Ran x — exit 2/);
  assert.deepEqual(rows[0].link, { kind: "run", id: `exec-${rows[0].events[0].id}` });
});

test("session starts, ends and claims fold into one muted line", () => {
  const start = ev({ source: "session", task: null, event: "start", detail: "startup", at_ms: NOW - 10 * MIN, actor: "s", role: null });
  const c1 = ev({ source: "claim", event: "claimed", task: "task:a", at_ms: NOW - 9 * MIN, role: null });
  const c2 = ev({ source: "claim", event: "claimed", task: "task:b", at_ms: NOW - 8 * MIN, role: null });
  const move = ev({ at_ms: NOW - 5 * MIN });
  const end = ev({ source: "session", task: null, event: "end", detail: "other", at_ms: NOW - MIN, actor: "s", role: null });
  const rows = journalRows([start, c1, c2, move, end], titles);
  assert.deepEqual(
    rows.map((r) => [rowText(r), r.muted]),
    [
      ["Session ended", true],
      ["Work submitted for review by implementer — Fix argv root", false],
      ["Session started · claimed 2 tasks", true],
    ],
  );
  assert.equal(rows[2].task, null, "a fold over several tasks is the session's");
  const one = journalRows([ev({ source: "session", task: null, event: "start", detail: "resume", role: null }), { ...c1, at_ms: NOW }], titles);
  assert.deepEqual(one.map(rowText), ["Session resumed · claimed Fix argv root"]);
});

test("a run of process starts and ends jkb folded reads as its counts, in the session's muted line", () => {
  const folded = (started, ended, at_ms) =>
    ev({
      source: "session",
      task: null,
      event: PROCESSES_EVENT,
      detail: `${started} process starts and ${ended} ends`,
      at_ms,
      actor: "s",
      role: null,
      processes: { started, ended, first_ms: at_ms - H, last_ms: at_ms },
    });
  const c1 = ev({ source: "claim", event: "claimed", task: "task:a", at_ms: NOW - 9 * MIN, role: null });
  const move = ev({ at_ms: NOW - 5 * MIN });
  const rows = journalRows([folded(3400, 3400, NOW - 10 * MIN), c1, move, folded(2, 1, NOW - MIN)], titles);
  assert.deepEqual(
    rows.map((r) => [rowText(r), r.muted]),
    [
      ["Session started twice and ended once", true],
      ["Work submitted for review by implementer — Fix argv root", false],
      ["Session started and ended 3,400 times · claimed Fix argv root", true],
    ],
  );
  assert.deepEqual(foldedProcesses(rows[2]), { started: 3400, ended: 3400 });
  assert.deepEqual(foldedProcesses(rows[0]), { started: 2, ended: 1 });
  assert.equal(foldedProcesses(rows[1]), null, "a row with no folded run");
  assert.equal(foldedProcesses({ events: [ev({ source: "session", task: null, event: "start", role: null })] }), null, "a lone start is not a fold");
  assert.deepEqual(journalRows([folded(3, 0, NOW)], titles).map(rowText), ["Session started 3 times"]);
  assert.deepEqual(journalRows([folded(0, 3, NOW)], titles).map(rowText), ["Session ended 3 times"]);
  assert.match(rawLines(rows[0])[0], /2 process starts and 1 ends/, "the raw line keeps the counts");
});

test("the journal is newest first, with day breaks and a quiet row for a gap of 30 minutes or more", () => {
  const rows = journalRows(
    [
      ev({ at_ms: NOW - MIN }),
      ev({ at_ms: NOW - MIN - QUIET_AFTER_MS + 1, event: "rework" }), // 29m59s: not quiet
      ev({ at_ms: NOW - MIN - QUIET_AFTER_MS + 1 - 42 * MIN, event: "cancel" }), // 42m: quiet
      ev({ at_ms: MIDNIGHT - 2 * D + 14 * H, event: "reopen" }), // two days before: a day break
    ],
    titles,
  );
  const items = journal(rows, { filter: ALL_CHIPS, now_ms: NOW, offset_min: UTC });
  assert.deepEqual(
    items.map((i) => (i.kind === "row" ? `row ${i.row.events[0].event}` : i.kind === "day" ? `day ${i.label}` : i.label)),
    ["day Today", "row submit_work", "row rework", "— 42m quiet —", "row cancel", "— 1d23h quiet —", "day Wed 13 Jan", "row reopen"],
  );
});

test("a day label is Today, or the weekday and date, with the year when it is another; in local time", () => {
  assert.equal(dayLabel(NOW, NOW, UTC), "Today");
  assert.equal(dayLabel(MIDNIGHT - 1, NOW, UTC), "Thu 14 Jan");
  assert.equal(dayLabel(MIDNIGHT - 400 * D, NOW, UTC), "Thu 11 Dec 2025");
  // One minute before UTC midnight is already tomorrow two hours east.
  assert.equal(dayLabel(MIDNIGHT - MIN, MIDNIGHT + H, 120), "Today");
});

test("the chips toggle each kind, Problems shows problems whatever their kind, and gaps survive filtering", () => {
  const rows = journalRows(
    [
      ev({ at_ms: NOW - 5 * H }),
      ev({ source: "exec", event: "finished", argv: ["ok"], outcome: "exited", exit: 0, at_ms: NOW - 4 * H }),
      ev({ source: "exec", event: "finished", argv: ["bad"], outcome: "exited", exit: 1, at_ms: NOW - 3 * H }),
      ev({ source: "prompt", task: null, event: "new", detail: "go", at_ms: NOW - 2 * H }),
      ev({ source: "review", event: "recorded", detail: "r/r1: 0 must-fix", at_ms: NOW - H }),
    ],
    titles,
  );
  const kinds = (filter, task) => journal(rows, { filter, task, now_ms: NOW, offset_min: UTC }).filter((i) => i.kind === "row").map((i) => i.row.kind + (i.row.alert ? "!" : ""));
  assert.deepEqual(kinds(ALL_CHIPS), ["reviews", "prompts", "runs!", "runs", "moves"]);
  assert.deepEqual(kinds({ ...ALL_CHIPS, runs: false, prompts: false }), ["reviews", "runs!", "moves"], "a failed run is a problem");
  assert.deepEqual(kinds({ ...ALL_CHIPS, problems: false }), ["reviews", "prompts", "runs", "moves"]);
  assert.deepEqual(kinds(ALL_CHIPS, "task:b"), []);
  assert.equal(rowShown(rows[0], ALL_CHIPS, "task:a"), true);
  // Two gaps with every row between them hidden are drawn as one, the longer; none heads or ends it.
  const shown = journal(rows, { filter: { ...ALL_CHIPS, runs: false, prompts: false, problems: false }, now_ms: NOW, offset_min: UTC });
  assert.deepEqual(
    shown.map((i) => (i.kind === "row" ? i.row.kind : i.kind)),
    ["day", "reviews", "quiet", "moves"],
  );
  assert.equal(journal(rows, { filter: { ...ALL_CHIPS, moves: false, runs: false, prompts: false, problems: false }, now_ms: NOW, offset_min: UTC }).at(-1).kind, "row");
});

test("by task: a block per held task in jkb's order, then other tasks, then the session's own rows", () => {
  const rows = journalRows(
    [
      ev({ task: "task:b", at_ms: NOW - 3 * H }),
      ev({ task: "task:z", at_ms: NOW - 2 * H }),
      ev({ source: "prompt", task: null, event: "new", detail: "x", at_ms: NOW - H }),
    ],
    titles,
  );
  const blocks = byTask(rows, [task("task:a"), task("task:b"), task("task:c", false)]);
  assert.deepEqual(
    blocks.map((b) => [b.uid, b.held, b.rows.length]),
    [
      ["task:a", true, 0],
      ["task:b", true, 1],
      ["task:z", false, 1],
      [null, false, 1],
    ],
    "a task neither held nor acted on has no block",
  );
});

test("lanes: one per block, an axis to now with at most a dozen hour ticks and a band per day", () => {
  const rows = journalRows([ev({ task: "task:a", at_ms: NOW - 30 * H }), ev({ source: "exec", task: null, event: "running", argv: ["x"], at_ms: NOW - H })], titles);
  const l = lanesOf(rows, [task("task:a")], NOW, UTC);
  assert.deepEqual(
    l.lanes.map((x) => [x.uid, x.marks.length]),
    [
      ["task:a", 1],
      [null, 1],
    ],
  );
  assert.equal(l.start_ms, NOW - 30 * H);
  assert.equal(l.end_ms, NOW);
  assert.ok(l.ticks.length <= MAX_TICKS && l.ticks.length > 0, `${l.ticks.length}`);
  assert.ok(l.ticks.every((t) => t.at_ms % (3 * H) === 0), "ticks on the hour, a step apart");
  assert.deepEqual(
    l.days.map((d) => d.label),
    ["Thu 14 Jan", "Today"],
  );
  assert.equal(l.days[0].start_ms, l.start_ms);
  assert.equal(l.days[1].start_ms, MIDNIGHT);
  assert.match(l.lanes[1].marks[0].text, /^14:00 Running x$/);
  // A selected range is a journal of its rows.
  assert.deepEqual(rowsBetween(rows, NOW, NOW - 2 * H), [rows[0]]);
});

test("the header's words: held tasks with their phase and since, and stalled as an alert", () => {
  assert.equal(heldLine({ title: "T", phase: "design_review", status: "in_progress", claimed_at_ms: MIDNIGHT + 14 * H + 2 * MIN }, UTC), "T — design review — since 14:02");
  assert.equal(heldLine({ title: "T", phase: null, status: null, claimed_at_ms: null }, UTC), "T — no phase");
  assert.deepEqual(stateWords({ state: "live", stalled: true, stalled_for_ms: 42 * MIN }), { text: "stalled 42m", alert: true });
  assert.deepEqual(stateWords({ state: "ended", stalled: false, stalled_for_ms: null }), { text: "ended", alert: false });
  assert.equal(historyView("lanes"), "lanes");
  assert.equal(historyView("swimlanes"), "journal");
  assert.equal(historyView(null), "journal");
});

test("the newest-first page is asked by newest and before, and its new fields decode where sent and absent elsewhere", () => {
  assert.deepEqual(timelineOps.sessionNewest("s"), { op: "timeline.session", session: "s", newest: true });
  assert.deepEqual(timelineOps.sessionNewest("s", "5.exec.1"), { op: "timeline.session", session: "s", before: "5.exec.1" });
  const summary = { session: "s", state: "live", cwd: null, started_at_ms: null, ended_at_ms: null, claims: 0, last_event_ms: null, stalled: false, stalled_for_ms: null };
  const wire = (e) => decodeSessionTimeline({ ok: true, value: { result: "timeline_session", timeline: { summary, tasks: [], events: [e], next: null } } });
  const { argv, outcome, exit, design, subject, quote, refused, ...older } = ev({ source: "status" });
  const old = wire(older);
  assert.equal(old.ok, true, "an older daemon's event");
  assert.deepEqual([old.value.events[0].argv, old.value.events[0].exit, old.value.events[0].quote], [null, null, null]);
  const run = wire({ ...older, source: "exec", argv: ["a", "b"], outcome: "exited", exit: 3 });
  assert.deepEqual([run.value.events[0].argv, run.value.events[0].outcome, run.value.events[0].exit], [["a", "b"], "exited", 3]);
  assert.equal(wire({ ...older, argv: [1] }).ok, false, "a malformed argv is refused");
  assert.equal(wire({ ...older, exit: "1" }).ok, false);
  // A folded run of process starts and ends: its counts where sent, null from an older daemon.
  const { processes: _absent, ...noFold } = older;
  assert.equal(wire(noFold).value.events[0].processes, null);
  const fold = { started: 5, ended: 4, first_ms: 1, last_ms: 9 };
  const sent = wire({ ...noFold, source: "session", event: PROCESSES_EVENT, processes: fold });
  assert.deepEqual(sent.value.events[0].processes, fold);
  assert.equal(wire({ ...noFold, processes: { started: "5", ended: 4, first_ms: 1, last_ms: 9 } }).ok, false, "a malformed fold is refused");
  assert.equal(wire({ ...noFold, processes: 3 }).ok, false);
});

// ---- an older jkb serve -----------------------------------------------------------------------

/** What an older `jkb serve` answers to the newest-first page: serde's own words, as `bad_request`. */
const REFUSED = { ok: false, error: { code: "bad_request", message: "unknown field `newest`, expected `session` or `after` at line 1 column 60" } };
const summaryOf = (session) => ({ session, state: "live", cwd: null, started_at_ms: null, ended_at_ms: null, claims: 0, last_event_ms: null, stalled: false, stalled_for_ms: null });
/** `n` oldest-first pages of two events each, page `i` holding ids 2i and 2i+1, task `task:p<i>`. */
const oldPages = (n) =>
  Array.from({ length: n }, (_, i) => ({
    summary: summaryOf("s"),
    tasks: [task(`task:p${i}`, false)],
    events: [ev({ id: 2 * i, at_ms: NOW + 2 * i }), ev({ id: 2 * i + 1, at_ms: NOW + 2 * i + 1 })],
    next: i + 1 < n ? `c${i + 1}` : null,
  }));
const asker = (pages) => {
  const asked = [];
  const ask = async (after) => {
    asked.push(after);
    return { ok: true, value: pages[after === undefined ? 0 : Number(after.slice(1))] };
  };
  return { ask, asked };
};

test("an older jkb serve refusing the newest-first page is told apart from every other refusal", () => {
  assert.equal(refusesNewest(REFUSED.error), true);
  assert.equal(refusesNewest({ code: "bad_request", message: "unknown field `before`, expected …" }), true);
  assert.equal(refusesNewest({ code: "bad_request", message: "unknown field `extra`" }), false);
  assert.equal(refusesNewest({ code: "invalid", message: "unknown field `newest`" }), false, "only the parse refusal");
});

test("the fallback walks the oldest-first pages to the end and shows them newest first", async () => {
  const { ask, asked } = asker(oldPages(3));
  const got = await readOldestFirst(ask);
  assert.equal(got.ok, true);
  assert.deepEqual(asked, [undefined, "c1", "c2"]);
  assert.deepEqual(got.value.timeline.events.map((e) => e.id), [5, 4, 3, 2, 1, 0], "newest first");
  assert.deepEqual(got.value.timeline.tasks.map((t) => t.uid), ["task:p0", "task:p1", "task:p2"]);
  assert.equal(got.value.timeline.next, null);
  assert.equal(got.value.cut, "none");
  // Kept to the newest pages: the oldest are let go, and it says so.
  const kept = await readOldestFirst(asker(oldPages(5)).ask, 2);
  assert.deepEqual(kept.value.timeline.events.map((e) => e.id), [9, 8, 7, 6]);
  assert.equal(kept.value.cut, "older");
  // Stopped before the end: the newest are not shown, and it says so.
  const stopped = await readOldestFirst(asker(oldPages(5)).ask, 20, 3);
  assert.deepEqual(stopped.value.timeline.events.map((e) => e.id), [5, 4, 3, 2, 1, 0]);
  assert.equal(stopped.value.cut, "newer");
  // A failed page fails the read.
  const failing = await readOldestFirst(async () => ({ ok: false, error: { code: "internal", message: "gone" } }));
  assert.deepEqual(failing, { ok: false, error: { code: "internal", message: "gone" } });
});

test("a session's history falls back to the old pages only when the daemon refuses the newest-first page", async () => {
  const pages = oldPages(2);
  const answer = (timeline) => ({ ok: true, value: { result: "timeline_session", timeline } });
  const calls = [];
  const older = async (request) => {
    calls.push(request);
    if (request.newest === true || request.before !== undefined) return REFUSED;
    return answer(pages[request.after === undefined ? 0 : 1]);
  };
  const got = await readSessionHistory(older, "s");
  assert.equal(got.ok, true);
  assert.deepEqual(got.value.older, { cut: "none" });
  assert.deepEqual(got.value.timeline.events.map((e) => e.id), [3, 2, 1, 0]);
  assert.deepEqual(calls, [
    { op: "timeline.session", session: "s", newest: true },
    { op: "timeline.session", session: "s" },
    { op: "timeline.session", session: "s", after: "c1" },
  ]);
  // A current daemon: its newest page, and no fallback.
  const current = await readSessionHistory(async () => answer(pages[1]), "s");
  assert.equal(current.value.older, null);
  // Any other refusal is the history's failure, not a fallback.
  const denied = { ok: false, error: { code: "unauthorized", message: "no" } };
  assert.deepEqual(await readSessionHistory(async () => denied, "s"), denied);
});

test("lanes at a long session's scale: 24 hours by default, finished groups folded, idle finished tasks counted, open work first", () => {
  const hold = (uid, group, phase = "implement", status = "in_progress") => ({ uid, title: uid, group, phase, status });
  const at = (uid, ago) => ev({ task: uid, at_ms: NOW - ago, id: (id += 1) });
  const events = [
    at("t:open1", 2 * H),
    at("t:open2", 30 * H), // outside the default 24 hours
    at("t:done1", 5 * H),
    at("t:done2", 6 * H),
    at("t:old", 4 * D), // finished, nothing in the window, nothing open in its group
    at("t:newer", H),
  ];
  const rows = journalRows(events, titles);
  const tasks = ["t:open1", "t:open2", "t:done1", "t:done2", "t:old", "t:newer"].map((u) => task(u));
  const groups = [
    hold("t:open1", "lead:t:open1"),
    hold("t:open2", "lead:t:open1", "landed", "done"),
    hold("t:done1", "lead:t:done1", "landed", "done"),
    hold("t:done2", "lead:t:done1", "cancelled", "cancelled"),
    hold("t:old", "task:t:old", "landed", "done"),
    hold("t:newer", "task:t:newer"),
  ];
  const live = lanesOf(rows, tasks, NOW, UTC, { range: DEFAULT_LANE_RANGE, live: true, groups });
  assert.equal(DEFAULT_LANE_RANGE, "24h");
  assert.deepEqual([live.start_ms, live.end_ms], [NOW - 24 * H, NOW], "the last 24 hours, ending now for a live session");
  assert.ok(live.ticks.every((t) => t.at_ms >= live.start_ms && t.at_ms <= live.end_ms), "the axis spans the window only");
  assert.equal(live.days[0].start_ms, live.start_ms);
  assert.equal(live.outside, 2, "two rows lie outside the range");
  assert.deepEqual(
    live.lanes.map((l) => [l.key, l.marks.length, l.folded === null ? null : l.folded.landed]),
    [
      ["t:newer", 1, null],
      ["t:open1", 1, null],
      ["t:open2", 0, null],
      ["group:lead:t:done1", 2, 1],
    ],
    "open groups first, newest mark first, open lanes before finished ones; a finished group is one lane with all its marks",
  );
  assert.deepEqual(live.lanes[3].folded.titles, ["t:done1", "t:done2"]);
  assert.equal(live.hidden, 1, "the old finished task gets no lane, and is counted");

  // Opened, the folded group is a lane per task; "all" brings the idle one back.
  const opened = lanesOf(rows, tasks, NOW, UTC, { range: "24h", live: true, groups, opened: new Set(["lead:t:done1"]) });
  assert.deepEqual(opened.lanes.slice(3).map((l) => l.key), ["t:done1", "t:done2"]);
  const all = lanesOf(rows, tasks, NOW, UTC, { range: "all", live: true, groups });
  assert.equal(all.start_ms, NOW - 4 * D);
  assert.equal(all.outside, 0);
  assert.ok(all.lanes.some((l) => l.key === "task:t:old" || l.key === "group:task:t:old"), "all: every finished task has a place");

  // An ended session's window ends at its newest row, never before its oldest.
  const ended = lanesOf(rows, tasks, NOW + 10 * D, UTC, { range: "6h", live: false, groups });
  assert.deepEqual([ended.start_ms, ended.end_ms], [NOW - 7 * H, NOW - H]);
  const short = lanesOf(rows.filter((r) => r.task === "t:open1"), tasks, NOW, UTC, { range: "3d", live: true, groups });
  assert.equal(short.start_ms, NOW - 2 * H, "never longer than the session");
  // A zoom is an explicit window.
  const zoom = lanesOf(rows, tasks, NOW, UTC, { range: { from_ms: NOW - 3 * H, to_ms: NOW - 90 * MIN }, groups });
  assert.deepEqual([zoom.start_ms, zoom.end_ms, zoom.outside], [NOW - 3 * H, NOW - 90 * MIN, 5]);
  // Outside, split by side: "N events before this range" and "M after it".
  assert.deepEqual([live.before, live.after], [2, 0]);
  assert.deepEqual([zoom.before, zoom.after], [4, 1], "a zoom ending before now has rows after it");
  assert.deepEqual([all.before, all.after], [0, 0]);
  // Without options, as before: every lane over all of the time.
  const plain = lanesOf(rows, tasks, NOW, UTC);
  assert.equal(plain.start_ms, NOW - 4 * D);
  assert.equal(plain.lanes.length, 6);
  assert.equal(laneRange("3d"), "3d");
  assert.equal(laneRange("bogus"), "24h");
  assert.deepEqual(LANE_RANGES, ["6h", "24h", "3d", "all"]);
});

test("a short first page: the newest-first read asks for a limit, and an older jkb serve is read whole", async () => {
  assert.deepEqual(timelineOps.sessionNewest("s", undefined, 100), { op: "timeline.session", session: "s", newest: true, limit: 100 });
  assert.deepEqual(timelineOps.sessionNewest("s", "c", 100), { op: "timeline.session", session: "s", before: "c", limit: 100 });
  assert.equal(FIRST_PAGE, 100);
  const asked = [];
  const call = async (r) => {
    asked.push(r);
    if (r.limit !== undefined) return { ok: false, error: { code: "bad_request", message: "unknown field `limit`, expected one of ..." } };
    return { ok: false, error: { code: "internal", message: "stop" } };
  };
  await readSessionHistory(call, "s", 100);
  assert.deepEqual(asked.map((r) => r.limit), [100, undefined], "refused for its limit: asked again without it");
});

test("marks closer than their own width merge into one counted mark; a lane says what its marks are", () => {
  const mark = (key, at_ms, kind = "runs", alert = false, problem = null) => ({ key, at_ms, kind, alert, problem, text: key });
  const marks = [mark("a", 0), mark("b", 10), mark("c", 50, "prompts"), mark("d", 500, "runs", true, "open"), mark("e", 505, "runs", true, "resolved")];
  // 1000 ms over 100 px: 10 ms a pixel, so 8 px is 80 ms.
  const c = mergeMarks(marks, 0, 1000, 100);
  assert.deepEqual(c.map((x) => [x.key, x.marks.length, x.kind, x.problem]), [
    ["a", 3, null, null],
    ["d", 2, "runs", "open"],
  ]);
  assert.equal(MIN_MARK_PX, 8);
  // Wide enough, nothing merges.
  assert.equal(mergeMarks(marks, 0, 1000, 10_000).length, 5);
  assert.equal(marksSummary(marks), "2 runs · 1 prompt · 1 open problem · 1 resolved problem");
  assert.equal(marksSummary([]), "");
});

test("a problem is open until a later row of the same subject goes through", () => {
  const run = (id, at_ms, exit, argv = ["./scripts/check.sh"]) => ({ ...ev({ id, at_ms, source: "exec", event: "finished", task: null }), argv, outcome: "exited", exit, duration_ms: 1000 });
  const rows = journalRows([run(1, 1000, 1), run(2, 2000, 0), run(3, 3000, 1, ["./scripts/test.sh"])], new Map());
  const states = problemStates(rows);
  const byCmd = (cmd) => rows.find((r) => r.alert && r.parts.some((p) => p.text === cmd));
  assert.equal(states.get(byCmd("./scripts/check.sh").key), "resolved", "the same command later exited 0");
  assert.equal(states.get(byCmd("./scripts/test.sh").key), "open", "nothing put the other right");
  assert.equal(states.size, 2, "only problems have a state");
});

test("a chip's text is cut at a word, never mid-word", () => {
  assert.equal(cutAtWord("short", 20), "short");
  assert.equal(cutAtWord("Landing gate runs the Electron smokes on every landing", 30), "Landing gate runs the…");
  assert.equal(cutAtWord("Supercalifragilistic", 10), "Supercali…", "one long word is cut where it must be");
});
