//! What a session's Requests panel shows, and in what order (the Sessions tab design, "The Requests
//! panel shows what is open, and only the last five finished"): every pending and running request;
//! then every finished failure the operator has not opened; then the most recent other finished
//! requests, five at first, *Show N more* adding twenty at a time. Nothing open, and no unseen
//! failure, is ever behind *Show N more*.
//
// Pure, so the rule is tested without a window.

import { EXEC_ENDED_STATES, type ExecView } from "@jkb/core";

/** How many of the other finished requests the panel shows at first. */
export const FINISHED_SHOWN = 5;

/** How many more each *Show N more* adds. */
export const SHOW_MORE_STEP = 20;

/** The panel's rows, in the order drawn. */
export interface Shown {
  /** Waiting on the operator, oldest first. */
  readonly waiting: readonly ExecView[];
  /** Running, oldest first. */
  readonly running: readonly ExecView[];
  /** Finished failures the operator has not opened, newest first: never hidden. */
  readonly unseen: readonly ExecView[];
  /** The most recent other finished requests, newest first, at most `limit`. */
  readonly recent: readonly ExecView[];
  /** The N of *Show N more*: how many the next click adds, 0 when there are none. */
  readonly more: number;
}

/** `exec-<n>`'s n, for ordering newest first; an id that is not one sorts last. */
function seq(v: ExecView): number {
  const m = /^exec-([0-9]+)$/.exec(v.id);
  return m === null ? -1 : Number(m[1]);
}

/**
 * The panel's rows for one session.
 * - `open`: the session's pending and running requests, in any order;
 * - `finished`: the session's history as read, newest first (rows still open in it are left out:
 *   `open` is the live list);
 * - `known`: unseen failures known elsewhere (the window's newest read), shown even when the
 *   session's own read stopped before reaching them;
 * - `unseen`: whether a request is a failure the operator has not opened;
 * - `limit`: how many of the other finished requests are shown;
 * - `unread`: whether the session's history has rows the read did not reach.
 */
export function requestsShown(input: {
  readonly open: readonly ExecView[];
  readonly finished: readonly ExecView[];
  readonly known?: readonly ExecView[];
  readonly unseen: (v: ExecView) => boolean;
  readonly limit: number;
  readonly unread?: boolean;
}): Shown {
  const waiting = input.open.filter((v) => v.state === "pending");
  const running = input.open.filter((v) => v.state === "running");
  const ended = input.finished.filter((v) => EXEC_ENDED_STATES.includes(v.state));
  const unseenById = new Map<string, ExecView>();
  for (const v of [...ended, ...(input.known ?? [])]) if (input.unseen(v) && !unseenById.has(v.id)) unseenById.set(v.id, v);
  const unseen = [...unseenById.values()].sort((a, b) => seq(b) - seq(a));
  const others = ended.filter((v) => !unseenById.has(v.id));
  const limit = Math.max(0, input.limit);
  const hidden = Math.max(0, others.length - limit);
  // The read stops once it holds a full step beyond the limit, so `hidden` is exact up to the step.
  const more = hidden > 0 ? Math.min(SHOW_MORE_STEP, hidden) : input.unread === true ? SHOW_MORE_STEP : 0;
  return { waiting, running, unseen, recent: others.slice(0, limit), more };
}

/**
 * Whether a newest-first read of a session's history holds enough to draw it with `limit` shown:
 * a full step of other finished requests beyond the limit, so *Show N more* can say its N.
 */
export function enoughFinished(rows: readonly ExecView[], limit: number, unseen: (v: ExecView) => boolean): boolean {
  let others = 0;
  for (const v of rows) if (EXEC_ENDED_STATES.includes(v.state) && !unseen(v)) others++;
  return others >= limit + SHOW_MORE_STEP;
}

/** The limit after one *Show N more*. */
export function showMore(limit: number): number {
  return limit + SHOW_MORE_STEP;
}
