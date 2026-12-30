//! A design waiting on the operator, for the layout smoke: a session holding one task in design review
//! under the default strategy (only the operator approves), so the rail offers *Read & decide*, and
//! `workflow.show`'s answer for it, with a governing design that replaced an earlier one.
//! `session.summary` and `workflow.show` answer from it while the smoke draws the tab (`DECIDE` in
//! answers.mjs).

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

/** `workflow.show`'s answer for the task, as `jkb_api::Response` serializes it. */
export function decideShown(uid) {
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
      design: {
        text: TEXT,
        summary: "a rail row waiting on you to approve a design opens that design in a sub-tab of the session, with Approve and Reject beside it.",
        decisions_text: TEXT.slice(TEXT.indexOf("Operator decisions:")),
        digest: "0".repeat(64),
        earlier: ["Design:\n\nOpen the task in the Work sub-tab."],
      },
    },
  };
}
