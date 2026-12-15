// *Review changes*' actions (D53.5, "The operator reviews changes, not spans", and "Pushing back on a
// change is a comment, not a revert"): approve a change, request changes on it (the text left as
// written, a comment thread started on it), or undo it (back to its approved words, or new text
// removed) — one at a time, or approve or request changes on every change read, each in one write.
// Each runs against the version the list was read in, so it acts on the words on screen, never the
// latest. Pure steps over the op seam, so each way they can end is tested without React. Each ends
// with exactly one notice, and none names a span: the reviewer reviews words.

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

import { settle, type Doing, type Notice, type Op } from "./approve";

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

/** A notice's tail for what went wrong after the write without undoing it. */
function warned(s: DesignSettled): string {
  const w = s.warnings ?? [];
  return w.length === 0 ? "" : ` ${w.join(" ")}`;
}

/**
 * What a refusal as `stale` says: what was read was edited since. jkb words its own message for the
 * command line; the screen says it in its own plain words, and reads the list again (the caller's
 * pull), so no span or handle ever reaches the reviewer.
 */
export const STALE = "This change was edited after you opened the list, so nothing was done. The list has been read again.";

async function run<T>(args: ReviewAction, doing: Doing, request: OpRequest, decode: (o: Outcome<OpResponse>) => Outcome<T>): Promise<T | undefined> {
  args.onBusy?.(true);
  try {
    return await settle(
      async () => {
        const answer = decode(await args.op(request));
        return !answer.ok && answer.error.code === "stale" ? { ok: false, error: { ...answer.error, message: STALE } } : answer;
      },
      doing,
      args.onNotice,
    );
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

/** Undo the change `item` shows: back to its approved words, or new text removed; `note` a thread. */
export async function undoChange(args: ReviewAction & { readonly item: ReviewItem; readonly note: string }): Promise<boolean> {
  if (args.item.kind === "edited") {
    // Not offered: a passage edited since approval has no approved words to go back to here, and
    // removing it would remove words once approved.
    args.onNotice("A passage edited since it was approved cannot be undone here: approve it, or request changes on it.");
    return false;
  }
  const p = await run(args, UNDOING, designOps.undoChange(args.design, args.base, pushTarget(args.item), args.note), decodeDesignPushed);
  if (p !== undefined) {
    const what = args.item.change === undefined ? "Removed the new text." : "Undid the change: the text reads as it was approved.";
    args.onNotice(p.already ? ALREADY : threadsSaid(p) > 0 ? `${what} Your note is a comment thread beside it.` : what);
  }
  return p !== undefined;
}
