//! Which request the *Review & run* overlay shows, and when a request's summary is read again: kept
//! apart from React so the rules are tested without a window.
//
// - The overlay is one request's: it is mounted by the request's id (`reviewKey`), so another
//   request's review starts from nothing — none of the last one's start, error, note or busy buttons.
// - A request the overlay acted on stays shown once it leaves the open list (`reviewTarget`): a
//   decline that went through says so, rather than "no longer waiting". A run that started shows its
//   output instead (`afterRun`).
// - A request still open has its argv's facts read again on every change the feed announces
//   (`argvFreshness`), so a card's Peek is as fresh as the overlay's.

import type { ExecView } from "@jkb/core";

import type { ExecPreview } from "../../../shared/bridge";
import { runBlocked } from "./queue";

/** The overlay over the terminal, as far as a review is concerned. */
export type ReviewOverlay =
  | { readonly kind: "review"; readonly id: string; readonly held?: ExecView }
  | { readonly kind: "output"; readonly id: string };

/** The key a review or an output view is mounted by: its request's id. */
export function reviewKey(o: ReviewOverlay): string {
  return `${o.kind}:${o.id}`;
}

/**
 * The request a review overlay shows: the open one with its id, or the one it acted on (`held`)
 * once it has left the open list. `undefined`: it is no longer waiting, and the overlay did nothing.
 */
export function reviewTarget(open: readonly ExecView[] | undefined, o: ReviewOverlay | undefined): ExecView | undefined {
  if (o?.kind !== "review") return undefined;
  return (open ?? []).find((v) => v.id === o.id) ?? (o.held?.id === o.id ? o.held : undefined);
}

/** The overlay once a run began: its output, live. */
export function afterRun(id: string): ReviewOverlay {
  return { kind: "output", id };
}

/** The overlay once a decline went through: the same review, holding the request as declined. */
export function afterDecline(request: ExecView): ReviewOverlay {
  return { kind: "review", id: request.id, held: request };
}

/** What re-reads a request's argv facts: every announced change while it is open, never once it ended. */
export function argvFreshness(state: string, version: number): number {
  return state === "pending" || state === "running" ? version : 0;
}

// ---- the prefetched preview ------------------------------------------------------------------
//
// Main computes each pending request's preview ahead (the Executions design, "A request's preview is
// ready before the operator opens it"). The overlay opens on it at once, and re-checks it: Run waits
// until the re-check confirms the preview on screen still holds (`reviewBlocked`), and the preview
// says when it was checked (`checkedNote`).

/** Why Run waits while a prefetched preview is re-checked. */
export const RECHECKING = "Re-checking that the tree and the program file are still what this preview shows…";

/**
 * Why Run may not be clicked for the preview on screen: while it is a prefetched one not yet
 * re-checked (`confirmed` false), always; then `runBlocked`'s reasons.
 */
export function reviewBlocked(preview: ExecPreview | undefined, confirmed: boolean): string | undefined {
  if (preview !== undefined && !confirmed) return RECHECKING;
  return runBlocked(preview);
}

/** `ms` as the operator's local clock shows it: `14:02`. */
export function clock(ms: number): string {
  const d = new Date(ms);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

/**
 * The preview's "checked 14:02", and what that check covered: the words, and their explanation (an
 * explained word, the shell design's dotted underline). `undefined` for a preview with no time.
 */
export function checkedNote(preview: ExecPreview | undefined, confirmed: boolean): { readonly text: string; readonly explain: string } | undefined {
  if (preview?.checkedAt === undefined) return undefined;
  const checked = clock(preview.checkedAt);
  const computed = clock(preview.computedAt ?? preview.checkedAt);
  if (!confirmed) {
    return {
      text: `checked ${checked}, re-checking`,
      explain: `Computed ahead, at ${checked}: the tree pinned and compared with the request's pin, the program file read, and the diff taken. Run waits while it is checked again that the tree is still the pinned one and the program file is unchanged.`,
    };
  }
  if (preview.computedAt !== undefined && preview.computedAt !== preview.checkedAt) {
    return {
      text: `checked ${checked}`,
      explain: `At ${checked} the tree was checked to be still the one this preview shows, and the program file unchanged. The base, the diff and the program file shown were computed at ${computed}; Check again computes them anew.`,
    };
  }
  return {
    text: `checked ${checked}`,
    explain: `At ${checked} the tree was pinned and compared with the request's pin, the program file read, and the diff shown taken. Check again computes them anew.`,
  };
}
