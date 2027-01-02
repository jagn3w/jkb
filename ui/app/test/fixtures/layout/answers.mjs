//! The layout smoke's stand-in answers: one fixed answer per op it serves, with fixed uids and names,
//! so every run draws the same thing. The session's History is the Lanes fixture
//! (fixtures/history-lanes.mjs) as of DRAWN_AT; the design is a hard-wrapped document with one
//! approved span, and one plan with an origin task, a finding drawn under it and another task.

import * as Y from "yjs";

import { feedAnswer, FEED_OPS } from "../../standin-daemon.mjs";
import { lanesFixture } from "../history-lanes.mjs";
import { decideApprovals, decideCard, decideShown, decideWaiting } from "./decide.mjs";
import { workCard, workRequests } from "./work-frame.mjs";

/**
 * The instant the fixtures are drawn at: when the run starts, never a fixed date. The app reads the
 * real clock, and the Lanes view draws the 24 hours to it, so a fixture fixed at 2026-12-18T12:00Z drew
 * all 11 lanes for a day and 10 ever after (its finished group fell out of range; CI, 2026-12-20).
 * Times the views print move with the clock; the shape they draw does not.
 */
export const DRAWN_AT = Date.now();

export const SESSION = "sess-layout";
const LANES = lanesFixture(DRAWN_AT, SESSION);
const HOLDER = {
  session: SESSION,
  pid: "1",
  instance: "host#boot",
  cwd: "/w",
  started_at: DRAWN_AT - 72 * 3_600_000,
  start_source: null,
  seen_at: DRAWN_AT,
  ended_at: null,
  end_reason: null,
};

const DESIGN = { uid: "design:shown", title: "Shown", namespace: "designs/jkb", seq: 1, topic: "design/design:shown" };
/**
 * The paragraph of TEXT, hard-wrapped over three source lines as the designs moved from docs/ are:
 * the Document pane draws it as one paragraph, in the UI font.
 */
export const PARAGRAPH = ["Show every task in the plan, with", "its findings drawn under it and", "the step that holds it."];
/** A paragraph long enough to wrap at any reading measure the Document view offers. */
export const LONG_PARAGRAPH =
  "A long paragraph of prose that runs on well past any reading measure, so that it wraps at the measure the operator chose and not at the window's edge, and the width of each of its lines can be read against the measure in pixels, and against the code and the table below it.";
/** A fenced line and a table row wider than the widest prose measure. */
export const LONG_CODE = `wide_code_line(${"argument, ".repeat(24)}end)`;
export const TABLE_CELL = "a table cell wide enough to need room";
/** A line one IMPLEMENTED span covers: finished text, drawn as plain prose. */
export const FINISHED = "This part is built and landed.";
/** A line no span covers, so it reads PROPOSED: it keeps its margin bar. */
export const UNFINISHED = "This part is still to review.";
/**
 * A hard-wrapped design: a heading, the paragraph, a list, a fenced block and an inline code span;
 * then a long paragraph, a long fenced line and a wide table, for the reading measure; then a
 * finished line and an unfinished one, each its own paragraph.
 */
export const TEXT = [
  "# Shown",
  "",
  ...PARAGRAPH,
  "",
  "- one item",
  "- another item",
  "",
  "```",
  "fenced code",
  "```",
  "",
  "Read it with `jkb design cat`.",
  "",
  LONG_PARAGRAPH,
  "",
  "```",
  LONG_CODE,
  "```",
  "",
  `| ${Array.from({ length: 5 }, (_, i) => `column ${i + 1}`).join(" | ")} |`,
  `| ${Array.from({ length: 5 }, () => "---").join(" | ")} |`,
  `| ${Array.from({ length: 5 }, () => TABLE_CELL).join(" | ")} |`,
  "",
  FINISHED,
  "",
  UNFINISHED,
].join("\n");
const VERSION = "v1";
/** One approved span over the paragraph, so the span-state marks are drawn. */
const SPAN = (() => {
  const text = PARAGRAPH.join("\n");
  const start = TEXT.indexOf(text);
  return {
    uid: "span:paragraph",
    reviewer: "operator",
    anchored: true,
    start,
    end: start + text.length,
    text,
    state: "APPROVED",
    demoted: false,
    pieces: [],
    approved_by: "operator",
    approved_at: "2026-12-01T00:00:00Z",
    steps: [],
  };
})();
/** One IMPLEMENTED span over the finished line. */
const DONE_SPAN = (() => {
  const start = TEXT.indexOf(FINISHED);
  return {
    uid: "span:finished",
    reviewer: "operator",
    anchored: true,
    start,
    end: start + FINISHED.length,
    text: FINISHED,
    state: "IMPLEMENTED",
    demoted: false,
    pieces: [],
    approved_by: "operator",
    approved_at: "2026-12-01T00:00:00Z",
    steps: ["step:one"],
  };
})();
/** The design as `design.list { review: true }` answers it: its counts, and its open tasks. */
const LISTED = { ...DESIGN, review: { proposed: 60, approved: 70, staged: 0, implemented: 25 }, open_tasks: 3 };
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
      steps: [{ uid: "step:one", text: "Show it", spans: [], tasks: [ORIGIN, OTHER, FINDING] }],
    },
  ],
};

