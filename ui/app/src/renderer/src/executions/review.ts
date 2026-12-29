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

import { escapeArg, execChainId, type BaseAnswer, type ExecView } from "@jkb/core";

import type { ExecPreview, PreviewBase } from "../../../shared/bridge";
import { runBlocked } from "./queue";

/**
 * The overlay over the terminal, as far as a review is concerned: a request's review or output, or a
 * task's design waiting on the operator (`design`, its id the task's uid, its title for the tab).
 */
export type ReviewOverlay =
  | { readonly kind: "review"; readonly id: string; readonly held?: ExecView }
  | { readonly kind: "output"; readonly id: string }
  | { readonly kind: "design"; readonly id: string; readonly title?: string };

/**
 * The key a review or an output view is mounted by: its request's id — or, for a chain
 * (`exec-chain-<n>`), `chain:<id>`: the chain's one review, which becomes its output once run.
 */
export function reviewKey(o: ReviewOverlay): string {
  return execChainId(o.id) === undefined ? `${o.kind}:${o.id}` : `chain:${o.id}`;
}

/**
 * Whether the request tab for `id` is over: a request once the ended list has it, or the open list
 * was read whole without it; a chain (`exec-chain-<n>`) once the open list, read whole, holds none of
 * its steps. A design tab (`design`: `id` is a task, and `holds` its session's holds, `undefined`
 * while unread) once the session no longer holds the task, or holds it in a phase other than
 * `design_review`.
 */
