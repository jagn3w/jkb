//! The Tasks tab's queue without a window: what moved and by how much, a proposal's diff rows, the stale
//! banner's words, a plan's progress bar, what Execute starts, and the terminal Re-rank opens — run for
//! real against a stand-in `claude`. Execute is today's *Play*: it pins nothing unless a strategy was
//! picked.
//
// Bundled with esbuild, as in plan.test.mjs.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-queue-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry, name = path.basename(entry)) {
  const outfile = path.join(work, `${name}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const src = path.join(here, "..", "src");
const renderer = path.join(src, "renderer", "src");
const view = await load(path.join(renderer, "queue", "queueView.ts"));
const workState = await load(path.join(renderer, "queue", "workState.ts"));
const inFlight = await load(path.join(renderer, "queue", "inFlight.ts"));
const sendChoices = await load(path.join(renderer, "queue", "sendChoices.ts"));
const { rerankSpec, RERANK_SCRIPT } = await load(path.join(renderer, "queue", "rerank.ts"));
const { parseSpec } = await load(path.join(src, "shared", "terminal.ts"));
const fin = await load(path.join(renderer, "queue", "finished.ts"));
const choice = await load(path.join(renderer, "finished.ts"), "choice-finished.ts");

const ROOTS = { container: "jkb-dev", containerRepos: "/home/vscode/repos", hostRepos: "/Users/me/repos", hostReposReal: "/Users/me/repos", hostHome: "/Users/me" };
const UUID = "0f8fad5b-d9cb-469f-a165-70867728950e";

const entry = (over = {}) => ({
  uid: "plan:a",
  kind: "plan",
  title: "Ship it",
  design: "design:d",
  repo: "jkb",
  remote: null,
  position: 0,
  pinned: false,
  unranked: false,
  here: true,
  reason: "",
  moved_from: null,
  state: "1 of 3 sprints done",
  facts: {
    steps_total: 3,
    steps_done: 1,
    open: 2,
    in_progress: 0,
    needs_review: 0,
    must_fix: 1,
    unblocks: 2,
    unblocks_entries: [],
    best_priority: null,
    created_at: "2026-12-01T00:00:00.000Z",
    changed_since_staged: false,
  },
  ...over,
});

test("what moved: up or down by its distance, new for an unranked entry, nothing for one that stayed", () => {
  assert.deepEqual(view.movedMark(entry({ position: 1, moved_from: 4 })), { dir: "up", by: 3, text: "↑3" });
  assert.deepEqual(view.movedMark(entry({ position: 3, moved_from: 1 })), { dir: "down", by: 2, text: "↓2" });
  assert.deepEqual(view.movedMark(entry({ unranked: true })), { dir: "new", by: 0, text: "new" });
  assert.equal(view.movedMark(entry({ position: 2, moved_from: 2 })), undefined);
  assert.equal(view.movedMark(entry({ moved_from: null })), undefined);
});

test("a proposal's diff rows: positions from 1, the direction and distance of each change", () => {
  const rows = view.diffRows({
    proposal: {
      seq: 3,
      at: "t",
      by: "claude",
      against: 2,
      entries: [
        { uid: "b", title: "B", reason: "unblocks A", proposed: true, pinned: false, position_now: 1, position_proposed: 0 },
        { uid: "a", title: "A", reason: "smaller", proposed: true, pinned: false, position_now: 0, position_proposed: 1 },
        { uid: "c", title: "C", reason: "", proposed: false, pinned: true, position_now: 2, position_proposed: 2 },
      ],
    },
  });
  assert.deepEqual(
    rows.map((r) => [r.uid, r.now, r.to, r.change, r.by, r.pinned, r.proposed]),
    [
      ["b", 2, 1, "up", 1, false, true],
      ["a", 1, 2, "down", 1, false, true],
      ["c", 3, 3, "same", 0, true, false],
    ],
  );
  assert.deepEqual(view.diffRows({ proposal: null }), []);
});

test("the out-of-date line counts what changed by why, each count holding its titles", () => {
  const counts = view.staleCounts([
    { uid: "a", title: "Ship it", why: "added" },
    { uid: "b", title: "Fix it", why: "changed" },
    { uid: "c", title: "Old plan", why: "gone" },
    { uid: "d", title: "Two", why: "added" },
  ]);
  assert.deepEqual(
    counts.map((c) => [c.why, c.words, c.titles]),
    [
      ["added", "2 new", ["Ship it", "Two"]],
      ["changed", "1 changed", ["Fix it"]],
      ["gone", "1 finished", ["Old plan"]],
    ],
  );
  assert.deepEqual(view.staleCounts([]), []);
});

test("an unranked queue is counted once, not marked on every row", () => {
  const entries = [entry({ reason: "" }), entry({ uid: "plan:b", reason: "first" }), entry({ uid: "plan:c", reason: "", here: false })];
  assert.equal(view.unrankedCount({ entries }), 1, "a stub keeps what it was given");
});

test("the repository picker opens on the last pick, the active session's, then the first with entries", () => {
  const repos = ["app", "jkb"];
  assert.equal(view.defaultRepository({ lastPicked: "jkb", sessionRepo: "app", repos }), "jkb");
  assert.equal(view.defaultRepository({ lastPicked: view.EVERY, sessionRepo: "app", repos }), view.EVERY, "a pick of every repository is kept");
  assert.equal(view.defaultRepository({ lastPicked: "gone", sessionRepo: "jkb", repos }), "jkb");
  assert.equal(view.defaultRepository({ lastPicked: undefined, sessionRepo: "other", repos }), "app");
  assert.equal(view.defaultRepository({ lastPicked: undefined, sessionRepo: undefined, repos: [] }), view.EVERY, "nothing else to show");
});

test("a milestone's sprints are the shared progress bar; a task, a stub, an empty milestone and a one-sprint milestone have none", () => {
  assert.deepEqual(view.stepsBar(entry()), { steps: ["sprint 1", "sprint 2", "sprint 3"], done: 1, current: null });
  assert.equal(view.stepsBar(entry({ kind: "task" })), undefined);
  assert.equal(view.stepsBar(entry({ facts: null })), undefined);
  assert.equal(view.stepsBar(entry({ facts: { ...entry().facts, steps_total: 0 } })), undefined);
  assert.equal(view.stepsBar(entry({ facts: { ...entry().facts, steps_total: 1, steps_done: 0 } })), undefined, "\"0 of 1\" says nothing");
});

test("Execute starts a plan's Play or a task's, on its design, and nothing for a stub", () => {
  assert.deepEqual(view.executeAsk(entry()), { kind: "plan", design: "design:d", plan: "plan:a", repo: "jkb" });
  assert.deepEqual(view.executeAsk(entry({ kind: "task", uid: "task:t" })), { kind: "task", design: "design:d", uid: "task:t", repo: "jkb" });
  assert.equal(view.executeAsk(entry({ here: false })), undefined);
  assert.equal(view.executeAsk(entry({ design: null })), undefined);
});

test("the tab's Execute passes the strategy picked, undefined until one is: no pin without a pick", () => {
  // `pinThenPrompt` pins nothing for `undefined` (plan.test.mjs); the tab must hand it the pick, and
  // start with none. Execute itself (plan, step or task, and the opt-ins) is queue/Execute.tsx's.
  const tab = fs.readFileSync(path.join(renderer, "tabs", "TasksTab.tsx"), "utf8");
  assert.match(tab, /const \[strategy, setStrategy\] = useState<string \| undefined>\(undefined\);/);
  assert.match(tab, /useExecute\(strategy, setNotice\)/);
  const ex = fs.readFileSync(path.join(renderer, "queue", "Execute.tsx"), "utf8");
  assert.match(ex, /planOps\.play\(target\.plan, strategy, opts\)/);
  assert.match(ex, /planOps\.playStep\(target\.step, strategy, opts\)/);
  assert.match(ex, /planOps\.playTask\(target\.uid, opts\?\.takeOver\)/);
  assert.match(ex, /pinThenPrompt\(op, narrowed\(playTarget, only\), strategy, request\)/);
  assert.match(ex, /playPlanSpec/);
  assert.match(ex, /playTaskSpec/);
});

test("moving up or down stops at the ends; the facts read short", () => {
  const v = { entries: [entry({ uid: "a" }), entry({ uid: "b" }), entry({ uid: "c" })] };
  assert.equal(view.nudged(v, "a", -1), undefined);
  assert.equal(view.nudged(v, "a", 1), 1);
  assert.equal(view.nudged(v, "c", 1), undefined);
  assert.equal(view.nudged(v, "z", 1), undefined);
  const now = Date.parse("2026-12-11T00:00:00.000Z");
  assert.equal(view.factsShort(entry().facts, now), "unblocks 2 · 1 must-fix · 10d old");
  assert.equal(view.createdWords("2026-12-01T00:00:00.000Z"), "on 2026-12-01");
  assert.equal(view.createdWords(""), "at an unknown time");
});

test("Re-rank opens Claude in the queue's repo with jkb's prompt, as positional parameters", () => {
  const prompt = "Rank the work queue of repo jkb: `x`; $(rm -rf /)";
  const spec = rerankSpec(prompt, "jkb", ROOTS, UUID);
  assert.deepEqual(spec, {
    target: "container",
    cwd: "/home/vscode/repos/jkb",
    argv: ["/bin/bash", "-lc", RERANK_SCRIPT, "claude", UUID, prompt],
    title: "Re-rank · jkb",
    sessionUuid: UUID,
  });
  assert.equal(parseSpec(spec).ok ?? true, true);
  assert.equal(rerankSpec(prompt, null, ROOTS, UUID).cwd, "/home/vscode/repos", "the global queue starts in the repos folder");

  // Run for real: the stand-in claude records what it was started with.
  const bin = path.join(work, "bin");
  fs.mkdirSync(bin, { recursive: true });
  const seen = path.join(work, "claude-args");
  fs.writeFileSync(path.join(bin, "claude"), `#!/bin/sh\nprintf '%s\\n' "$@" > ${JSON.stringify(seen)}\n`, { mode: 0o755 });
  // `-c`, not the login `-lc` the spec runs: a login profile would put its own PATH first.
  const run = spawnSync("/bin/bash", ["-c", ...spec.argv.slice(2)], { env: { ...process.env, PATH: `${bin}:${process.env.PATH}` }, encoding: "utf8" });
  assert.equal(run.status, 0, run.stderr);
  assert.equal(fs.readFileSync(seen, "utf8"), `--session-id\n${UUID}\n${prompt}\n`);
});

