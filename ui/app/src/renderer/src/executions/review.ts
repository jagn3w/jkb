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
