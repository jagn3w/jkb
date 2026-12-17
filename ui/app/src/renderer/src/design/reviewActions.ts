// *Review changes*' actions (D53.5, "The operator reviews changes, not spans", and "Pushing back on a
// change is a comment, not a revert"): approve a change, request changes on it (the text left as
// written, a comment thread started on it), or undo it (back to its approved words, or new text
// removed) — one at a time, or approve or request changes on every change read, each in one write.
// Each runs against the version the list was read in, so it acts on the words on screen, never the
// latest. Pure steps over the op seam, so each way they can end is tested without React. Each ends
// with exactly one notice in the screen's own words: jkb's message text is written for the command
// line, and never reaches the reviewer (D53.5, "Undo inverts one change": a refusal reaches the
// operator in plain words chosen by its kind). The raw text goes to the developer console only.

import {
  decodeDesignPushed,
  decodeDesignSettled,
  decodeDesignSpan,
  designOps,
  pushTarget,
  threadOps,
  type DesignPushed,
  type DesignSettled,
  type OpRequest,
  type Outcome,
  type OpResponse,
  type ReviewItem,
} from "@jkb/core";

import type { Doing, Notice, Op } from "./approve";

export const APPROVING_CHANGE: Doing = { during: "the approval was being sent", verb: "approve the change" };
export const APPROVING_ALL: Doing = { during: "the approval was being sent", verb: "approve the changes" };
export const REQUESTING: Doing = { during: "the request for changes was being sent", verb: "request changes" };
export const UNDOING: Doing = { during: "the undo was being sent", verb: "undo the change" };

export interface ReviewAction {
  /** The design. */
  readonly design: string;
  /** The version the list was read in: what the reviewer saw. */
  readonly base: string;
  readonly op: Op;
  readonly onNotice: Notice;
  /** Told `true` when the request is made and `false` once it has ended, whichever way. */
  readonly onBusy?: (busy: boolean) => void;
}

/** Kept for the developer console only: jkb's own words, which the screen never shows. */
function logRaw(what: string, detail: unknown): void {
  console.debug(`review changes: ${what}`, detail);
}

/** A notice's tail for what went wrong after the write without undoing it, in the screen's words. */
function warned(s: DesignSettled): string {
  const w = s.warnings ?? [];
  if (w.length === 0) return "";
  logRaw("warnings after the write", w);
  return " Its pending run requests could not all be closed; they are still listed under Requests.";
}

/** What a refusal as `stale` says: what was read was edited since. The list is read again after. */
export const STALE = "This change was edited after you opened the list, so nothing was done. The list has been read again.";

/** The plain sentence for each kind of refusal; anything else is [`FAILED`]. */
export const REFUSED: Readonly<Record<string, string>> = {
  stale: STALE,
  forbidden: "Code Factory is not allowed to do this with the access it has, so nothing was done.",
  unauthorized: "Code Factory is not allowed to do this with the access it has, so nothing was done.",
  invalid: "jkb could not do this to this change as it reads now, so nothing was done. The list has been read again.",
  not_found: "This change is no longer in the design, so nothing was done. The list has been read again.",
};

/** A refusal of any other kind, or a request that never reached jkb. */
export const FAILED = "jkb could not be reached, or failed while doing this, so nothing was done. Try again in a moment.";

/** The notice for a refusal of `code`: always one of the fixed sentences above, never jkb's text. */
export function refusalNotice(doing: Doing, code: string): string {
  return `Could not ${doing.verb}. ${REFUSED[code] ?? FAILED}`;
}

async function run<T>(args: ReviewAction, doing: Doing, request: OpRequest, decode: (o: Outcome<OpResponse>) => Outcome<T>): Promise<T | undefined> {
  args.onBusy?.(true);
  try {
    let answer: Outcome<T>;
    try {
      answer = decode(await args.op(request));
    } catch (e) {
      logRaw(`${doing.verb}: the request failed`, e);
      args.onNotice(refusalNotice(doing, "unavailable"));
      return undefined;
    }
    if (!answer.ok) {
      logRaw(`${doing.verb}: refused`, answer.error);
      args.onNotice(refusalNotice(doing, answer.error.code));
      return undefined;
    }
    return answer.value;
  } finally {
    args.onBusy?.(false);
  }
}

const ALREADY = "That change was settled already, so nothing was written. The list is read again.";