test("a work state is a mark, a plan's counts are words, and the state filter keeps what is in that state", () => {
  const worker = { session: "s", session_name: "fleet coordinator", agent_id: "a1", role: "implementer", agent_type: "jkb-implementer", since_ms: 0, in_tool_call: true };
  const active = { state: "active", who: [worker] };
  const claimed = { state: "claimed", holder: { claimant: "c", session: "s", session_name: "fleet coordinator", session_state: "ended" }, idle_since_ms: 0, holder_ended: true, sent: null };
  assert.equal(workState.taskShows(active, "active"), true);
  assert.equal(workState.taskShows(active, "claimed"), false);
  assert.equal(workState.taskShows(null, "all"), true);
  assert.equal(workState.taskShows(null, "waiting"), false, "no state from an older daemon: only All shows it");
  const plan = { active: 2, claimed: 0, waiting: 5, who: [worker] };
  assert.equal(workState.planCountsWords(plan), "2 being worked on · 5 waiting");
  assert.equal(workState.planShows(plan, "claimed"), false);
  assert.equal(workState.planShows(plan, "waiting"), true);
  const f = workState.workFacts(active, 1000);
  assert.equal(f.who, "jkb-implementer in session 'fleet coordinator'");
  assert.equal(f.inCall, true);
  const c = workState.workFacts(claimed, 2 * 3600 * 1000);
  assert.equal(c.ended, true);
  assert.equal(c.idle, "2h");
});

