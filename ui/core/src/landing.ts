//! The landing order of a staging branch's ready work, and why each entry waits (the Work tab design,
//! "Landing order: numbered inside the slated-to-land list, with the reason each waits"). Pure.
//
// The order is the scheduler's when it gives one (its queue positions, one source); until then, the
// order a landing would be taken in: by when each group reached landable, oldest first — the land
// runner's own oldest-first take of pending landings. The reasons are what jkb records, never a
// timeout: a landing running or queued, the repository's one landing slot held by another branch, an
// unsettled dependency, a land decision only the operator can make, a last review round that is not
// clean. The Work tab reads this until the scheduler's view says why each waits itself.

import type { Hold } from "./sessionSummary.js";

/** What of a hold the landing order reads. */
export type LandingHold = Pick<Hold, "uid" | "title" | "phase" | "status" | "waits_on" | "review_rounds"> &
  Partial<Pick<Hold, "phase_since_ms" | "lag">>;

/** A group of tasks that lands as one: its key, the branch its work is on, and its tasks. */
export interface LandingGroup<H extends LandingHold = LandingHold> {
  readonly key: string;
  readonly branch: string | null;
  readonly holds: readonly H[];
}

/** A landing row of the repository, pending or running (`exec_land_one_per_repo` keeps one at most). */
export interface LandRow {
  /** The work branch it lands. */
  readonly branch: string;
  /** The staging branch it lands onto. */
  readonly onto: string;
  readonly state: "pending" | "running";
  /** When it started running, else when it was filed (Unix ms). */
  readonly since_ms: number;
}

/** Why a ready group waits, the first that applies. */
export type LandingReason =
  | { readonly kind: "landing_now"; readonly state: "pending" | "running"; readonly since_ms: number }
  | { readonly kind: "slot_held"; readonly by_branch: string; readonly since_ms: number }
  | { readonly kind: "waits_on"; readonly task: { readonly uid: string; readonly title: string } }
  | { readonly kind: "you" }
  | { readonly kind: "review_not_clean"; readonly task: { readonly uid: string; readonly title: string }; readonly round: number }
  | { readonly kind: "next" };

/** A numbered entry of the ready-to-land list. */
export interface Landable<G> {
  /** From 1. */
  readonly position: number;
  readonly group: G;
  readonly reason: LandingReason;
}

/** What a reason is judged against, beside the group. */
export interface LandingContext<H extends LandingHold = LandingHold> {
  /** The repository's landing rows, pending or running. */
  readonly landRows: readonly LandRow[];
  /** Whether a task's land step is a decision only the operator can make (`waitingOnYou`). */
  readonly waitsOnYou: (hold: H) => boolean;
}

const settled = (h: Pick<Hold, "phase" | "status">): boolean =>
  h.phase === "landed" || h.phase === "cancelled" || h.status === "done" || h.status === "cancelled";

/**
 * When a group reached landable: the newest step start of its landable tasks, else of its open ones
 * (a lagged task's step start is its status move, as Rust gives it). `null` when none is recorded.
 */
export function reachedLandable(g: LandingGroup): number | null {
  const open = g.holds.filter((h) => !settled(h));
  const landable = open.filter((h) => h.phase === "landable");
  let at: number | null = null;
  for (const h of landable.length > 0 ? landable : open) {
    const since = h.phase_since_ms ?? null;
    if (since !== null && (at === null || since > at)) at = since;
  }
  return at;
}

/**
 * Why `g` waits to land, the first that applies: its landing is queued or running; another branch's
 * landing holds the repository's one slot; a task of it waits on an unsettled dependency outside the
 * group; its land step is a decision only the operator can make; a task of it has had a review round
 * and is not yet landable (its last round was not clean); else it is next.
 */
export function landingReason<H extends LandingHold>(g: LandingGroup<H>, ctx: LandingContext<H>): LandingReason {
  const mine = g.branch === null ? undefined : ctx.landRows.find((r) => r.branch === g.branch);
  if (mine !== undefined) return { kind: "landing_now", state: mine.state, since_ms: mine.since_ms };
  const other = ctx.landRows[0];
  if (other !== undefined) return { kind: "slot_held", by_branch: other.branch, since_ms: other.since_ms };
  const open = g.holds.filter((h) => !settled(h));
  const members = new Set(g.holds.map((h) => h.uid));
  for (const h of open) {
    const dep = h.waits_on.find((t) => !members.has(t.uid));
    if (dep !== undefined) return { kind: "waits_on", task: dep };
  }
  if (open.some((h) => h.phase === "landable" && ctx.waitsOnYou(h))) return { kind: "you" };
  const dirty = open.find((h) => h.phase !== "landable" && h.lag == null && h.review_rounds > 0);
  if (dirty !== undefined) return { kind: "review_not_clean", task: { uid: dirty.uid, title: dirty.title }, round: dirty.review_rounds };
  return { kind: "next" };
}

/**
 * The ready groups numbered in landing order, each with its reason. `scheduled` (the scheduler's
 * queue positions, by group key), when given, decides the order of the groups it names, which come
 * first; the rest follow by when they reached landable, oldest first, a group with no recorded time
 * last, ties as given.
 */
export function landingOrder<G, H extends LandingHold = LandingHold>(
  groups: readonly G[],
  view: (g: G) => LandingGroup<H>,
  ctx: LandingContext<H>,
  scheduled?: ReadonlyMap<string, number>,
): readonly Landable<G>[] {
  const keyed = groups.map((group, i) => {
    const v = view(group);
    return { group, v, i, at: reachedLandable(v), queued: scheduled?.get(v.key) };
  });
  keyed.sort((a, b) => {
    if (a.queued !== undefined || b.queued !== undefined) {
      if (a.queued === undefined) return 1;
      if (b.queued === undefined) return -1;
      if (a.queued !== b.queued) return a.queued - b.queued;
    }
    if (a.at !== b.at) {
      if (a.at === null) return 1;
      if (b.at === null) return -1;
      return a.at - b.at;
    }
    return a.i - b.i;
  });
  return keyed.map((k, n) => ({ position: n + 1, group: k.group, reason: landingReason(k.v, ctx) }));
}
