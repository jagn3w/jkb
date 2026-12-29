//! The work queue, as the `queue.*` ops answer it: each repo's plans and Open work tasks in the
//! order to work them, and the global queue that interleaves the repos.
//
// The Rust side is the source of truth: `crates/jkb-core/src/queue.rs` (`QueueView`, `Queues`), over
// which `crates/jkb-api/src/queue.rs` adds nothing. What is rankable, the facts, staleness, the merge
// of a proposal with the pins and what moved are all computed there; this module only decodes them
// and names the requests. Claude proposes (`queue.propose`); the operator accepts, rejects, pins,
// unpins and moves.

import type { OpResponse, Outcome } from "./daemon.js";
import { failed } from "./daemon.js";
import { milestoneProgress } from "./plan.js";
import { decodePlanWork, decodeWorkState, type PlanWork, type WorkState } from "./work.js";

/** `jkb_core::queue::EntryKind`. */
export type EntryKind = "plan" | "task";

/** `jkb_core::queue::Facts`: derived from the graph on every read; inputs, never an order. */
export interface QueueFacts {
  readonly steps_total: number;
  readonly steps_done: number;
  readonly open: number;
  readonly in_progress: number;
  readonly needs_review: number;
  readonly must_fix: number;
  readonly unblocks: number;
  readonly unblocks_entries: readonly string[];
  readonly best_priority: number | null;
  readonly created_at: string;
  readonly changed_since_staged: boolean;
  /** Its done or cancelled tasks under the plan's steps (0 for a task entry): what the "show
   *  finished" control counts. Decoded as 0 from a daemon older than the field. */
  readonly finished?: number;
  /** The tasks filed directly under the plan's sprints (0 for a task entry), and of those the ones
   *  done or cancelled: a one-sprint milestone's progress. Absent from a daemon older than the
   *  fields, which is not the same as none. */
  readonly tasks_total?: number;
  readonly tasks_done?: number;
}

/** A milestone entry's progress words, from jkb's facts (`milestoneProgress`). From a daemon too
 *  old to count its tasks, the sprint count alone: "n of m sprints done". */
export function queueProgress(f: QueueFacts): string {
  if (f.tasks_total === undefined) return `${f.steps_done} of ${f.steps_total} sprints done`;
  return milestoneProgress(f.steps_total, f.steps_done, f.tasks_total, f.tasks_done ?? 0);
}

/** `jkb_core::queue::ViewEntry`. */
export interface QueueEntry {
  readonly uid: string;
  readonly kind: EntryKind;
  readonly title: string;
  readonly design: string | null;
  readonly repo: string;
  readonly remote: string | null;
  readonly position: number;
  readonly pinned: boolean;
  readonly unranked: boolean;
  /** `false`: a stub, its item not on this machine, shown from what was recorded. */
  readonly here: boolean;
  readonly reason: string;
  readonly moved_from: number | null;
  readonly state: string;
  readonly facts: QueueFacts | null;
  /** A task entry's work state; `null` for a plan, a stub, or from an older daemon. */
  readonly work: WorkState | null;
  /** A plan entry's tasks by work state; `null` for a task, a stub, or from an older daemon. */
  readonly plan_work: PlanWork | null;
}

/** `jkb_core::queue::StaleWhy`. */
export type StaleWhy = "added" | "gone" | "changed" | "reordered";

/** `jkb_core::queue::StaleReason`. */
export interface StaleReason {
  readonly uid: string;
  readonly title: string;
  readonly why: StaleWhy;
}

/** `jkb_core::queue::ProposalRow`. */
export interface ProposalRow {
  readonly uid: string;
  readonly title: string;
  readonly reason: string;
  readonly proposed: boolean;
  readonly pinned: boolean;
  readonly position_now: number;
  readonly position_proposed: number;
}

/** `jkb_core::queue::ProposalView`. */
export interface QueueProposal {
  readonly seq: number;
  readonly at: string;
  readonly by: string;
  readonly against: number;
  readonly entries: readonly ProposalRow[];
}

