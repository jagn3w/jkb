//! A design waiting on the operator, for the layout smoke: a session holding one task in design review
//! under the default strategy (only the operator approves), so the rail offers *Read & decide*, and
//! `workflow.show`'s answer for it, with a governing design that replaced an earlier one.
//! `session.summary` and `workflow.show` answer from it while the smoke draws the tab (`DECIDE` in
//! answers.mjs). With `DECIDE.long` the design is LONG_DESIGN, a real long one, and
//! `workflow.approvals` answers with one approval new to the operator, one sent back to them, and
//! three already made.

import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as path from "node:path";

/** The task waiting on the operator's approval. */
export const DECIDE_TASK = "task:d-approve";
export const DECIDE_TITLE = "Approve its design rows say where to go";

const PHASES = ["design", "design_review", "implement", "review", "landable", "landed"];

/** The session's card: the Lanes card, holding only the task in design review. */
export function decideCard(base) {
  return {
    ...base,
    holds: [
      {
        uid: DECIDE_TASK,
        title: DECIDE_TITLE,
        status: "open",
        phase: "design_review",
        claimed: true,
        claimed_at_ms: null,
        bound_agents: [],
        strategy: {
          name: "design-reviewed",
          pinned: true,
          describe: "d",
          graph: "design-gate",
          phases: PHASES,
          toggles: [
            { name: "approves_design", label: "approves designs", roles: ["operator"] },
            { name: "lands", label: "lands", roles: ["operator"] },
          ],
          repeated_rounds: 2,
          repeated_scope: "file",
          from: "default",
          from_session: null,
        },
        unreadable: null,
        branch: null,
        onto: null,
        lead: null,
        pr: null,
        waits_on: [],
        review_rounds: 0,
        group: DECIDE_TASK,
        group_agents: [],
        touched_ms: null,
        earlier: false,
      },
    ],
    agents: [],
  };
}

const TEXT = [
  "Design (revised; after the operator's note):",
  "",
  "Summary: a rail row waiting on you to approve a design opens that design in a sub-tab of the session, with Approve and Reject beside it.",
  "",
  "Approach",
  "1. jkb serves the governing design, so the app parses nothing itself.",
  "2. Approve what was read: each decision names the digest of the text on screen, and a design edited since is refused.",
  "3. The rail row opens the design, and a landing row still opens the Work sub-tab.",
  "",
  "Operator decisions:",
  "- flagged: this adds a visible decision surface to the Sessions tab's rail.",
  "- not security: who may approve is unchanged.",
].join("\n");

/**
 * A real long design: the governing Design section of the repository-scrub task (215 lines, 23 KB),
 * as `workflow.show` served it. Shared with @jkb/core's outline tests; it passes scripts/scrub-scan.sh.
 */
export const LONG_DESIGN = fs.readFileSync(
  // @jkb/core's own directory, found as the app finds the package (its `main` is dist/index.js).
  path.join(path.dirname(path.dirname(createRequire(import.meta.url).resolve("@jkb/core"))), "test", "fixtures", "long-design.txt"),
  "utf8",
);

/** jkb's `approvals::operator_decisions`: from the first line starting "Operator decisions:", trimmed at its end. */
function decisionsOf(text) {
  let offset = 0;
  for (const line of text.match(/[^\n]*\n|[^\n]+$/g) ?? []) {
    if (line.trimStart().startsWith("Operator decisions:")) return text.slice(offset).trimEnd();
    offset += line.length;
  }
  return null;
}

/** The long design as `workflow.show` serves it. */
const LONG_GOVERNING = {
  text: LONG_DESIGN,
  summary: "the push is the only trust boundary: the pre-push hook scans exactly what git and the server say is being published.",
  decisions_text: decisionsOf(LONG_DESIGN),
  digest: "1".repeat(64),
  earlier: ["Design:\n\nScan the range the caller names.\n\nRejected\n- A hashed denylist."],
};