export function requestTabEnded(
  id: string,
  open: readonly ExecView[],
  ended: readonly ExecView[],
  openCut: boolean,
  design?: { readonly holds: readonly { readonly uid: string; readonly phase: string | null }[] | undefined },
): boolean {
  if (design !== undefined) {
    if (design.holds === undefined) return false;
    const hold = design.holds.find((h) => h.uid === id);
    return hold === undefined || hold.phase !== "design_review";
  }
  if (execChainId(id) !== undefined) return !openCut && !open.some((v) => v.chain === id);
  return ended.some((v) => v.id === id) || (!openCut && !open.some((v) => v.id === id));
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

/**
 * Whether the preview on screen is still confirmed once the review's visibility goes from `was` to
 * `now`: a review hidden, or shown again, is not — Run waits for the re-check its showing starts.
 * Applied while rendering, so the first frame shown again already has Run disabled.
 */
export function confirmedAcrossShow(confirmed: boolean, was: boolean, now: boolean): boolean {
  return was === now ? confirmed : false;
}

// ---- the base ------------------------------------------------------------------------------------
//
// Every preview's diff is taken against the base the clean clone already knows; the review then asks
// the remote, live, once, within a deadline (the Executions design, "Asking the remote never holds
// Run"). Run waits for none of it: `reviewBlocked` never looks at the base.

/** What the review says while the remote is asked: `checking the base with GitHub…`. */
export function checkingBase(url: string | undefined): string {
  return `Checking the base with ${escapeArg(remoteName(url))}…`;
}

/** The label of a base the remote did not confirm because it could not be reached in time. */
export const BASE_UNREACHED = "base not verified: could not reach the remote";

/** A remote URL as the operator knows it: `GitHub` for github.com, else its host; `the remote` when unreadable. */
export function remoteName(url: string | undefined): string {
  if (url === undefined || url === "") return "the remote";
  // `https://host/…`, `ssh://[user@]host[:port]/…`, or scp-like `[user@]host:path`.
  const m = /^[a-z][a-z0-9+.-]*:\/\/(?:[^@/]*@)?([^/:]+)/i.exec(url) ?? /^(?:[^@/:]*@)?([^/:]+):/.exec(url);
  const host = m?.[1]?.toLowerCase();
  if (host === undefined || host === "") return "the remote";
  return host === "github.com" || host.endsWith(".github.com") ? "GitHub" : host;
}

/** When the clean clone last fetched, in words: `today at 14:02`, `on 2026-12-12 at 14:02`, or that it is not known. */
export function fetchedWhen(ms: number | undefined, now: number): string {
  if (ms === undefined) return "when, it cannot tell";
  const d = new Date(ms);
  const n = new Date(now);
  const sameDay = d.getFullYear() === n.getFullYear() && d.getMonth() === n.getMonth() && d.getDate() === n.getDate();
  if (sameDay) return `today at ${clock(ms)}`;
  const day = `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
  return `on ${day} at ${clock(ms)}`;
}

/** What a diff was taken against, said of the base answer it was taken against. */
function diffAgainst(b: BaseAnswer, now: number): string {
  if (b.state !== "verified") return "The diff below is against the request's own HEAD label, which the container could have moved.";
  if (b.source === "ls-remote") return `The diff below is against ${b.sha.slice(0, 12)}, the remote's tip when it was last asked.`;
  return `The diff below is against ${b.sha.slice(0, 12)}, the tip of ${escapeArg(b.ref.replace(/^refs\/heads\//, ""))} the clean clone last fetched, ${fetchedWhen(b.fetchedAtMs, now)}.`;
}

/** Which base line is shown, for its explanation (`EXPLAIN.requests.baseSaid`): `why` the remote gave no answer. */
export type BaseFacts =
  | { readonly kind: "checking" | "not_asked" | "unverified" | "verified" }
  | { readonly kind: "unreached"; readonly why: string };

/**
 * What the review says of the base, as one line: `lead` (bold, explained from `facts` by
 * `EXPLAIN.requests.baseSaid`) and `text`; `warn` when it is not a base the remote confirmed.
 * `asking`: the review is asking the remote now. `undefined` when there is nothing to say (no base,
 * or no repository).
 */
export function baseLine(
  base: PreviewBase | undefined,
  asking: boolean,
  now: number,
): { readonly lead: string; readonly text: string; readonly facts: BaseFacts; readonly warn: boolean } | undefined {
  if (base === undefined || base.state === "no_repo") return undefined;
  const known = base.state === "not_asked" || base.state === "unreached" ? base.offline : base;
  if (asking) {
    const url = known.state === "verified" ? known.url : undefined;
    return { lead: checkingBase(url), text: ` ${diffAgainst(known, now)}`, facts: { kind: "checking" }, warn: false };
  }
  switch (base.state) {
    case "not_asked":
      return { lead: "base not verified: the remote was not asked", text: `. ${diffAgainst(base.offline, now)}`, facts: { kind: "not_asked" }, warn: true };
    case "unreached":
      return { lead: BASE_UNREACHED, text: `. ${diffAgainst(base.offline, now)}`, facts: { kind: "unreached", why: escapeArg(base.why) }, warn: true };
    case "unverified":
      return { lead: "base unverified", text: `: ${escapeArg(base.message)}. ${diffAgainst(base, now)}`, facts: { kind: "unverified" }, warn: true };
    case "verified":
      return { lead: "Base", text: ` ${base.sha.slice(0, 12)} (${escapeArg(base.ref)} of ${escapeArg(base.url)}, verified by ${escapeArg(base.source)}).`, facts: { kind: "verified" }, warn: false };
  }
}

/** `ms` as the operator's local clock shows it: `14:02`. */
export function clock(ms: number): string {
  const d = new Date(ms);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

/**
 * The preview's "checked 14:02", and what that check covered: the words, and the facts its
 * explanation (`EXPLAIN.requests.checked`, an explained word) is said from. `undefined` for a preview
 * with no time.
 */
export function checkedNote(
  preview: Pick<ExecPreview, "checkedAt" | "computedAt"> | undefined,
  confirmed: boolean,
): { readonly text: string; readonly facts: { readonly confirmed: boolean; readonly checkedAt: number; readonly computedAt: number } } | undefined {
  if (preview?.checkedAt === undefined) return undefined;
  const checked = clock(preview.checkedAt);
  const facts = { confirmed, checkedAt: preview.checkedAt, computedAt: preview.computedAt ?? preview.checkedAt };
  return { text: confirmed ? `checked ${checked}` : `checked ${checked}, re-checking`, facts };
}