test("the most recently active session's repository: live first, then the latest seen, one that names a repository", async () => {
  const { recentRepo } = await load(path.join(renderer, "sessions", "RecentRepo.tsx"));
  const rows = [
    { session: "old", live: false, seenAt: 300 },
    { session: "live-norepo", live: true, seenAt: 100 },
    { session: "live", live: true, seenAt: 50 },
  ];
  const cards = new Map([
    ["old", { repo: "web" }],
    ["live-norepo", { repo: null }],
    ["live", { repo: "jkb" }],
  ]);
  assert.equal(recentRepo(rows, cards), "jkb");
  assert.equal(recentRepo([rows[0]], cards), "web");
  assert.equal(recentRepo([], cards), undefined);
});

const worker = (over = {}) => ({ session: "s-1", session_name: "fleet", agent_id: "a-1", role: "implementer", agent_type: "jkb-implementer", since_ms: null, in_tool_call: false, ...over });
const holder = (state, over = {}) => ({ claimant: "claude-session:s-2", session: "s-2", session_name: "night", session_state: state, ...over });

test("a refusal names who is on what, each live session once, and offers only what jkb would accept", () => {
  const v = inFlight.inFlightView({
    active: [["task:a", worker()], ["task:b", worker()]],
    claimed: [["task:c", holder("live")], ["task:d", holder("ended", { session: "s-3", session_name: "old" })]],
    waiting: ["task:e"],
    sessions: [],
  });
  assert.deepEqual(v.launched, []);
  assert.deepEqual(v.rows.map((r) => [r.uid, r.ended]), [["task:a", false], ["task:b", false], ["task:c", false], ["task:d", true]]);
  assert.match(v.rows[0].words, /jkb-implementer in session 'fleet' is on it/);
  assert.match(v.rows[3].words, /which has ended/);
  assert.deepEqual(v.sessions, [{ session: "s-1", name: "fleet" }, { session: "s-2", name: "night" }], "an ended session is never offered to open or send to");
  assert.deepEqual(v.waiting, ["task:e"]);
  assert.deepEqual(v.ended, ["task:d"]);
  assert.equal(v.takeOverStartsAll, false, "taking over the ended one leaves the rest in flight");
  const onlyEnded = inFlight.inFlightView({ active: [], claimed: [["task:d", holder("ended")]], waiting: [], sessions: [] });
  assert.equal(onlyEnded.takeOverStartsAll, true);
  assert.deepEqual(onlyEnded.sessions, []);
});

