//! The Work floor's answer as `@jkb/core` decodes it (`work.floor`). Runs against `dist/`.

import assert from "node:assert/strict";
import test from "node:test";

import { decodeFloorAnswer, laneCards } from "../dist/index.js";

const card = (uid, stage, workers = []) => ({
  uid,
  title: `task ${uid}`,
  stage,
  stage_since_ms: 5,
  why_here: null,
  group: "g",
  branch: null,
  status: "open",
  workers,
});

const floor = () => ({
  seq: "c1.p0.tabc.b2",
  now_ms: 100,
  repos: [
    {
      repo: "repo-a",
      lanes: [
        {
          repo: "repo-a",
          branch: "fleet/deps",
          onto_lane: null,
          stages: {
            design: [card("t1", "design")],
            waiting: [],
            building: [
              card("t2", "building", [
                { session: "s", session_name: "main", agent_id: "a1", agent_type: "implementer", role: "implementer", verdict: "working", basis: "transcript", since_ms: 90 },
              ]),
            ],
            review: [],
            ready: [],
            landing: [],
          },
          landed_24h: 3,
          cancelled_24h: 1,
          landed_recent: [{ uid: "t0", title: "done" }],
          sessions: ["s"],
          newest_ms: 90,
        },
      ],
      unbranched: [card("t3", "waiting")],
      released: [],
    },
  ],
});

test("a floor decodes, its cards in stage order", () => {
  const a = decodeFloorAnswer(floor());
  assert.equal(a?.kind, "floor");
  const lane = a.floor.repos[0].lanes[0];
  assert.equal(lane.landed_24h, 3);
  assert.deepEqual(
    laneCards(lane).map((c) => c.uid),
    ["t1", "t2"],
  );
  assert.equal(lane.stages.building[0].workers[0].verdict, "working");
});

test("an unchanged answer is its seq", () => {
  assert.deepEqual(decodeFloorAnswer({ unchanged: "c1.p0.tabc.b2" }), { kind: "unchanged", seq: "c1.p0.tabc.b2" });
});

test("an unknown stage, verdict or why is malformed, never drawn as another", () => {
  const f = floor();
  f.repos[0].lanes[0].stages.design[0].stage = "shipping";
  assert.equal(decodeFloorAnswer(f), undefined);
  const g = floor();
  g.repos[0].lanes[0].stages.building[0].workers[0].verdict = "dancing";
  assert.equal(decodeFloorAnswer(g), undefined);
  const h = floor();
  h.repos[0].unbranched[0].why_here = "because";
  assert.equal(decodeFloorAnswer(h), undefined);
  const i = floor();
  i.repos[0].lanes[0].landed_24h = -1;
  assert.equal(decodeFloorAnswer(i), undefined);
});

test("a retired branch decodes apart from the lanes, and a malformed one is refused", () => {
  const f = floor();
  f.repos[0].retired = [{ branch: "fleet/old", read_at_ms: 5, open: [{ uid: "t9", title: "old work" }] }];
  const a = decodeFloorAnswer(f);
  assert.deepEqual(a.floor.repos[0].retired, [{ branch: "fleet/old", read_at_ms: 5, open: [{ uid: "t9", title: "old work" }] }]);
  assert.deepEqual(
    a.floor.repos[0].lanes.map((l) => l.branch),
    ["fleet/deps"],
  );
  // An older daemon sends none.
  assert.deepEqual(decodeFloorAnswer(floor()).floor.repos[0].retired, []);
  const g = floor();
  g.repos[0].retired = [{ branch: "fleet/old", open: [] }];
  assert.equal(decodeFloorAnswer(g), undefined);
});

test("a card names its claim's owner, and an older daemon's card reads as unclaimed", () => {
  const f = floor();
  f.repos[0].unbranched[0].claimant = "claude-session:s1";
  const a = decodeFloorAnswer(f);
  assert.equal(a.floor.repos[0].unbranched[0].claimant, "claude-session:s1");
  assert.equal(decodeFloorAnswer(floor()).floor.repos[0].lanes[0].stages.design[0].claimant, null, "absent reads as null");
  const g = floor();
  g.repos[0].unbranched[0].claimant = 7;
  assert.equal(decodeFloorAnswer(g), undefined);
});