/** An approval as `workflow.approvals` serializes it. */
function approvalRow(row, title, phase, at) {
  return {
    row,
    at,
    task: { uid: `task:approved-${row}`, title },
    actor: "session:sess-layout",
    session: "sess-layout",
    session_name: null,
    role: "coordinator",
    strategy: { name: "coordinated", version: null },
    design: "Design:\n\nSummary: read it again.\n\nApproach\n- one step;\n- another.\n\nOperator decisions:\n- none: it moves nothing.",
    earlier: null,
    diff: [],
    operator_decisions: "Operator decisions:\n- none: it moves nothing.",
    phase,
    building: phase !== "design_review",
    building_since: null,
    revisit: phase === "cancelled" ? { allowed: false, outcome: null, refusal: "the task is cancelled: there is nothing to revisit" } : { allowed: true, outcome: "change_task", refusal: null },
  };
}

/**
 * `workflow.approvals`' answer, newest first: one made now (new to the operator, whose record of what
 * it has seen began when the app started), one sent back to the operator, and three made before the
 * app started (seen): building, landed, cancelled. Read at answer time, so "now" is after the record began.
 */
export function decideApprovals(drawnAt) {
  const hour = 3_600_000;
  return {
    result: "approvals",
    approvals: [
      approvalRow(15, "A design approved a moment ago", "implement", new Date().toISOString()),
      approvalRow(14, "A design sent back to you", "design_review", new Date(drawnAt - 2 * hour).toISOString()),
      approvalRow(13, "Built from an earlier approval", "implement", new Date(drawnAt - 3 * hour).toISOString()),
      approvalRow(12, "Landed from an earlier approval", "landed", new Date(drawnAt - 4 * hour).toISOString()),
      approvalRow(11, "Cancelled after its approval", "cancelled", new Date(drawnAt - 5 * hour).toISOString()),
    ],
  };
}

/** The short design as `workflow.show` serves it. */
const SHORT_GOVERNING = {
  text: TEXT,
  summary: "a rail row waiting on you to approve a design opens that design in a sub-tab of the session, with Approve and Reject beside it.",
  decisions_text: TEXT.slice(TEXT.indexOf("Operator decisions:")),
  digest: "0".repeat(64),
  earlier: ["Design:\n\nOpen the task in the Work sub-tab."],
};

/** `workflow.show`'s answer for the task, as `jkb_api::Response` serializes it; the long design when `long`. */
export function decideShown(uid, long = false) {
  if (uid !== DECIDE_TASK) return undefined;
  return {
    result: "workflow",
    workflow: {
      uid,
      phase: "design_review",
      source: "default:design-reviewed",
      spec: {},
      next_role: "operator",
      next_step: `approve or reject the design of ${uid}`,
      may_fire: ["approve_design", "reject_design", "cancel"],
      caller_acts_next: true,
      matrix: "",
      history: [],
      operator_only: [{ kind: "flagged", describe: "it changes a surface the operator has flagged (the Work tab, Workflows, or Agents & rules)" }],
      design: long ? LONG_GOVERNING : SHORT_GOVERNING,
    },
  };
}

/**
 * `workflow.waiting`'s answer while the design waits: it, submitted by this session's designer an
 * hour before `drawnAt`, and one another session's designer submitted, so the rail's Read & decide
 * lists both, this session's first.
 */
export function decideWaiting(session, drawnAt) {
  return {
    result: "waiting",
    designs: [
      {
        task: { uid: "task:d-other", title: "Split the land gate's preflight" },
        repo: "jkb",
        submitted_at: new Date(drawnAt - 600_000).toISOString(),
        submitted_by: "designer@other",
        session: "sess-other",
        operator_only: [],
      },
      {
        task: { uid: DECIDE_TASK, title: DECIDE_TITLE },
        repo: "jkb",
        submitted_at: new Date(drawnAt - 3_600_000).toISOString(),
        submitted_by: "designer@layout",
        session,
        operator_only: [],
      },
    ],
  };
}