test("a session launched on the plan is drawn first, offered to open and send to, and takes nothing over", () => {
  const coordinator = worker({ session: "s-7", session_name: "coordinator", agent_id: null, role: null, agent_type: null, since_ms: new Date(2026, 11, 1, 14, 2).getTime() });
  const v = inFlight.inFlightView({
    active: [],
    claimed: [["task:d", holder("ended")]],
    waiting: ["task:e"],
    sessions: [["plan:p-1", coordinator]],
  });
  assert.equal(v.rows[0].uid, "plan:p-1", "the session's row comes before the task rows");
  assert.equal(v.rows[0].words, "session 'coordinator' is running this milestone since 14:02");
  assert.equal(v.rows[0].ended, false);
  assert.deepEqual(v.sessions[0], { session: "s-7", name: "coordinator" }, "Open and Send to name it");
  assert.deepEqual(v.launched, [{ session: "s-7", name: "coordinator" }]);
  assert.equal(v.takeOverStartsAll, false, "a running session is not taken over");
  const onTask = inFlight.inFlightView({ active: [], claimed: [], waiting: [], sessions: [["task:a", { ...coordinator, since_ms: null }]] });
  assert.equal(onTask.rows[0].words, "session 'coordinator' is running this task");
});

test("Execute stays disabled until the session it launched reads live: a click while its launch is only recorded is dropped", async () => {
  // The launch is recorded, but Claude has not started: jkb reads the session unknown, and would not
  // yet refuse a second Execute, so the app must not let one through.
  const states = ["unknown", "unknown", "live"];
  const asked = [];
  const op = async (r) => {
    asked.push(r);
    return { ok: true, value: { result: "session_is", state: states[Math.min(asked.length - 1, states.length - 1)] } };
  };
  let release;
  const slept = [];
  const sleep = (ms) => {
    slept.push(ms);
    return new Promise((r) => (release = r));
  };
  const held = { current: false };
  let runs = 0;
  let started;
  const first = inFlight.whileHeld(held, async () => {
    runs += 1;
    started = await inFlight.launchStarted(op, "s", 10, 250, sleep);
  });
  await new Promise((r) => setImmediate(r));
  assert.deepEqual(asked[0], { op: "session.state", session: "s" });
  assert.equal(held.current, true, "held while the session is unknown");
  await inFlight.whileHeld(held, async () => void (runs += 1));
  assert.equal(runs, 1, "the second click, after the record but before the session is live, starts nothing");
  release();
  await new Promise((r) => setImmediate(r));
  release();
  await first;
  assert.equal(started, "live");
  assert.equal(asked.length, 3, "it stops asking once the session is live");
  assert.equal(held.current, false, "the button is given back once jkb itself refuses a second Execute");
  await inFlight.whileHeld(held, async () => void (runs += 1));
  assert.equal(runs, 2, "after that a click goes through, to jkb's own refusal");

  const ended = async () => ({ ok: true, value: { result: "session_is", state: "ended" } });
  assert.equal(await inFlight.launchStarted(ended, "s", 10, 250, async () => {}), "ended", "an ended session gives the button back too");
  const never = async () => ({ ok: true, value: { result: "session_is", state: "unknown" } });
  const waits = [];
  assert.equal(await inFlight.launchStarted(never, "s", 3, 250, async (ms) => void waits.push(ms)), "unknown");
  assert.deepEqual(waits, [250, 250], "the bound gives the button back, with no wait after the last try");
  assert.equal(inFlight.START_POLL_TRIES * inFlight.START_POLL_MS, 60_000, "held at most a minute");
  const failing = async () => ({ ok: false, error: { code: "unavailable", message: "down" } });
  assert.equal(await inFlight.launchStarted(failing, "s", 2, 1, async () => {}), "unknown", "an unreachable daemon never holds it past the bound");
});

