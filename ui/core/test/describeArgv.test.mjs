//! `describeArgv`: the three command families a run request is summarized in, each a strict grammar
//! that yields no summary for any token it does not know. Runs against `dist/`.

import assert from "node:assert/strict";
import test from "node:test";

import { approvalPeek, describeArgv, graphsNeeded, parseArgv, quoteStart } from "../dist/index.js";

const BASE = "15.D4GEu-z8wq4FDOHN_M7vm6QJ5Qn";
const SPAN = "span:18ef884638b5c0e8ad9000";
const TASK = "task:command-families-18ef89843ddbdde8";

const span = (over = {}) => ({
  uid: SPAN,
  design: "design:sessions",
  design_title: "The Sessions tab",
  reviewer: "operator",
  anchored: true,
  state: "PROPOSED",
  text: "Three command families get a summary, and the parser never guesses",
  approved_by: null,
  approved_at: null,
  approved_version: null,
  at: [{ version: BASE, text: "Three command families get a summary, and the parser never guesses" }],
  ...over,
});

const facts = (over = {}) => ({
  description: {
    id: "exec-1",
    argv: [],
    spans: [span()],
    designs: [],
    tasks: [{ uid: TASK, title: "Command families", status: "in_progress", phase: "design_review" }],
    ...over,
  },
});

const graph = {
  strategy: "design-reviewed",
  graph: "g",
  describe: "",
  path: null,
  task: TASK,
  phase: "design_review",
  status: null,
  workflow: {
    states: [],
    transitions: [
      { from: "design_review", event: "approve_design", to: "implement" },
      { from: "implement", event: "submit_work", to: "review" },
    ],
  },
  lifecycle: { states: [], transitions: [] },
  role_ops: {},
  default: null,
  changes_from_default: null,
};

test("jkb design approve: the passage's first words and its design, with a peek and a jump", () => {
  for (const program of ["jkb", "/Users/op/.cargo/bin/jkb", "/home/vscode/.cargo/bin/jkb"]) {
    for (const args of [["--base", BASE, SPAN], [SPAN, "--base", BASE], [`--base=${BASE}`, SPAN]]) {
      const s = describeArgv([program, "design", "approve", ...args], facts());
      assert.equal(s?.text, 'Approve "Three command families get a summary, and the…" in The Sessions tab', `${program} ${args}`);
      assert.deepEqual(s.jump, { kind: "span", design: "design:sessions", span: SPAN });
      assert.equal(s.peek.changedSince, false);
      assert.equal(s.peek.alreadyApproved, false);
    }
  }
  // Without the lookup it still says what it is, by the escaped uid.
  assert.equal(describeArgv(["jkb", "design", "approve", "--base", BASE, SPAN])?.text, `Approve ${SPAN}`);
});

test("the peek flags a passage changed since the request, or already approved", () => {
  const moved = approvalPeek(span({ text: "Four families" }), BASE);
  assert.equal(moved.changedSince, true);
  assert.equal(moved.text, "Three command families get a summary, and the parser never guesses");
  const unread = approvalPeek(span({ at: [{ version: BASE, text: null }] }), BASE);
  assert.equal(unread.changedSince, true);
  assert.equal(unread.text, null);
  assert.equal(approvalPeek(span({ state: "APPROVED" }), BASE).alreadyApproved, true);
  assert.equal(approvalPeek(span({ state: "STAGED" }), BASE).alreadyApproved, true);
});

test("a task's transition names its title and its phases, from the task's own graph", () => {
  const graphs = new Map([[TASK, graph]]);
  const fire = ["jkb", "workflow", "fire", TASK, "approve_design"];
  assert.deepEqual(graphsNeeded(parseArgv(fire)), [TASK]);
  assert.equal(describeArgv(fire, { ...facts(), graphs })?.text, "Command families: design_review → implement");
  assert.deepEqual(describeArgv(fire, facts())?.jump, { kind: "task", task: TASK });
  // No graph, or no row from the phase it is in: the event, never a guessed phase.
  assert.equal(describeArgv(fire, facts())?.text, "Command families: approve_design");
  assert.equal(describeArgv(["jkb", "workflow", "fire", TASK, "submit_work"], { ...facts(), graphs })?.text, "Command families: submit_work");
  assert.equal(
    describeArgv(["jkb", "workflow", "fire", TASK, "override", "--to", "landed", "--reason", "x"], facts())?.text,
    "Command families: design_review → landed (override)",
  );
  assert.equal(describeArgv(["jkb", "task", "set", TASK, "--status", "done"], facts())?.text, "Command families: in_progress → done");
  assert.equal(describeArgv(["jkb", "task", "land", TASK], facts())?.text, "Land Command families");
  assert.equal(
    describeArgv(["/Users/op/.cargo/bin/jkb", "task", "landed", "--onto", "fleet/sessions-workspace", "--head", "a".repeat(40), "swarm-task/read-ops"])?.text,
    "Record swarm-task/read-ops as landed onto fleet/sessions-workspace",
  );
});

