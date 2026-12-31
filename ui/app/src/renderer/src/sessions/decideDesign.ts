//! A design waiting on the operator, decided in its own tab (the Sessions tab design, "A design waiting
//! on you opens as a sub-tab too") and at the top of the Tasks pane wherever a task opens (the Code
//! Factory design, "The Tasks pane is `task.show` and `task.edit`"), both through `DecisionBar`: kept
//! apart from React so its rules are tested without a window.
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
 * `held`: why neither may be pressed yet though the design waits (`screenHeld`), each button's hover.
 */
export function decisionButtons(
  shown: WorkflowShown | undefined,
  note: string,
  busy: boolean,
  held?: string,
): { readonly approve: ButtonState; readonly reject: ButtonState; readonly blocked: string | undefined } {
  const blocked = blockedWhy(shown);
  if (held !== undefined && blocked === undefined) {
    return { approve: { enabled: false, why: held }, reject: { enabled: false, why: held }, blocked };
  }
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
 * Whether a pane that opens any task (the Design tab's Tasks pane) draws the decision: once a read
 * says the task waits in design review, with a design to read, on a decision jkb lets the operator
 * make from here (`may_fire` offers Approve or Reject), and from then on in that pane, so the answer
 * and the "no longer waiting" line stay after the decision. `seenWaiting`: it was true before.
 */
export function decisionShown(shown: WorkflowShown | undefined, seenWaiting: boolean): boolean {
  if (seenWaiting) return true;
  if (shown === undefined) return false;
  return shown.phase === DESIGN_REVIEW && shown.design !== null && (shown.may_fire.includes("approve_design") || shown.may_fire.includes("reject_design"));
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

/**
 * Where the design a task is approved on starts in its text: the offsets of the last line that opens
 * a Design section (`Design:` or `Design (`, jkb's own heading rule in
 * `jkb_core::workflow::approvals::starts_design`), its heading line's end second; `undefined` when
 * the text has none. Where *Read the design* scrolls the task's text to.
 */
export function lastDesignAt(text: string): { readonly from: number; readonly to: number } | undefined {
  let found: { from: number; to: number } | undefined;
  let at = 0;
  for (const line of text.split("\n")) {
    if (line.startsWith("Design:") || line.startsWith("Design (")) found = { from: at, to: at + line.length };
    at += line.length + 1;
  }
  return found;
}

/**
 * The design a task's text governs by, as jkb finds it (`jkb_core::workflow::approvals::governing`):
 * its last Design section, from its heading to the end, trimmed at its end; `undefined` with none.
 */
export function governingSection(text: string): string | undefined {
  const at = lastDesignAt(text);
  return at === undefined ? undefined : text.slice(at.from).trimEnd();
}

/** Why the pane holds the decision while it reads the task's text again. */
export const READING_NEW_TEXT = "The design changed since this pane read the task: reading its new text before you decide.";
/** Why the pane holds the decision while the operator's unsaved edit is on screen. */
export const DRAFT_ON_SCREEN = "Your unsaved edit is on screen, not the design jkb has: save or revert it before you decide.";

/**
 * Why a pane that shows a task's text beside the decision (the Tasks pane) must not offer Approve or
 * Reject yet, or `undefined` when it may: the decision names jkb's design (`design.text`), so the
 * design the text on `screen` governs by must be that one, word for word. Otherwise the operator
 * would decide text they have not seen: the pane is still reading the task (`screen` undefined), it
 * read the task before the design changed (`READING_NEW_TEXT`: read it again), or the operator's own
 * edit is on screen (`DRAFT_ON_SCREEN`).
 */
export function screenHeld(screen: { readonly text: string; readonly draft: boolean } | undefined, design: { readonly text: string }): string | undefined {
  if (screen === undefined) return READING_NEW_TEXT;
  if (governingSection(screen.text) === design.text) return undefined;
  return screen.draft ? DRAFT_ON_SCREEN : READING_NEW_TEXT;
}
