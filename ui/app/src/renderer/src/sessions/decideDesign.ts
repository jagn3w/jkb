//! A design waiting on the operator, decided in its own tab (the Sessions tab design, "A design waiting
//! on you opens as a sub-tab too"): kept apart from React so its rules are tested without a window.
//
// - Approve and Reject are offered only when jkb says the operator may fire them from here
//   (`workflow.show`'s `may_fire`), and only while the task is still in design review with a design
//   to read; otherwise a line says why.
// - Reject takes a note: a rejection without a reason gives the designer nothing. That rule is the
//   app's; jkb accepts a reject with none.
// - Each fire names the digest of the design on screen, so a design edited since it was read is
//   refused (`stale`) rather than approved unseen. The tab then reads it again, keeps the note, and
//   marks the text "changed since you opened it".

import { boardOps, phaseWord, type WorkflowMove, type WorkflowShown } from "@jkb/core";

/** The phase a design waits on the operator in. */
export const DESIGN_REVIEW = "design_review";

/** The two decisions the tab offers. */
export type DesignDecisionEvent = "approve_design" | "reject_design";

/** Why Reject waits: a rejection with no note gives the designer nothing. */
export const REJECT_NEEDS_NOTE = "Write a note first: a rejection without a reason gives the designer nothing to go on.";

/** One button's state: whether it can be pressed, and why not when it cannot. */
export interface ButtonState {
  readonly enabled: boolean;
  readonly why: string | undefined;
}

/**
 * Approve's and Reject's states for the workflow read (`undefined` while it is read), the note
 * written, and whether a decision is being sent; `blocked`, the line that says why neither is offered.
 */
export function decisionButtons(
  shown: WorkflowShown | undefined,
  note: string,
  busy: boolean,
): { readonly approve: ButtonState; readonly reject: ButtonState; readonly blocked: string | undefined } {
  const blocked = blockedWhy(shown);
  const open = shown !== undefined && blocked === undefined && !busy;
  const may = (event: DesignDecisionEvent): boolean => open && shown.may_fire.includes(event);
  const hasNote = note.trim() !== "";
  return {
    approve: { enabled: may("approve_design"), why: blocked },
    reject: { enabled: may("reject_design") && hasNote, why: blocked ?? (hasNote ? undefined : REJECT_NEEDS_NOTE) },
    blocked,
  };
}

/** Why the tab offers no decision on what it read, or `undefined` when it offers one. */
function blockedWhy(shown: WorkflowShown | undefined): string | undefined {
  if (shown === undefined) return undefined;
  if (shown.phase !== DESIGN_REVIEW) return `It is no longer waiting on a design approval: it is now ${phaseWord(shown.phase)}.`;
  if (shown.design === null) return "Its description has no Design section, so there is nothing here to approve.";
  if (!shown.may_fire.includes("approve_design") && !shown.may_fire.includes("reject_design")) {
    return "This session's strategy already lets its coordinator decide this design, so it does not wait on you.";
  }
  return undefined;
}

/**
 * Whether the design on screen is not the one the tab first showed: its digest `now` differs from
 * the digest it had when it was `opened`. `false` until both are known.
 */
export function changedSince(opened: string | undefined, now: string | undefined): boolean {
  return opened !== undefined && now !== undefined && opened !== now;
}

/** The fire a decision sends: from design review, with the note when one was written, naming the digest on screen. */
export function decisionOp(uid: string, event: DesignDecisionEvent, note: string, digest: string): ReturnType<typeof boardOps.fire> {
  const n = note.trim();
  return boardOps.fire(uid, event, DESIGN_REVIEW, n === "" ? undefined : n, digest);
}

/** What the tab says once jkb answered a decision: what happened, or the refusal's own words. */
export function answerWords(event: DesignDecisionEvent, move: WorkflowMove): { readonly text: string; readonly ok: boolean } {
  if (move.moved) {
    return event === "approve_design"
      ? { text: "Approved: the task is now waiting to be built.", ok: true }
      : { text: "Rejected: the design is back with the designer, with your note.", ok: true };
  }
  if (move.refusal !== null) return { text: move.refusal, ok: false };
  return { text: `Nothing moved: it is ${phaseWord(move.phase)}.`, ok: false };
}

/** Whether a failed decision was refused because the design changed since it was read: read it again. */
export function isDesignChanged(code: string): boolean {
  return code === "stale";
}