test("Execute's hover says before the click why jkb would refuse it, from the row's work state", () => {
  assert.equal(inFlight.taskBlock(null), undefined, "an older daemon: nothing claimed");
  assert.equal(inFlight.taskBlock({ state: "waiting" }), undefined);
  assert.deepEqual(inFlight.taskBlock({ state: "active", who: [worker()] }), { kind: "active", who: "jkb-implementer in session 'fleet'" });
  const claimed = (h, sent = null) => ({ state: "claimed", holder: h, idle_since_ms: null, holder_ended: h.session_state === "ended", sent });
  assert.deepEqual(inFlight.taskBlock(claimed(holder("live"))), { kind: "claimed", holder: "session 'night'" });
  assert.deepEqual(inFlight.taskBlock(claimed(holder("ended"))), { kind: "ended", holder: "session 'night'" });
  assert.deepEqual(inFlight.taskBlock(claimed(holder("live"), { session: "s-9", at_ms: 1 })), { kind: "sent" });
  assert.equal(inFlight.planBlock({ active: 0, claimed: 0, waiting: 4, who: [], sessions: [] }), undefined);
  assert.deepEqual(inFlight.planBlock({ active: 1, claimed: 2, waiting: 4, who: [], sessions: [] }), { kind: "plan", inFlight: 3, waiting: 4 });
  const launched = worker({ session_name: "coordinator", agent_id: null, since_ms: null });
  assert.deepEqual(
    inFlight.planBlock({ active: 1, claimed: 0, waiting: 4, who: [], sessions: [launched] }),
    { kind: "session", name: "coordinator", since: null, waiting: 4 },
    "a session running the plan comes before the counts, even with nothing held",
  );
  assert.deepEqual(inFlight.planBlock({ active: 0, claimed: 0, waiting: 4, who: [], sessions: [launched] }).kind, "session");
});

