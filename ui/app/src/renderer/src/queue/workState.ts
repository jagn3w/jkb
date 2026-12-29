//! The work states as the Tasks tab draws them: a short mark for each task (being worked on now,
//! claimed, waiting), a plan's counts, the state filter, and the facts each hover sentence names.
//
// Pure. The states themselves are jkb's (`crates/jkb-core/src/work_state.rs`, decoded by
// `@jkb/core`'s `work.ts`): nothing here decides whether a task is being worked on.

import type { PlanWork, WorkState, WorkStateName, Worker } from "@jkb/core";

import { agoWords } from "../sessions/end";

/** The state filter: every state, or one. */
export type StateFilter = "all" | WorkStateName;
export const STATE_FILTERS: readonly StateFilter[] = ["all", "active", "claimed", "waiting"];

/** The filter's words. */
export const STATE_LABEL: Readonly<Record<StateFilter, string>> = {
  all: "All",
  active: "Being worked on",
  claimed: "Claimed",
  waiting: "Waiting",
};

/** A task's mark, as drawn. */
export const STATE_MARK: Readonly<Record<WorkStateName, string>> = {
  active: "being worked on",
  claimed: "claimed",
  waiting: "waiting",
};

/** Whether a task in `work` shows under `filter`: a task with no state (an older daemon) only under All. */
export function taskShows(work: WorkState | null, filter: StateFilter): boolean {
  return filter === "all" || work?.state === filter;
}

/** Whether a plan whose tasks are `work` shows under `filter`: it has at least one task in that state. */
export function planShows(work: PlanWork | null, filter: StateFilter): boolean {
  if (filter === "all") return true;
  if (work === null) return false;
  return work[filter] > 0;
}

/** A plan's counts in words: "2 being worked on · 1 claimed · 5 waiting", zero counts left out. */
export function planCountsWords(work: PlanWork): string {
  const parts: string[] = [];
  if (work.active > 0) parts.push(`${work.active} being worked on`);
  if (work.claimed > 0) parts.push(`${work.claimed} claimed`);
  if (work.waiting > 0) parts.push(`${work.waiting} waiting`);
  return parts.length === 0 ? "nothing left to do" : parts.join(" · ");
}

/** Who a worker is, in words: "jkb-implementer in session 'fleet coordinator'", or the session alone. */
export function workerWords(w: Worker): string {
  const who = w.agent_type ?? w.role ?? (w.agent_id === null ? "the session itself" : "a helper agent");
  return w.agent_id === null && w.agent_type === null && w.role === null ? `session '${w.session_name}'` : `${who} in session '${w.session_name}'`;
}

/** A clock time, as a hover says "since 14:02". */
export function clockWords(ms: number): string {
  const d = new Date(ms);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

/** The facts a state's hover sentence names (`EXPLAIN.work.*` builds the sentence). */
export type WorkFacts =
  | { readonly state: "active"; readonly who: string; readonly since: string | null; readonly inCall: boolean; readonly more: number }
  | { readonly state: "claimed"; readonly holder: string; readonly idle: string | null; readonly ended: boolean; readonly sentTo: string | null; readonly sentAgo: string | null }
  | { readonly state: "waiting" };

/** The facts of `work` at `now`, for its hover. */
export function workFacts(work: WorkState, now: number): WorkFacts {
  switch (work.state) {
    case "active": {
      const first = work.who[0];
      return {
        state: "active",
        who: first === undefined ? "someone" : workerWords(first),
        since: first?.since_ms == null ? null : clockWords(first.since_ms),
        inCall: work.who.some((w) => w.in_tool_call),
        more: Math.max(0, work.who.length - 1),
      };
    }
    case "claimed":
      return {
        state: "claimed",
        holder: work.holder.session_name === null ? work.holder.claimant : `session '${work.holder.session_name}'`,
        idle: work.idle_since_ms === null ? null : agoWords(now - work.idle_since_ms),
        ended: work.holder_ended,
        sentTo: work.sent === null ? null : work.sent.session,
        sentAgo: work.sent === null ? null : agoWords(now - work.sent.at_ms),
      };
    case "waiting":
      return { state: "waiting" };
  }
}
