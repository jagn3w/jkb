//! The Queue tab's view logic, pure: what moved and by how much, a pending proposal as diff rows,
//! what made the queue stale in words, a plan's steps as a progress bar, and what Execute starts.
//
// Nothing here orders anything: the order, the merge of a proposal with the pins, and what moved
// are jkb's (`crates/jkb-core/src/queue.rs`), read from `queue.show`. This only draws them.

import type { QueueEntry, QueueFacts, QueueView, StaleReason, StaleWhy } from "@jkb/core";

import type { PhaseBar } from "../sessions/work";

/** Where an entry moved since the last accept or move: up or down by some places, or new. */
export interface MovedMark {
  readonly dir: "up" | "down" | "new";
  readonly by: number;
  /** As drawn: `↑2`, `↓1`, `new`. */
  readonly text: string;
}

/** What moved, for one entry; `undefined` when it stayed where it was. */
export function movedMark(e: Pick<QueueEntry, "unranked" | "moved_from" | "position">): MovedMark | undefined {
  if (e.unranked) return { dir: "new", by: 0, text: "new" };
  if (e.moved_from === null || e.moved_from === e.position) return undefined;
  return e.moved_from > e.position
    ? { dir: "up", by: e.moved_from - e.position, text: `↑${e.moved_from - e.position}` }
    : { dir: "down", by: e.position - e.moved_from, text: `↓${e.position - e.moved_from}` };
}

/** One row of a pending proposal's diff, positions from 1. */
export interface DiffRow {
  readonly uid: string;
  readonly title: string;
  readonly reason: string;
  readonly now: number;
  readonly to: number;
  readonly change: "up" | "down" | "same";
  readonly by: number;
  readonly pinned: boolean;
  /** The proposal names it (else it keeps its reason and follows the named ones). */
  readonly proposed: boolean;
}

/** The pending proposal as rows in the proposed order; empty with none. */
export function diffRows(view: Pick<QueueView, "proposal">): readonly DiffRow[] {
  if (view.proposal === null) return [];
  return view.proposal.entries.map((r) => {
    const delta = r.position_now - r.position_proposed;
    return {
      uid: r.uid,
      title: r.title,
      reason: r.reason,
      now: r.position_now + 1,
      to: r.position_proposed + 1,
      change: delta > 0 ? "up" : delta < 0 ? "down" : "same",
      by: Math.abs(delta),
      pinned: r.pinned,
      proposed: r.proposed,
    };
  });
}

/** How many entries are stale for one reason, with their titles (for the reason's disclosure). */
export interface StaleCount {
  readonly why: StaleWhy;
  /** As the line says it: "3 new", "140 changed". */
  readonly words: string;
  readonly titles: readonly string[];
}

const WHY_WORD: Record<StaleWhy, string> = {
  added: "new",
  changed: "changed",
  gone: "finished",
  reordered: "reordered",
};

/**
 * What made the queue stale, as counts by why in a fixed order (new, changed, finished, reordered),
 * each with the titles its disclosure lists: the "Out of date" line says how many, never every title.
 */
export function staleCounts(reasons: readonly StaleReason[]): readonly StaleCount[] {
  const order: StaleWhy[] = ["added", "changed", "gone", "reordered"];
  return order
    .map((why) => {
      const titles = reasons.filter((r) => r.why === why).map((r) => r.title);
      return { why, words: `${titles.length} ${WHY_WORD[why]}`, titles };
    })
    .filter((c) => c.titles.length > 0);
}

/** How many entries no ranking has given a reason: the queue's one "not ranked yet" note counts them. */
export function unrankedCount(view: Pick<QueueView, "entries">): number {
  return view.entries.filter((e) => e.here && e.reason === "").length;
}

/** Every repository picker value meaning "every repository's queue". */
export const EVERY = "*";

/**
 * The repository the picker opens on: the one last picked in this window (Every repository
 * included, when that was the pick), else the repository of the most recently active session, else
 * the first repository with entries. "Every repository" is never the default otherwise: an unranked
 * queue of every repository is led by whatever is oldest (operator, 2026-12-20).
 */
export function defaultRepository(input: {
  readonly lastPicked: string | undefined;
  readonly sessionRepo: string | undefined;
  readonly repos: readonly string[];
}): string {
  const { lastPicked, sessionRepo, repos } = input;
  if (lastPicked !== undefined && (lastPicked === EVERY || repos.includes(lastPicked))) return lastPicked;
  if (sessionRepo !== undefined && repos.includes(sessionRepo)) return sessionRepo;
  return repos[0] ?? EVERY;
}

/** A milestone's sprints as the shared progress bar (`PhaseBarView`): done sprints filled. None for
 *  a task, and none for a milestone of one sprint, where a one-segment bar says only "0 of 1": its
 *  progress is read in tasks instead (`queueProgress`). */
export function stepsBar(e: Pick<QueueEntry, "kind" | "facts">): PhaseBar | undefined {
  if (e.kind !== "plan" || e.facts === null || e.facts.steps_total < 2) return undefined;
  return {
    steps: Array.from({ length: e.facts.steps_total }, (_, i) => `sprint ${i + 1}`),
    done: e.facts.steps_done,
    current: null,
  };
}

/** What Execute starts: the plan's Play or the task's, on its design; nothing for a stub. */
export type ExecuteAsk =
  | { readonly kind: "plan"; readonly design: string; readonly plan: string; readonly repo: string }
  | { readonly kind: "task"; readonly design: string; readonly uid: string; readonly repo: string };

export function executeAsk(e: Pick<QueueEntry, "kind" | "uid" | "design" | "repo" | "here">): ExecuteAsk | undefined {
  if (!e.here || e.design === null) return undefined;
  return e.kind === "plan"
    ? { kind: "plan", design: e.design, plan: e.uid, repo: e.repo }
    : { kind: "task", design: e.design, uid: e.uid, repo: e.repo };
}

/** Where a move up or down puts an entry (from 0), or `undefined` at either end. */
export function nudged(view: Pick<QueueView, "entries">, uid: string, delta: -1 | 1): number | undefined {
  const at = view.entries.findIndex((e) => e.uid === uid);
  if (at < 0) return undefined;
  const to = at + delta;
  return to < 0 || to >= view.entries.length ? undefined : to;
}

/** The facts a row shows in short: what it unblocks, its must-fixes, and its age in days. */
export function factsShort(facts: QueueFacts, nowMs: number): string {
  const parts: string[] = [];
  if (facts.unblocks > 0) parts.push(`unblocks ${facts.unblocks}`);
  if (facts.must_fix > 0) parts.push(`${facts.must_fix} must-fix`);
  const days = ageDays(facts.created_at, nowMs);
  if (days !== undefined) parts.push(days === 0 ? "today" : `${days}d old`);
  return parts.join(" · ");
}

/** Whole days since `iso`, or `undefined` when it does not read as a time. */
export function ageDays(iso: string, nowMs: number): number | undefined {
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return undefined;
  return Math.max(0, Math.floor((nowMs - t) / 86_400_000));
}

/** When an entry was created, in words: `on 2026-12-01`, or `at an unknown time`. */
export function createdWords(iso: string): string {
  return /^\d{4}-\d{2}-\d{2}/.test(iso) ? `on ${iso.slice(0, 10)}` : "at an unknown time";
}

/** The picker's label for a queue. */
export function queueLabel(view: Pick<QueueView, "repo" | "global">): string {
  return view.global || view.repo === null ? "Every repository" : view.repo;
}