test("Send to lists running sessions, the work's repository first, then the busiest, and says what each holds", () => {
  const card = (session, state, repo, over = {}) => ({
    summary: { session, state },
    name: { rung: "operator", name: session },
    repo,
    holds: [],
    agents: [],
    ...over,
  });
  const hold = (title, over = {}) => ({ title, claimed: true, earlier: false, ...over });
  const agent = (id, ended = null) => ({ agent_id: id, live: false, ended_ms: ended });
  const got = sendChoices.sendChoices(
    [
      card("other-repo", "live", "elsewhere"),
      card("unknown-repo", "live", null),
      card("ended", "ended", "jkb"),
      card("idle", "live", "jkb", { holds: [hold("old", { earlier: true })] }),
      card("busy", "live", "jkb", { holds: [hold("Build it")], agents: [agent("a-1"), agent("a-2", 5)] }),
    ],
    "jkb",
    () => "",
  );
  assert.deepEqual(got.map((c) => c.session), ["busy", "idle", "other-repo", "unknown-repo"], "a session not running is not offered; those jkb refuses come last");
  assert.deepEqual(got[0].holds, ["Build it"]);
  assert.equal(got[0].running, 1, "a finished agent is not running");
  assert.deepEqual(got[1].holds, [], "earlier work is not what it holds now");
  assert.equal(got[2].otherRepo, true);
  assert.equal(sendChoices.choiceWords(got[0]), "jkb · holds 1 · busy (1 running)");
  assert.equal(sendChoices.choiceWords(got[1]), "jkb · holds nothing · idle");
  assert.equal(got[3].unknownRepo, true);
  assert.equal(got[2].unknownRepo, false);
  assert.equal(sendChoices.choiceWords(got[3]), "no single repository · holds nothing · idle", "a session jkb records no repository for says so");
});

// ---- Show finished: the saved choice and what each view leaves out ------------------------------------

test("the saved Show finished choice: only \"on\" is on; nothing, anything else or a storage that throws is off", () => {
  assert.equal(choice.SHOW_FINISHED_KEY, "jkb.app.showFinished");
  assert.equal(choice.parseShowFinished("on"), true);
  for (const v of ["off", "", "yes", "true", null, undefined]) assert.equal(choice.parseShowFinished(v), false, String(v));
  const throws = () => ({
    getItem: () => {
      throw new Error("denied");
    },
    setItem: () => {
      throw new Error("denied");
    },
  });
  assert.equal(choice.readShowFinished(throws), false);
  assert.equal(choice.readShowFinished(() => undefined), false);
  const store = choice.createShowFinishedStore(throws);
  store.set(true);
  assert.equal(store.get(), true, "a storage that cannot keep it keeps it for this window");
});

test("the Show finished store round trip: a set is kept and told to every listener; a reload follows another window", () => {
  const kept = new Map();
  const storage = () => ({ getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v) });
  const store = choice.createShowFinishedStore(storage);
  assert.equal(store.get(), false, "off by default");
  let told = 0;
  const stop = store.subscribe(() => (told += 1));
  store.set(true);
  assert.equal(kept.get("jkb.app.showFinished"), "on");
  assert.equal(store.get(), true);
  assert.equal(told, 1);
  store.set(true);
  assert.equal(told, 1, "no change, no news");
  assert.equal(choice.createShowFinishedStore(storage).get(), true, "a new window, or a relaunch, reads it back");
  kept.set("jkb.app.showFinished", "off");
  store.reload();
  assert.equal(store.get(), false);
  assert.equal(told, 2);
  stop();
  store.set(true);
  assert.equal(told, 2, "an unsubscribed listener is not told");
});

const planTask = (uid, status, depth = 0) => ({ uid, title: uid, status, priority: null, depth, claimed_by: null, strategy: "default:design-reviewed" });

test("an opened queue plan with Show finished off: no finished step, no finished task; an empty step stays; on is as listed", () => {
  const steps = [
    { uid: "step:done", text: "done", spans: [], tasks: [planTask("t:a", "done")], finished: true },
    { uid: "step:live", text: "live", spans: [], tasks: [planTask("t:b", "done"), planTask("t:c", "open"), planTask("t:d", "cancelled")], finished: false },
    { uid: "step:nested", text: "nested", spans: [], tasks: [planTask("t:p", "done"), planTask("t:q", "open", 1)], finished: false },
    { uid: "step:empty", text: "empty", spans: [], tasks: [], finished: false },
    { uid: "step:older", text: "an older daemon's", spans: [], tasks: [planTask("t:e", "open")] },
  ];
  const off = fin.stepsShown(steps, false);
  assert.deepEqual(
    off.map((s) => s.step.uid),
    ["step:live", "step:nested", "step:empty", "step:older"],
  );
  assert.deepEqual(
    off[0].lines.map((l) => l.task.uid),
    ["t:c"],
  );
  assert.deepEqual(
    off[1].lines.map((l) => [l.task.uid, l.muted]),
    [
      ["t:p", true],
      ["t:q", false],
    ],
    "a finished parent of an open subtask stays, muted",
  );
  const on = fin.stepsShown(steps, true);
  assert.deepEqual(
    on.map((s) => s.step),
    steps,
  );
  assert.deepEqual(
    on.map((s) => s.lines.map((l) => l.task)),
    steps.map((s) => s.tasks),
  );
  assert.ok(on.every((s) => s.lines.every((l) => !l.muted)));
});