/** `jkb_core::queue::QueueView`. */
export interface QueueView {
  /** The repo; `null` for the global queue. */
  readonly repo: string | null;
  readonly global: boolean;
  readonly remote: string | null;
  /** The version a pin, move or proposal names. */
  readonly seq: number;
  readonly stale: boolean;
  readonly stale_because: readonly StaleReason[];
  readonly entries: readonly QueueEntry[];
  readonly proposal: QueueProposal | null;
  readonly accepted_at: string | null;
}

/** `jkb_core::queue::Queues`: `queue.show` naming no queue. */
export interface Queues {
  readonly global: QueueView;
  readonly queues: readonly QueueView[];
}

/** Which queue: a repo's, or the global one. */
export type QueueScope = { readonly repo: string } | { readonly global: true };

const scopeFields = (scope: QueueScope) => ("repo" in scope ? { repo: scope.repo } : { global: true });

/** The requests, as `jkb_api::Request` serializes them. */
export const queueOps = {
  /** Every queue: the global one and each repo's. */
  all: () => ({ op: "queue.show" }),
  show: (scope: QueueScope) => ({ op: "queue.show", ...scopeFields(scope) }),
  /** The ranking prompt, built by jkb: the app passes it to Claude unchanged. */
  prompt: (scope: QueueScope) => ({ op: "queue.prompt", ...scopeFields(scope) }),
  accept: (scope: QueueScope, proposal: number) => ({ op: "queue.accept", ...scopeFields(scope), proposal }),
  reject: (scope: QueueScope, proposal: number) => ({ op: "queue.reject", ...scopeFields(scope), proposal }),
  pin: (scope: QueueScope, uid: string, expected: number) => ({ op: "queue.pin", ...scopeFields(scope), uid, expected }),
  unpin: (scope: QueueScope, uid: string, expected: number) => ({ op: "queue.unpin", ...scopeFields(scope), uid, expected }),
  /** Move to `to` (from 0) and pin there: a bump. */
  move: (scope: QueueScope, uid: string, to: number, expected: number) => ({
    op: "queue.move",
    ...scopeFields(scope),
    uid,
    to,
    expected,
  }),
} as const;

/** The scope a view is of. */
export function scopeOf(view: QueueView): QueueScope {
  return view.global || view.repo === null ? { global: true } : { repo: view.repo };
}