/**
 * Whether the session answers as the Work tab's staging frame (work-frame.mjs) rather than the Lanes
 * session: switched on by the smoke for the frame's own test, and off after it.
 */
export const WORK = { on: false };

/**
 * Whether the session answers as one holding a task whose design waits on the operator (decide.mjs):
 * switched on by the smoke for the design tab's own tests, and off after them. With `long`, the design
 * is the long one and `workflow.approvals` answers (decide.mjs's `decideApprovals`).
 */
export const DECIDE = { on: false, long: false };

/** Every op the stand-in answers. */
export const SERVED = [
  "session.list",
  "notify.open_sessions",
  "session.summary",
  "timeline.session",
  "exec.list",
  "design.list",
  "design.cat",
  "design.state",
  "design.threads",
  "design.prompts",
  "design.plans",
  "workflow.strategies",
  "session.gate.get",
  "role.whoami",
  "task.unplanned",
  "workflow.show",
  "workflow.approvals",
  "workflow.waiting",
  ...FEED_OPS,
];

/** What the stand-in answers each op, as `jkb_api::Response` serializes it; `undefined`: refused. */
export function answer(req) {
  if (!SERVED.includes(req.op)) return undefined;
  switch (req.op) {
    case "session.list":
      return { result: "claude_sessions", sessions: [HOLDER], next: null };
    case "notify.open_sessions":
      return { result: "sessions", sessions: [] };
    case "session.summary":
      return { result: "session_summaries", sessions: [WORK.on ? workCard(LANES.card) : DECIDE.on ? decideCard(LANES.card) : LANES.card] };
    case "timeline.session":
      return { result: "timeline_session", timeline: LANES.timeline };
    case "exec.list":
      return { result: "exec_requests", requests: WORK.on ? workRequests(SESSION).filter((v) => req.state === undefined || v.state === req.state) : [] };
    case "design.list":
      return { result: "designs", designs: req.retired ? [] : [req.review ? LISTED : DESIGN] };
    case "design.cat":
      return req.uid === DESIGN.uid ? { result: "design_text", design: { ...DESIGN, text: TEXT, version: VERSION, spans: [SPAN, DONE_SPAN] } } : undefined;
    case "design.state":
      return req.uid === DESIGN.uid ? { result: "design_update", update: STATE, version: VERSION, seq: 1 } : undefined;
    case "design.threads":
      return { result: "design_thread_list", threads: [], version: VERSION };
    case "design.prompts":
      return { result: "design_prompts", prompts: [] };
    case "design.plans":
      return req.uid === DESIGN.uid ? { result: "design_plans", list: PLANS } : undefined;
    case "session.gate.get":
      return { result: "session_gate", session: req.session, gate: "local" };
    case "workflow.strategies":
      return { result: "strategies", default: "design-reviewed", strategies: [{ name: "design-reviewed", preset: true, describe: "d", defined_at: null }] };
    case "role.whoami":
      return { result: "who_am_i", whoami: { label: "operator", roles: ["operator"], task: null } };
    case "task.unplanned":
      return { result: "unplanned", count: 0, repos: [] };
    case "workflow.show":
      return decideShown(req.uid, DECIDE.long);
    case "workflow.approvals":
      return DECIDE.long ? decideApprovals(DRAWN_AT) : undefined;
    case "workflow.waiting":
      return DECIDE.on ? decideWaiting(SESSION, DRAWN_AT) : { result: "waiting", designs: [] };
    default:
      return feedAnswer(req);
  }
}