/**
 * Approve the change `item` shows, as read at `base`: a change to approved text by its handle, a
 * passage edited since approved whole, new text by approving exactly its words.
 */
export async function approveChange(args: ReviewAction & { readonly item: ReviewItem }): Promise<boolean> {
  const { item } = args;
  if (item.kind === "edited" && item.span !== undefined) {
    const span = await run(args, APPROVING_CHANGE, designOps.approve(item.span, args.base), decodeDesignSpan);
    if (span !== undefined) args.onNotice("Approved the passage as it reads now.");
    return span !== undefined;
  }
  if (item.change === undefined) {
    const span = await run(args, APPROVING_CHANGE, threadOps.approveSelection(args.design, args.base, item.from, item.to), decodeDesignSpan);
    if (span !== undefined) args.onNotice("Approved the new text.");
    return span !== undefined;
  }
  const s = await run(args, APPROVING_CHANGE, designOps.approveChanges(args.design, args.base, item.change.handle), decodeDesignSettled);
  if (s !== undefined) args.onNotice(s.already ? ALREADY : `Approved the change.${warned(s)}`);
  return s !== undefined;
}

/**
 * Approve a change its own author approved: the second approval that confirms it, so it is no longer
 * approved by its author alone. A passage approved whole is confirmed by its span, which the op takes
 * in place of a change's handle.
 */
export async function confirmSelfApproved(args: ReviewAction & { readonly handle: string }): Promise<boolean> {
  const s = await run(args, APPROVING_CHANGE, designOps.approveChanges(args.design, args.base, args.handle), decodeDesignSettled);
  if (s !== undefined) args.onNotice(s.already ? ALREADY : `Approved the change too.${warned(s)}`);
  return s !== undefined;
}

/** Approve every change still pending of those read at `base`, new text included, all or none. */
export async function approveAll(args: ReviewAction): Promise<boolean> {
  const s = await run(args, APPROVING_ALL, designOps.approveChanges(args.design, args.base), decodeDesignSettled);
  if (s !== undefined) args.onNotice(s.already ? "Nothing to approve: every change you read is settled already." : `Approved every change you read.${warned(s)}`);
  return s !== undefined;
}

const threadsSaid = (p: DesignPushed): number => p.threads?.length ?? 0;

/** Request changes on the change `item` shows: the text stays as written, and a thread holds `note`. */
export async function requestChanges(args: ReviewAction & { readonly item: ReviewItem; readonly note: string }): Promise<boolean> {
  const p = await run(args, REQUESTING, designOps.requestChanges(args.design, args.base, pushTarget(args.item), args.note), decodeDesignPushed);
  if (p !== undefined) args.onNotice(p.already ? ALREADY : "Requested changes: the text is left as written, and a comment thread asks for them.");
  return p !== undefined;
}

/** Request changes on every change read at `base`, each given a thread holding `note`, all or none. */
export async function requestChangesAll(args: ReviewAction & { readonly note: string }): Promise<boolean> {
  const p = await run(args, REQUESTING, designOps.requestChanges(args.design, args.base, undefined, args.note), decodeDesignPushed);
  if (p !== undefined) {
    const n = threadsSaid(p);
    args.onNotice(
      p.already
        ? "Nothing to ask about: every change you read is settled already."
        : `Requested changes on ${n === 1 ? "1 change" : `${n} changes`}: the text is left as written, with a comment thread on each.`,
    );
  }
  return p !== undefined;
}

/**
 * Undo the change `item` shows: one change back to its approved words, or new text removed; `note`
 * a thread. Undo inverts one change: a passage edited since approval is never rewound, so it is not
 * offered there, and is refused here without asking jkb.
 */
export async function undoChange(args: ReviewAction & { readonly item: ReviewItem; readonly note: string }): Promise<boolean> {
  if (args.item.kind === "edited") {
    args.onNotice("A passage edited since it was approved has no single change to undo: approve it, or request changes on it.");
    return false;
  }
  const p = await run(args, UNDOING, designOps.undoChange(args.design, args.base, pushTarget(args.item), args.note), decodeDesignPushed);
  if (p !== undefined) {
    const what = args.item.change === undefined ? "Removed the new text." : "Undid the change: the text reads as it was approved.";
    args.onNotice(p.already ? ALREADY : threadsSaid(p) > 0 ? `${what} Your note is a comment thread beside it.` : what);
  }
  return p !== undefined;
}