test("git push names the branch and the remote", () => {
  assert.equal(describeArgv(["git", "push", "origin", "task/sessions"])?.text, "Push task/sessions → origin");
  assert.equal(describeArgv(["/usr/bin/git", "push", "-u", "origin", "main"])?.text, "Push main → origin (set upstream)");
  assert.equal(describeArgv(["git", "push", "--set-upstream", "origin", "main"])?.command.upstream, true);
});

test("any token a grammar does not know yields no summary", () => {
  const none = [
    // The program spelt any other way, or behind an environment prefix.
    ["./jkb", "design", "approve", "--base", BASE, SPAN],
    ["/tmp/x/jkb", "design", "approve", "--base", BASE, SPAN],
    ["env", "JKB_DB=/x", "jkb", "design", "approve", "--base", BASE, SPAN],
    ["JKB_DB=/x", "jkb", "design", "approve", "--base", BASE, SPAN],
    // A flag the grammar does not know, a second span, a missing base, `--find`.
    ["jkb", "design", "approve", "--base", BASE, SPAN, "--db", "/x"],
    ["jkb", "--db", "/x", "design", "approve", "--base", BASE, SPAN],
    ["jkb", "design", "approve", "--base", BASE, SPAN, SPAN],
    ["jkb", "design", "approve", SPAN],
    ["jkb", "design", "approve", "--base", BASE, "--base", BASE, SPAN],
    ["jkb", "design", "approve", "--find", "x", "--base", BASE, "design:d"],
    ["jkb", "design", "approve", "--base", BASE, "--", SPAN],
    // A task family with a flag that changes what it does.
    ["jkb", "task", "land", TASK, "--no-gate"],
    ["jkb", "task", "land", "--no-review", TASK],
    ["jkb", "task", "land"],
    ["jkb", "task", "set", TASK, "--status", "blocked"],
    ["jkb", "task", "set", TASK, "--status", "done", "--priority", "1"],
    ["jkb", "task", "set", "not-a-uid", "--status", "done"],
    ["jkb", "workflow", "fire", TASK, "override"],
    ["jkb", "workflow", "fire", TASK, "approve_design", "--to", "landed"],
    ["jkb", "task", "landed", "--onto", "+main", "b"],
    ["jkb", "task", "landed", "--onto", "main", "--head", "HEAD", "b"],
    // git: refspecs, force, mirror, delete, options before the verb, a third positional.
    ["git", "push", "origin", "+main"],
    ["git", "push", "origin", "a:b"],
    ["git", "push", "origin", ":dst"],
    ["git", "push", "--force", "origin", "main"],
    ["git", "push", "-f", "origin", "main"],
    ["git", "push", "--mirror", "origin"],
    ["git", "push", "--delete", "origin", "main"],
    ["git", "push", "--force-with-lease", "origin", "main"],
    ["git", "-c", "core.sshCommand=x", "push", "origin", "main"],
    ["git", "-C", "/elsewhere", "push", "origin", "main"],
    ["git", "push", "origin"],
    ["git", "push", "origin", "main", "other"],
    ["git", "push", "origin", "HEAD"],
    ["git", "push", "origin", "a..b"],
    ["git", "push", "https://example.com/x.git", "main"],
    ["git", "push", "origin", "main‮"],
    [],
  ];
  for (const argv of none) assert.equal(describeArgv(argv, facts()), undefined, JSON.stringify(argv));
});

test("every session-written part of a summary is escaped", () => {
  const sly = facts({ tasks: [{ uid: TASK, title: "Ok‮evil", status: "open", phase: null }] });
  assert.equal(describeArgv(["jkb", "task", "land", TASK], sly)?.text, "Land Ok\\u{202e}evil");
  assert.equal(quoteStart("## Heading\nnext line"), "Heading next line");
  assert.equal(quoteStart("x".repeat(60)), `${"x".repeat(48)}…`);
});
