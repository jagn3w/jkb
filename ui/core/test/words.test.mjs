//! The words every screen uses for how a task moves and who acts (`words.ts`), and the decisions a
//! strategy hands out (`decisionsFor`). Runs against `dist/`.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import test from "node:test";

import {
  actorsLine,
  conditionWords,
  decisionsFor,
  describeStrategy,
  MOVE_WORDS,
  moverWords,
  moveWord,
  onlyYou,
  PHASE_WORDS,
  phaseWord,
  sameIdentity,
  STATUS_WORDS,
  stateDoing,
  stateWord,
  whoOr,
  whoWords,
} from "../dist/index.js";

const fixture = JSON.parse(fs.readFileSync(path.join(import.meta.dirname, "..", "..", "app", "test", "fixtures", "workflow-graphs.json"), "utf8"));

test("every state and move of every preset's tables has words, so a new one fails here first", () => {
  for (const [name, g] of Object.entries(fixture)) {
    for (const s of g.workflow.states) {
      assert.ok(Object.hasOwn(PHASE_WORDS, s.name), `${name}: phase ${s.name} has no words`);
      assert.ok(!stateDoing("workflow", s.name).startsWith("This app has no words"), `${name}: phase ${s.name} says what happens there`);
    }
    for (const s of g.lifecycle.states) {
      assert.ok(Object.hasOwn(STATUS_WORDS, s.name), `${name}: status ${s.name} has no words`);
      assert.ok(!stateDoing("lifecycle", s.name).startsWith("This app has no words"), `${name}: status ${s.name} says what happens there`);
    }
    for (const t of [...g.workflow.transitions, ...g.lifecycle.transitions]) assert.ok(Object.hasOwn(MOVE_WORDS, t.event), `${name}: event ${t.event} has no words`);
  }
});

test("an id this app does not know is shown spaced, never dropped", () => {
  assert.equal(phaseWord("brand_new_phase"), "brand new phase");
  assert.equal(moveWord("brand_new_event"), "brand new event");
  assert.equal(stateWord("lifecycle", "needs_review"), "awaiting review");
  assert.equal(stateWord("workflow", "design_review"), "awaiting design approval");
});

test("roles read as a newcomer reads them: the operator is you", () => {
  assert.equal(whoWords(["operator", "coordinator"]), "you, coordinator");
  assert.equal(whoWords([]), "nobody");
  assert.equal(whoOr(["operator", "coordinator", "implementer"]), "you, coordinator or implementer");
  assert.equal(whoOr(["systemic_reviewer"]), "systemic reviewer");
  assert.equal(actorsLine(["operator", "designer"]), "designer", "the operator may always act: the node names the others");
  assert.equal(actorsLine(["operator"]), "you");
  assert.equal(actorsLine([]), "", "an ending: nobody acts");
});

test("who makes a move: jkb on its own, jkb with the step, or the roles", () => {
  const row = (over) => ({ event: "x", reconciled: false, roles: [], fired_by: "operator", guarded: false, guard: null, ...over });
  assert.match(moverWords(row({ reconciled: true, fired_by: "observed" })), /^jkb, on its own/);
  assert.match(moverWords(row({ fired_by: "applied" })), /^jkb, as part of the step/);
  assert.equal(moverWords(row({ roles: ["operator", "coordinator"] })), "you or coordinator");
  assert.equal(conditionWords(row({})), undefined);
  assert.equal(conditionWords(row({ guarded: true, guard: "the review found nothing" })), "the review found nothing");
});

const toggles = (approves, lands, edits = ["operator"], phases = []) => [
  { name: "approves_design", roles: approves },
  { name: "lands", roles: lands },
  { name: "edits_design", roles: edits, phases },
];
const may = (ds) => ds.filter((d) => d.may).map((d) => d.key);

