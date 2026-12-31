//! Which designs approved without the operator the operator has seen: the header's "N approved
//! without you" and the "new" mark in *Decisions* (the Sessions design, "Approved without you").
//! "Seen" is the window's localStorage, a convenience and never a record, as `executions/opened.ts`
//! is for opened runs: another window, or a cleared store, shows the count again, which is harmless
//! for a feed read after the fact. The CLI shows everything.
//
// Pure apart from the storage it is handed, so the rules are tested without a window. A session's
// mark is the newest approval row seen: rows ascend with no clock and no ties, so "newer than the
// mark" is exact where a timestamp would not be.

import { useSyncExternalStore } from "react";

import type { ApprovalRef } from "@jkb/core";

/** Where the window keeps what it has seen. */
export const SEEN_KEY = "jkb.app.approvals.seen";

/** The most sessions kept; the lowest marks go first. */
export const SEEN_MAX = 500;

/**
 * What the window has seen: per session, the newest approval row seen, and `since`, when the window
 * first kept the record. An approval made before `since` counts as seen, so the first start does not
 * flag every approval in history.
 */
export interface Seen {
  readonly since: number;
  readonly marks: Readonly<Record<string, number>>;
}

/** The record as stored, or a fresh one starting `now` when there is none or it is unreadable. */
export function parseSeen(stored: string | null, now: number): Seen {
  if (stored !== null) {
    try {
      const v: unknown = JSON.parse(stored);
      const o = v as { since?: unknown; marks?: unknown } | null;
      if (typeof o === "object" && o !== null && typeof o.since === "number" && Number.isFinite(o.since) && typeof o.marks === "object" && o.marks !== null && !Array.isArray(o.marks)) {
        const marks: Record<string, number> = {};
        for (const [k, m] of Object.entries(o.marks as Record<string, unknown>)) if (typeof m === "number" && Number.isFinite(m)) marks[k] = m;
        return { since: o.since, marks };
      }
    } catch {
      // Unreadable: start again.
    }
  }
  return { since: now, marks: {} };
}

/** `session` seen up to approval `row` (a mark only ever moves forward), keeping the `SEEN_MAX` highest marks. */
export function withSeen(s: Seen, session: string, row: number): Seen {
  if ((s.marks[session] ?? Number.NEGATIVE_INFINITY) >= row) return s;
  const entries = Object.entries({ ...s.marks, [session]: row })
    .sort((a, b) => b[1] - a[1])
    .slice(0, SEEN_MAX);
  return { since: s.since, marks: Object.fromEntries(entries) };
}

/** Whether approval `a` of `session` is one the operator has not seen: newer than its mark, made since the record began. */
export function unseen(s: Seen, session: string, a: Pick<ApprovalRef, "row" | "at">): boolean {
  if (a.row <= (s.marks[session] ?? Number.NEGATIVE_INFINITY)) return false;
  const at = Date.parse(a.at);
  return !Number.isFinite(at) || at >= s.since;
}

/** How many of `session`'s approvals are unseen: the header's count. */
export function unseenCount(s: Seen, session: string, approvals: readonly Pick<ApprovalRef, "row" | "at">[]): number {
  return approvals.filter((a) => unseen(s, session, a)).length;
}

/** The approvals that need the operator, and the ones already made. */
export interface ApprovalsSplit<A> {
  readonly attention: readonly A[];
  readonly decided: readonly A[];
}

/**
 * Which approvals need the operator (the Sessions design, "Decided ones hidden by default"): one new
 * to them (`isFresh`: unseen when the page opened, as the "new" mark and the header's count say), or
 * one a Revisit sent back to them (`design_review`). Every other approval is already made: seen
 * before, or since built, landed or cancelled. Each list keeps jkb's order, newest first.
 */
export function splitApprovals<A extends { readonly phase: string }>(approvals: readonly A[], isFresh: (a: A) => boolean): ApprovalsSplit<A> {
  const attention: A[] = [];
  const decided: A[] = [];
  for (const a of approvals) (isFresh(a) || a.phase === "design_review" ? attention : decided).push(a);
  return { attention, decided };
}

// ---- the window's store ------------------------------------------------------------------------

const listeners = new Set<() => void>();
let current: Seen | undefined;

function read(): Seen {
  if (current === undefined) {
    current = parseSeen(window.localStorage.getItem(SEEN_KEY), Date.now());
    window.localStorage.setItem(SEEN_KEY, JSON.stringify(current));
  }
  return current;
}

/** Mark `session` seen up to `row`, and tell every reader (the header's count clears). */
export function markSeen(session: string, row: number): void {
  const next = withSeen(read(), session, row);
  if (next === current) return;
  current = next;
  window.localStorage.setItem(SEEN_KEY, JSON.stringify(next));
  for (const l of listeners) l();
}

/** The window's record, kept current. */
export function useSeen(): Seen {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    read,
    () => NOTHING_SEEN,
  );
}

/** Outside a window (a server render) nothing is seen. */
const NOTHING_SEEN: Seen = { since: 0, marks: {} };
