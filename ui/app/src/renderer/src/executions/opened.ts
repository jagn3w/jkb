//! Which failed runs the operator has opened: the red dot a failure keeps on its history row, its
//! session's chip and the Sessions tab until its output is opened (the Sessions tab design, "A request
//! is shown by its command"). "Opened" is the window's localStorage, a convenience and never a record:
//! another window, or a cleared store, shows the dot again.
//
// Pure apart from the storage it is handed, so the rules are tested without a window.

import { execExitCode, type ExecView } from "@jkb/core";

/** Where the window keeps what it opened. */
export const OPENED_KEY = "jkb.app.exec.opened";

/** The most ids kept; the oldest go first. */
export const OPENED_MAX = 500;

/** A run that failed: it finished with a status other than 0 (an exit, a signal, a timeout, an interruption). */
export function isFailure(v: Pick<ExecView, "state" | "outcome" | "exit_status">): boolean {
  return v.state === "finished" && execExitCode(v) !== 0;
}

/**
 * What the window has opened: the ids, and `since`, when the window first kept the record. A failure
 * that ended before `since` counts as seen, so the first start does not dot every failure in history.
 */
export interface Opened {
  readonly since: number;
  readonly ids: readonly string[];
}

/** The record as stored, or a fresh one starting `now` when there is none or it is unreadable. */
export function parseOpened(stored: string | null, now: number): Opened {
  if (stored !== null) {
    try {
      const v: unknown = JSON.parse(stored);
      const o = v as { since?: unknown; ids?: unknown } | null;
      if (
        typeof o === "object" &&
        o !== null &&
        typeof o.since === "number" &&
        Number.isFinite(o.since) &&
        Array.isArray(o.ids) &&
        o.ids.every((x) => typeof x === "string")
      ) {
        return { since: o.since, ids: (o.ids as string[]).slice(-OPENED_MAX) };
      }
    } catch {
      // Unreadable: start again.
    }
  }
  return { since: now, ids: [] };
}

/** `id` added (once), keeping the newest `OPENED_MAX`. */
export function withOpened(o: Opened, id: string): Opened {
  if (o.ids.includes(id)) return o;
  return { since: o.since, ids: [...o.ids, id].slice(-OPENED_MAX) };
}

/** Whether `v` is a failure the operator has not opened: the dot. */
export function unseenFailure(o: Opened, v: Pick<ExecView, "id" | "state" | "outcome" | "exit_status" | "ended_at">): boolean {
  if (!isFailure(v) || o.ids.includes(v.id)) return false;
  return (v.ended_at ?? Number.POSITIVE_INFINITY) >= o.since;
}