test("decisionsFor: what a role may decide alone under each preset, and under agent-designs-agent-lands@2", () => {
  const presets = {
    "design-reviewed": toggles(["operator"], ["operator"]),
    coordinated: toggles(["operator", "coordinator"], ["operator"], ["operator", "coordinator"], ["design_review"]),
    autonomous: toggles(["operator"], ["operator", "coordinator"], ["operator", "coordinator"], ["implement"]),
  };
  assert.deepEqual(may(decisionsFor(presets["design-reviewed"], "coordinator")), []);
  assert.deepEqual(may(decisionsFor(presets.coordinated, "coordinator")), ["approve_design", "edit_design"]);
  assert.deepEqual(may(decisionsFor(presets.autonomous, "coordinator")), ["land", "edit_design"]);
  const v2 = toggles(["operator", "coordinator"], ["operator", "coordinator"], ["operator", "coordinator"], ["design_review", "implement"]);
  const ds = decisionsFor(v2, "coordinator");
  assert.deepEqual(may(ds), ["approve_design", "land", "edit_design"]);
  assert.deepEqual(
    ds.filter((d) => !d.may).map((d) => [d.key, d.always]),
    [
      ["approve_operator_design", true],
      ["run_outside", true],
      ["grant_reviewer", true],
    ],
    "a design touching the operator's decisions, run requests and granting reviewers always wait for the operator",
  );
  assert.deepEqual(ds.find((d) => d.key === "edit_design").phases, ["awaiting design approval", "implementing"]);
  // The operator may make every one; no role, none; an older jkb's missing toggles are never guessed.
  assert.ok(decisionsFor(v2, "operator").every((d) => d.may));
  assert.ok(decisionsFor(v2, null).every((d) => !d.may));
  const unknown = decisionsFor(undefined, "coordinator");
  assert.ok(unknown.filter((d) => !d.always).every((d) => d.unknown && !d.may));
  // What "waiting on you" means: only the operator holds it.
  assert.equal(onlyYou(presets["design-reviewed"], "approve_design"), true);
  assert.equal(onlyYou(presets.coordinated, "approve_design"), false);
  assert.equal(onlyYou(undefined, "land"), false, "unknown is not waiting on you");
});

test("approving a design that touches your decisions is the exception only where a role may approve designs", () => {
  const coordinated = toggles(["operator", "coordinator"], ["operator"], ["operator", "coordinator"], ["design_review"]);
  const reviewed = toggles(["operator"], ["operator"]);
  const keys = (ds) => ds.map((d) => d.key);
  // The coordinator may approve designs: the line says what it may not, and the exception waits for you.
  const ds = decisionsFor(coordinated, "coordinator");
  assert.equal(ds.find((d) => d.key === "approve_design").words, "approve designs, except those that touch your decisions");
  const ex = ds.find((d) => d.key === "approve_operator_design");
  assert.deepEqual([ex.may, ex.always, ex.words], [false, true, "approve designs that touch your decisions"]);
  // Nowhere else is it an exception: not where it may not approve, not for you, not for no role, not in a strategy's own grid.
  for (const [t, role] of [
    [reviewed, "coordinator"],
    [coordinated, "operator"],
    [coordinated, null],
    [coordinated, "implementer"],
  ]) {
    const d = decisionsFor(t, role);
    assert.ok(!keys(d).includes("approve_operator_design"), `${role}`);
    assert.equal(d.find((x) => x.key === "approve_design").words, "approve designs");
  }
});

test("a strategy's identity is its name and version; a definition with no description gets one derived", () => {
  assert.equal(sameIdentity("x@2", "x@2"), true);
  assert.equal(sameIdentity("x@1", "x@2"), false);
  assert.equal(sameIdentity("default:design-reviewed", "design-reviewed"), true);
  assert.equal(sameIdentity("x", "x@1"), false);
  const base = { name: "design-reviewed", describe: "The operator approves.", toggles: [{ name: "approves_design", label: "", roles: ["operator"] }, { name: "lands", label: "", roles: ["operator"] }] };
  const factory = {
    name: "factory@1",
    describe: "No description recorded (graph: A written design waits for approval before implementation starts.)",
    toggles: [{ name: "approves_design", label: "", roles: ["operator"] }, { name: "lands", label: "", roles: ["operator", "coordinator"] }],
  };
  assert.equal(describeStrategy(factory, base), "Like design-reviewed, except the coordinator may land.");
  assert.equal(describeStrategy(base, base), "The operator approves.", "a recorded description is its own");
  assert.equal(describeStrategy({ ...factory, toggles: base.toggles }, base), "Like design-reviewed.");
});