test("what the Queue and board views hold back: plan entries' finished tasks; settled cards, left-out plans and finished steps", () => {
  const q = { entries: [entry({ facts: { ...entry().facts, finished: 3 } }), entry({ uid: "plan:b", facts: { ...entry().facts, finished: 2 } }), entry({ uid: "task:x", kind: "task", facts: { ...entry().facts, finished: 9 } }), entry({ uid: "plan:stub", facts: null })] };
  assert.equal(fin.queueFinished(q), 5, "plans only: a task entry counts none");
  assert.equal(fin.queueFinished({ entries: [entry()] }), 0, "an older daemon's facts count none");
  const board = {
    settled_counts: { landed: 4, cancelled: 1 },
    finished_plans: 2,
    plans: [
      { uid: "p", steps: [{ uid: "s1", finished: true }, { uid: "s2", finished: false }, { uid: "s3" }] },
      { uid: "q", steps: [{ uid: "s4", finished: true }] },
    ],
  };
  assert.deepEqual(fin.finishedHidden(board), { tasks: 5, plans: 2, steps: 2 });
  assert.deepEqual(fin.finishedHidden({ ...board, finished_plans: undefined, plans: [] }), { tasks: 5, plans: 0, steps: 0 });
  const steps = board.plans[0].steps;
  assert.deepEqual(
    fin.planStepsShown(steps, false).map((s) => s.uid),
    ["s2", "s3"],
  );
  assert.equal(fin.planStepsShown(steps, true), steps);
});

test("one Show finished button, in the Tasks header for every view; the filter bar has no Finished too; nothing resets it", () => {
  const read = (...p) => fs.readFileSync(path.join(renderer, ...p), "utf8");
  const tab = read("tabs", "TasksTab.tsx");
  assert.match(tab, /<ShowFinishedButton view=\{mode\} shown=\{showFinished\}/);
  // The same place in all four views: straight after the Repository picker, before anything drawn
  // only in some views (review r1: after the Queue's own pickers, it moved between views).
  // The Floor view alone draws no button: it shows finished work as counts, never as rows to show.
  const header = tab
    .slice(tab.indexOf('<header className="design-bar queue-bar">'), tab.indexOf("<ShowFinishedButton"))
    .replace(/\{mode !== "floor" && $/, "");
  assert.match(header, /<ViewSwitch[^\n]*\/>\s*<label className="picker">[\s\S]*aria-label="Repository"[\s\S]*<\/select>\s*<\/label>\s*(\{\/\*[\s\S]*?\*\/\}\s*)?$/, "straight after the Repository picker");
  assert.doesNotMatch(header, /mode ===|mode !==/, "nothing before it is drawn in only some views");
  const bar = read("queue", "FilterBar.tsx");
  assert.doesNotMatch(bar, /Finished too|settled/);
  const pane = read("queue", "WorkViews.tsx");
  assert.match(pane, /settled: showFinished,/, "the board is asked for finished work exactly when the choice is on");
  assert.doesNotMatch(pane, /filter\.settled/);
  for (const file of [tab, pane, read("sessions", "WorkPage.tsx")]) assert.doesNotMatch(file, /localStorage|sessionStorage\.(get|set)Item\(SHOW/, "only finished.ts reads or writes the choice");
  const button = read("ShowFinished.tsx");
  assert.match(button, /aria-pressed=\{shown\}/);
  assert.match(button, /Show finished\{n > 0 \? ` \(\$\{n\}\)` : ""\}/, "the same label pressed or not, its count left out at 0");
});