function isObject(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

const isCount = (v: unknown): v is number => typeof v === "number" && Number.isInteger(v) && v >= 0;
const isStr = (v: unknown): v is string => typeof v === "string";
const isOptStr = (v: unknown): boolean => v === null || v === undefined || typeof v === "string";
const isOptCount = (v: unknown): boolean => v === null || v === undefined || isCount(v);

function decodeFacts(v: unknown): QueueFacts | null | undefined {
  if (v === null || v === undefined) return null;
  if (
    !isObject(v) ||
    !["steps_total", "steps_done", "open", "in_progress", "needs_review", "must_fix", "unblocks"].every((k) => isCount(v[k])) ||
    !Array.isArray(v["unblocks_entries"]) ||
    !v["unblocks_entries"].every(isStr) ||
    !(v["best_priority"] === null || v["best_priority"] === undefined || typeof v["best_priority"] === "number") ||
    !isStr(v["created_at"]) ||
    typeof v["changed_since_staged"] !== "boolean" ||
    !(v["finished"] === undefined || isCount(v["finished"])) ||
    !(v["tasks_total"] === undefined || isCount(v["tasks_total"])) ||
    !(v["tasks_done"] === undefined || isCount(v["tasks_done"]))
  ) {
    return undefined;
  }
  return {
    steps_total: v["steps_total"] as number,
    steps_done: v["steps_done"] as number,
    open: v["open"] as number,
    in_progress: v["in_progress"] as number,
    needs_review: v["needs_review"] as number,
    must_fix: v["must_fix"] as number,
    unblocks: v["unblocks"] as number,
    unblocks_entries: v["unblocks_entries"] as string[],
    best_priority: (v["best_priority"] as number | null | undefined) ?? null,
    created_at: v["created_at"],
    changed_since_staged: v["changed_since_staged"],
    finished: (v["finished"] as number | undefined) ?? 0,
    // Kept absent from an older daemon, never read as 0: a 0 would say "no tasks yet".
    ...(v["tasks_total"] === undefined ? {} : { tasks_total: v["tasks_total"] as number }),
    ...(v["tasks_done"] === undefined ? {} : { tasks_done: v["tasks_done"] as number }),
  };
}

function decodeEntry(v: unknown): QueueEntry | undefined {
  if (
    !isObject(v) ||
    !isStr(v["uid"]) ||
    (v["kind"] !== "plan" && v["kind"] !== "task") ||
    !isStr(v["title"]) ||
    !isOptStr(v["design"]) ||
    !isStr(v["repo"]) ||
    !isOptStr(v["remote"]) ||
    !isCount(v["position"]) ||
    typeof v["pinned"] !== "boolean" ||
    typeof v["unranked"] !== "boolean" ||
    typeof v["here"] !== "boolean" ||
    !isStr(v["reason"]) ||
    !isOptCount(v["moved_from"]) ||
    !isStr(v["state"])
  ) {
    return undefined;
  }
  const facts = decodeFacts(v["facts"]);
  if (facts === undefined) return undefined;
  const work = decodeWorkState(v["work"]);
  const plan_work = decodePlanWork(v["plan_work"]);
  if (work === undefined || plan_work === undefined) return undefined;
  return {
    work,
    plan_work,
    uid: v["uid"],
    kind: v["kind"],
    title: v["title"],
    design: (v["design"] as string | null | undefined) ?? null,
    repo: v["repo"],
    remote: (v["remote"] as string | null | undefined) ?? null,
    position: v["position"],
    pinned: v["pinned"],
    unranked: v["unranked"],
    here: v["here"],
    reason: v["reason"],
    moved_from: (v["moved_from"] as number | null | undefined) ?? null,
    state: v["state"],
    facts,
  };
}

const STALE_WHY: readonly StaleWhy[] = ["added", "gone", "changed", "reordered"];

function decodeProposal(v: unknown): QueueProposal | null | undefined {
  if (v === null || v === undefined) return null;
  if (
    !isObject(v) ||
    !isCount(v["seq"]) ||
    !isStr(v["at"]) ||
    !isStr(v["by"]) ||
    !isCount(v["against"]) ||
    !Array.isArray(v["entries"]) ||
    !v["entries"].every(
      (r) =>
        isObject(r) &&
        isStr(r["uid"]) &&
        isStr(r["title"]) &&
        isStr(r["reason"]) &&
        typeof r["proposed"] === "boolean" &&
        typeof r["pinned"] === "boolean" &&
        isCount(r["position_now"]) &&
        isCount(r["position_proposed"]),
    )
  ) {
    return undefined;
  }
  return {
    seq: v["seq"],
    at: v["at"],
    by: v["by"],
    against: v["against"],
    entries: (v["entries"] as Record<string, unknown>[]).map((r) => ({
      uid: r["uid"] as string,
      title: r["title"] as string,
      reason: r["reason"] as string,
      proposed: r["proposed"] as boolean,
      pinned: r["pinned"] as boolean,
      position_now: r["position_now"] as number,
      position_proposed: r["position_proposed"] as number,
    })),
  };
}

/** One queue view, checked; `undefined` when malformed. */
export function decodeQueueValue(v: unknown): QueueView | undefined {
  if (
    !isObject(v) ||
    !isOptStr(v["repo"]) ||
    !isCount(v["seq"]) ||
    typeof v["stale"] !== "boolean" ||
    !Array.isArray(v["stale_because"]) ||
    !v["stale_because"].every((r) => isObject(r) && isStr(r["uid"]) && isStr(r["title"]) && STALE_WHY.includes(r["why"] as StaleWhy)) ||
    !Array.isArray(v["entries"]) ||
    !isOptStr(v["accepted_at"]) ||
    !isOptStr(v["remote"])
  ) {
    return undefined;
  }
  const entries = v["entries"].map(decodeEntry);
  if (entries.some((e) => e === undefined)) return undefined;
  const proposal = decodeProposal(v["proposal"]);
  if (proposal === undefined) return undefined;
  return {
    repo: (v["repo"] as string | null | undefined) ?? null,
    global: v["global"] === true,
    remote: (v["remote"] as string | null | undefined) ?? null,
    seq: v["seq"],
    stale: v["stale"],
    stale_because: v["stale_because"] as StaleReason[],
    entries: entries as QueueEntry[],
    proposal,
    accepted_at: (v["accepted_at"] as string | null | undefined) ?? null,
  };
}

/** `queue.show` naming one queue, and every `queue.*` write: the queue as it reads now. */
export function decodeQueueView(o: Outcome<OpResponse>): Outcome<QueueView> {
  if (!o.ok) return o;
  const view = o.value.result === "queue" ? decodeQueueValue(o.value["queue"]) : undefined;
  return view === undefined ? failed("internal", "jkb serve did not answer with a well-formed `queue`") : { ok: true, value: view };
}

/** `queue.show` naming no queue: the global queue and each repo's. */
export function decodeQueues(o: Outcome<OpResponse>): Outcome<Queues> {
  if (!o.ok) return o;
  const v = o.value;
  if (v.result !== "queues" || !Array.isArray(v["queues"])) {
    return failed("internal", "jkb serve did not answer with well-formed `queues`");
  }
  const global = decodeQueueValue(v["global"]);
  const queues = (v["queues"] as unknown[]).map(decodeQueueValue);
  if (global === undefined || queues.some((q) => q === undefined)) {
    return failed("internal", "jkb serve did not answer with well-formed `queues`");
  }
  return { ok: true, value: { global, queues: queues as QueueView[] } };
}

/** `queue.prompt`: the ranking prompt's text. */
export function decodeQueuePrompt(o: Outcome<OpResponse>): Outcome<string> {
  if (!o.ok) return o;
  const prompt = o.value.result === "queue_prompt" ? o.value["prompt"] : undefined;
  return typeof prompt === "string" ? { ok: true, value: prompt } : failed("internal", "jkb serve did not answer with a well-formed `queue_prompt`");
}

/** What a `queue.*` write's answer does to the queues on screen ([`applyWrite`]). */
export type WriteAnswer =
  /** The write landed: the queues with the answered view in its place, no re-read. */
  | { readonly kind: "applied"; readonly queues: Queues }
  /** The queue changed since it was read: read every queue again. */
  | { readonly kind: "reread" }
  /** Refused for another reason: say why, keep what is shown. */
  | { readonly kind: "refused"; readonly message: string };

/**
 * A write's answer applied to the queues on screen. Every `queue.*` write (accept, reject, pin,
 * unpin, move) answers the queue as it reads after the write, so the answer replaces that one view
 * and nothing is read again; only a `stale` refusal asks for a re-read. A write to one repo's queue
 * can reorder the global queue too, which is read again the next time the tab is shown or refreshed.
 */
export function applyWrite(queues: Queues | undefined, answer: Outcome<QueueView>): WriteAnswer {
  if (!answer.ok) return answer.error.code === "stale" ? { kind: "reread" } : { kind: "refused", message: answer.error.message };
  if (queues === undefined) return { kind: "reread" };
  const view = answer.value;
  if (view.global || view.repo === null) return { kind: "applied", queues: { ...queues, global: view } };
  const known = queues.queues.some((q) => q.repo === view.repo);
  return {
    kind: "applied",
    queues: { ...queues, queues: known ? queues.queues.map((q) => (q.repo === view.repo ? view : q)) : [...queues.queues, view] },
  };
}
