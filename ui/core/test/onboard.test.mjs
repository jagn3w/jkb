//! Repo onboarding's wire as `@jkb/core` reads it: the requests, and the `onboard.status` answer,
//! hand-built and as serde writes it (`fixtures/api-wire.json`, which jkb-api's
//! `the_api_answers_are_the_wire_the_app_decodes` writes and holds). Runs against `dist/`.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import test from "node:test";

import { SERVED_OPS, decodeOnboardStatus, onboardOps, sessionDesign, setupMissing, triageDesign } from "../dist/index.js";

const wire = JSON.parse(fs.readFileSync(path.join(import.meta.dirname, "fixtures", "api-wire.json"), "utf8"));

const ok = (value) => ({ ok: true, value });

const answer = (over = {}) => ({
  result: "onboarding",
  status: {
    repo: "ct",
    namespace: "repos/ct",
    namespace_exists: true,
    root_mount: null,
    mounts: [],
    triage_step: "step:inbox@ct",
    triage_exists: true,
    overview: [],
    designs: [],
    inbox_open: 3,
    legacy: [],
    unplanned: 0,
    gate: null,
    strategy: "design-reviewed",
    filed: {},
    checks: [
      { name: "repo", state: "missing", detail: "no mount" },
      { name: "triage_step", state: "done", detail: "exists" },
    ],
    ...over,
  },
});

test("the requests are jkb_api's", () => {
  assert.deepEqual(onboardOps.status("ct"), { op: "onboard.status", repo: "ct" });
  assert.deepEqual(onboardOps.repoDesigner("u", "ct"), { op: "session.role", session: "u", role: "designer", repo: "ct" });
  assert.ok(SERVED_OPS.includes("onboard.status"));
  assert.ok(SERVED_OPS.includes("session.role"));
});

test("onboard.status's answer as Rust writes it decodes, one check in each state", () => {
  const s = decodeOnboardStatus(ok(wire.onboarding));
  assert.equal(s.ok, true, JSON.stringify(s));
  const status = wire.onboarding.status;
  assert.deepEqual(s.value, {
    repo: status.repo,
    namespace: status.namespace,
    triageStep: status.triage_step,
    triageExists: status.triage_exists,
    overview: status.overview,
    checks: status.checks,
  });
  // Every CheckState the Rust enum has (the fixture's builder matches it exhaustively).
  assert.deepEqual(s.value.checks.map((c) => c.state), ["done", "missing", "attention", "info", "unknown"]);
});

test("onboard.status decodes, and a malformed answer is refused", () => {
  const s = decodeOnboardStatus(ok(answer()));
  assert.equal(s.ok, true);
  assert.equal(s.value.triageStep, "step:inbox@ct");
  assert.equal(s.value.checks.length, 2);
  assert.equal(setupMissing(s.value), true, "the root mount is missing");
  assert.equal(sessionDesign(s.value), triageDesign("ct"));
  assert.equal(sessionDesign({ ...s.value, overview: ["design:ct-1"] }), "design:ct-1");
  const bad = decodeOnboardStatus(ok(answer({ checks: [{ name: "repo", state: "great", detail: "" }] })));
  assert.equal(bad.ok, false);
  assert.equal(decodeOnboardStatus(ok({ result: "unplanned" })).ok, false);
});
