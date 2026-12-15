// *Review changes*' actions (D53.5, "The operator reviews changes, not spans"): approve one change,
// send one back, or approve every change read — each against the version the list was read in, so
// an approval is of the words on screen, never of the latest. Pure steps over the op seam, so each
// way they can end is tested without React. Each ends with exactly one notice, and none names a
// span: the reviewer reviews words.

import { decodeDesignSettled, designOps, type DesignSettled, type OpRequest, type ReviewItem } from "@jkb/core";

import { settle, type Doing, type Notice, type Op } from "./approve";

export const APPROVING_CHANGE: Doing = { during: "the approval was being sent", verb: "approve the change" };
export const APPROVING_ALL: Doing = { during: "the approval was being sent", verb: "approve the changes" };
export const SENDING_BACK: Doing = { during: "the change was being sent back", verb: "send the change back" };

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

async function run(args: ReviewAction, doing: Doing, request: OpRequest): Promise<DesignSettled | undefined> {
  args.onBusy?.(true);
  try {
    return await settle(async () => decodeDesignSettled(await args.op(request)), doing, args.onNotice);
  } finally {
    args.onBusy?.(false);
  }
}

const ALREADY = "That change was settled already, so nothing was written. The list is read again.";

/** Approve the one change `item` shows, by its handle, as read at `base`. */
export async function approveChange(args: ReviewAction & { readonly item: ReviewItem }): Promise<DesignSettled | undefined> {
  const change = args.item.change;
  if (change === undefined) {
    args.onNotice("Only a change to approved text is approved on its own here: use Approve all, or select the text and choose Approve.");
    return undefined;
  }
  const s = await run(args, APPROVING_CHANGE, designOps.approveChanges(args.design, args.base, change.handle));
  if (s !== undefined) args.onNotice(s.already ? ALREADY : `Approved the change.${warned(s)}`);
  return s;
}

/** Send the one change `item` shows back, as read at `base`: its words as they were approved. */
export async function sendBackChange(args: ReviewAction & { readonly item: ReviewItem }): Promise<DesignSettled | undefined> {
  const change = args.item.change;
  if (change === undefined) {
    args.onNotice("Only a change to approved text can be sent back: new text has no approved words to go back to.");
    return undefined;
  }
  const s = await run(args, SENDING_BACK, designOps.sendBack(change, args.base));
  if (s !== undefined) args.onNotice(s.already ? ALREADY : `Sent the change back: the text reads as it was approved.${warned(s)}`);
  return s;
}

/** Approve every change still pending of those read at `base`, new text included, all or none. */
export async function approveAll(args: ReviewAction): Promise<DesignSettled | undefined> {
  const s = await run(args, APPROVING_ALL, designOps.approveChanges(args.design, args.base));
  if (s !== undefined) args.onNotice(s.already ? "Nothing to approve: every change you read is settled already." : `Approved every change you read.${warned(s)}`);
  return s;
}
