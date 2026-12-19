//! Repo onboarding's wire as `@jkb/core` reads it: the requests, the `onboard.status` answer, and the
//! field names, read back out of the Rust that defines them. Runs against `dist/`.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import test from "node:test";

import { decodeOnboardStatus, onboardOps, sessionDesign, setupMissing, triageDesign } from "../dist/index.js";

const crates = path.join(import.meta.dirname, "..", "..", "..", "crates");
const apiLib = fs.readFileSync(path.join(crates, "jkb-api", "src", "lib.rs"), "utf8");
const coreOnboard = fs.readFileSync(path.join(crates, "jkb-core", "src", "onboard.rs"), "utf8");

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
  assert.match(apiLib, /#\[serde\(rename = "onboard.status"\)\]\s*OnboardStatus \{/);
  assert.match(apiLib, /Onboarding \{\s*\/\/\/[^\n]*\n\s*status: jkb_core::onboard::OnboardStatus,/);
});

test("the answer's fields are jkb_core::onboard::OnboardStatus's", () => {
  for (const field of ["repo", "namespace", "triage_step", "triage_exists", "overview", "checks"]) {
    assert.match(coreOnboard, new RegExp(`pub ${field}: `), field);
  }
  for (const state of ["Done", "Missing", "Attention", "Info", "Unknown"]) {
    assert.match(coreOnboard, new RegExp(`\\n    ${state},`), state);
  }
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
