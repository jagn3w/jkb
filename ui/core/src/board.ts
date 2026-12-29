//! The work board, as `task.board` answers it: a repo's tasks (or every repo's) by workflow phase,
//! each with what it waits on and the moves the caller could make; and `workflow.fire`, the one way
//! a card moves.
//
// The Rust side is the source of truth: `crates/jkb-core/src/board.rs` (`Board`, `Card`, the
// filters, the facets and the order) and `crates/jkb-core/src/workflow/mod.rs` (`MoveOption`,
// `moves`). This module only decodes them and names the requests. The board sends nothing but
// `task.board` and `workflow.fire`, and every fire names the phase the card was read in (`from`), so
// a card read stale never fires from a phase the operator did not see.

import type { OpResponse, Outcome } from "./daemon.js";
import { failed } from "./daemon.js";
import type { OperatorKind } from "./plan.js";
import { decodeHold, type Hold } from "./sessionSummary.js";
import { decodeWorkers, decodeWorkState, type Worker, type WorkState, type WorkStateName } from "./work.js";

/**
 * `jkb_core::board::Lane`: the lane a card is in when the board is grouped by plan step — one step
 * of a real plan, the Open work inbox (started tasks), or No plan. jkb decides it; never derived here.
 */
export type BoardLane = { readonly kind: "step"; readonly plan: string; readonly step: string } | { readonly kind: "open_work" } | { readonly kind: "no_plan" };

/** Whether two lanes are the same lane. */
export function sameLane(a: BoardLane, b: BoardLane): boolean {
  return a.kind === b.kind && (a.kind !== "step" || (b.kind === "step" && a.plan === b.plan && a.step === b.step));
}

/** A lane's key, for a map or a React key. */
export function laneKey(l: BoardLane): string {
  return l.kind === "step" ? `step:${l.plan}:${l.step}` : l.kind;
}

function lane(v: unknown): BoardLane | undefined {
  if (!isObject(v)) return undefined;
  if (v["kind"] === "open_work" || v["kind"] === "no_plan") return { kind: v["kind"] };
  if (v["kind"] === "step" && isStr(v["plan"]) && isStr(v["step"])) return { kind: "step", plan: v["plan"], step: v["step"] };
  return undefined;
}

/** `jkb_core::board::PlanOutline`: one plan with every step, an empty one too. */
export interface PlanOutline {
  readonly uid: string;
  readonly title: string;
  readonly design: string;
  readonly steps: readonly StepRef[];
  /** The live sessions launched on it (`jkb_core::work_state::launched_live`). Empty when none. */
  readonly sessions: readonly Worker[];
}

/** `jkb_core::workflow::MoveOption`: one event from the card's phase, with the caller's verdict. */
export interface MoveOption {
  readonly event: string;
  readonly to: string;
  readonly needs_reason: boolean;
  readonly allowed: boolean;
  /** Why not, when refused: the strategy's denial, naming the roles that may. */
  readonly refusal: string | null;
}

/** A task the card sits under: its uid and title. */
export interface Ref {
  readonly uid: string;
  readonly title: string;
}

/** `jkb_core::board::StepRef`. */
export interface StepRef {
  readonly uid: string;
  readonly text: string;
  /** Its place among its plan's steps, from 1. */
  readonly number: number;
  /** jkb's word that it is finished: it holds a task and every one is done or cancelled. An empty
   *  step is not finished. Decoded as false from a daemon older than the field. */
  readonly finished?: boolean;
}

/** `jkb_core::board::QueuePlace`: the card's queue entry's positions, from 0. */
export interface QueuePlace {
  readonly repo_position: number;
  readonly global_position: number;
}

/** `jkb_core::board::Card`. */
export interface Card {
  /** The session summary's shape: `claimed` means some principal holds the claim. */
  readonly hold: Hold;
  /** Its phase, `landed`/`cancelled` for a settled task, or `unreadable`. */
  readonly column: string;
  readonly priority: number | null;
  readonly claimed_by: string | null;
  readonly repo: string | null;
  readonly design: Ref | null;
  readonly plan: Ref | null;
  readonly step: StepRef | null;
  /** Who acts next; empty when its strategy cannot be read. */
  readonly next_role: string;
  readonly moves: readonly MoveOption[];
  readonly queue: QueuePlace | null;
  /** Its lane when grouped by plan step; `no_plan` from an older daemon. */
  readonly lane: BoardLane;
  /** Where it stands now; `null` for a settled card, or from an older daemon. */
  readonly work: WorkState | null;
}

/** `jkb_core::board::Facets`: what the pickers offer, counted before the other filters. */
export interface Facets {
  readonly plans: readonly { readonly uid: string; readonly title: string; readonly count: number }[];
  readonly no_plan: number;
  readonly steps: readonly { readonly uid: string; readonly text: string; readonly plan: string; readonly count: number }[];
  readonly strategies: readonly { readonly name: string; readonly count: number }[];
  readonly claimed: number;
  readonly unclaimed: number;
  /** How many cards each lane holds: what a folded lane shows. Empty from an older daemon. */
  readonly lanes: readonly { readonly lane: BoardLane; readonly count: number }[];
}

/** `jkb_core::board::Board`. */
export interface Board {
  readonly repo: string | null;
  /** The unsettled phases, in order. */
  readonly columns: readonly string[];
  /** In board order: never re-sorted by a client. */
  readonly cards: readonly Card[];
  readonly unreadable: readonly Card[];
  readonly settled_counts: { readonly landed: number; readonly cancelled: number };
  readonly total: number;
  readonly truncated: number;
  readonly facets: Facets;
  /** Why the work queue could not be read: every card is then unranked, by priority then age. */
  readonly queue_unreadable: string | null;
  /** Every plan in scope with all its steps, in queue order. Empty from an older daemon. */
  readonly plans: readonly PlanOutline[];
  /** How many unsettled cards were skipped before these. */
  readonly offset: number;
  /** How many finished plans (every step finished) `plans` leaves out; 0 when the settled work was
   *  asked for. Decoded as 0 from a daemon older than the field. */
  readonly finished_plans?: number;
}

/** Which cards by claim. */
export type ClaimedFilter = "any" | "claimed" | "unclaimed";

/** What the board shows: `task.board`'s fields. `plan: null` asks for the cards under no plan. */
export interface BoardFilter {
  readonly repo?: string;
  readonly plan?: string | null;
  readonly step?: string;
  readonly strategy?: string;
  readonly claimed?: ClaimedFilter;
  readonly settled?: boolean;
  /** One lane: what unfolding a lane reads. */
  readonly lane?: BoardLane;
  /** One work state. */
  readonly state?: WorkStateName;
  /** Skip this many unsettled cards: the next page. */
  readonly offset?: number;
}

/** The requests, as `jkb_api::Request` serializes them. */
export const boardOps = {
  /** The board under `f`. */
  board: (f: BoardFilter) => ({
    op: "task.board",
    ...(f.repo === undefined ? {} : { repo: f.repo }),
    ...(f.plan === undefined ? {} : f.plan === null ? { no_plan: true } : { plan: f.plan }),
    ...(f.step === undefined ? {} : { step: f.step }),
    ...(f.strategy === undefined ? {} : { strategy: f.strategy }),
    ...(f.claimed === undefined || f.claimed === "any" ? {} : { claimed: f.claimed }),
    ...(f.settled === true ? { settled: true } : {}),
    ...(f.lane === undefined ? {} : { lane: f.lane }),
    ...(f.state === undefined ? {} : { state: f.state }),
    ...(f.offset === undefined || f.offset === 0 ? {} : { offset: f.offset }),
  }),
  /**
   * Fire `event` on `uid`, only while it is still in `from` (the phase the card was read in); with
   * `designDigest`, an `approve_design` or `reject_design` only while the governing design is still
   * the text with that digest (`GoverningDesign.digest`, as `workflow.show` served it).
   */
  fire: (uid: string, event: string, from: string, reason?: string, designDigest?: string) => ({
    op: "workflow.fire",
    uid,
    event,
    from,
    ...(reason === undefined ? {} : { reason }),
    ...(designDigest === undefined ? {} : { design_digest: designDigest }),
  }),
  /** A task's workflow, with its governing design while it waits on the operator's approval. */
  show: (uid: string) => ({ op: "workflow.show", uid }),
} as const;

type Rec = Record<string, unknown>;
const isObject = (v: unknown): v is Rec => typeof v === "object" && v !== null && !Array.isArray(v);
const isStr = (v: unknown): v is string => typeof v === "string";
const isCount = (v: unknown): v is number => typeof v === "number" && Number.isInteger(v) && v >= 0;
const isOptStr = (v: unknown): v is string | null | undefined => v === null || v === undefined || isStr(v);

function list<T>(v: unknown, one: (x: unknown) => T | undefined): T[] | undefined {
  if (!Array.isArray(v)) return undefined;
  const out: T[] = [];
  for (const x of v) {
    const d = one(x);
    if (d === undefined) return undefined;
    out.push(d);
  }
  return out;
}

function ref(v: unknown): Ref | null | undefined {
  if (v === null || v === undefined) return null;
  return isObject(v) && isStr(v["uid"]) && isStr(v["title"]) ? { uid: v["uid"], title: v["title"] } : undefined;
}

function move(v: unknown): MoveOption | undefined {
  if (!isObject(v) || !isStr(v["event"]) || !isStr(v["to"]) || typeof v["needs_reason"] !== "boolean" || typeof v["allowed"] !== "boolean" || !isOptStr(v["refusal"])) {
    return undefined;
  }
  return { event: v["event"], to: v["to"], needs_reason: v["needs_reason"], allowed: v["allowed"], refusal: v["refusal"] ?? null };
}

function card(v: unknown): Card | undefined {
  if (!isObject(v) || !isStr(v["column"]) || !isOptStr(v["claimed_by"]) || !isOptStr(v["repo"]) || !isStr(v["next_role"])) return undefined;
  const hold = decodeHold(v["hold"]);
  const design = ref(v["design"]);
  const plan = ref(v["plan"]);
  const moves = list(v["moves"], move);
  const priority = v["priority"] ?? null;
  const s = v["step"];
  const step: StepRef | null | undefined = s === null || s === undefined ? null : stepRef(s);
  const q = v["queue"];
  const queue: QueuePlace | null | undefined =
    q === null || q === undefined
      ? null
      : isObject(q) && isCount(q["repo_position"]) && isCount(q["global_position"])
        ? { repo_position: q["repo_position"], global_position: q["global_position"] }
        : undefined;
  const cardLane = v["lane"] === undefined ? ({ kind: "no_plan" } as const) : lane(v["lane"]);
  const work = decodeWorkState(v["work"]);
  if (hold === undefined || design === undefined || plan === undefined || moves === undefined || step === undefined || queue === undefined) return undefined;
  if (cardLane === undefined || work === undefined) return undefined;
  if (!(priority === null || (typeof priority === "number" && Number.isInteger(priority)))) return undefined;
  return {
    hold,
    column: v["column"],
    priority,
    claimed_by: v["claimed_by"] ?? null,
    repo: v["repo"] ?? null,
    design,
    plan,
    step,
    next_role: v["next_role"],
    moves,
    queue,
    lane: cardLane,
    work,
  };
}

function stepRef(s: unknown): StepRef | undefined {
  if (!isObject(s) || !isStr(s["uid"]) || !isStr(s["text"]) || !isCount(s["number"])) return undefined;
  const finished = s["finished"] ?? false;
  return typeof finished === "boolean" ? { uid: s["uid"], text: s["text"], number: s["number"], finished } : undefined;
}

function outline(v: unknown): PlanOutline | undefined {
  if (!isObject(v) || !isStr(v["uid"]) || !isStr(v["title"]) || !isStr(v["design"])) return undefined;
  const steps = list(v["steps"], stepRef);
  const sessions = decodeWorkers(v["sessions"]);
  return steps === undefined || sessions === undefined ? undefined : { uid: v["uid"], title: v["title"], design: v["design"], steps, sessions };
}

function facets(v: unknown): Facets | undefined {
  if (!isObject(v) || !isCount(v["no_plan"]) || !isCount(v["claimed"]) || !isCount(v["unclaimed"])) return undefined;
  const plans = list(v["plans"], (p) => (isObject(p) && isStr(p["uid"]) && isStr(p["title"]) && isCount(p["count"]) ? { uid: p["uid"], title: p["title"], count: p["count"] } : undefined));
  const steps = list(v["steps"], (p) =>
    isObject(p) && isStr(p["uid"]) && isStr(p["text"]) && isStr(p["plan"]) && isCount(p["count"]) ? { uid: p["uid"], text: p["text"], plan: p["plan"], count: p["count"] } : undefined,
  );
  const strategies = list(v["strategies"], (p) => (isObject(p) && isStr(p["name"]) && isCount(p["count"]) ? { name: p["name"], count: p["count"] } : undefined));
  const lanes = v["lanes"] === undefined ? [] : list(v["lanes"], (p) => {
    if (!isObject(p) || !isCount(p["count"])) return undefined;
    const l = lane(p["lane"]);
    return l === undefined ? undefined : { lane: l, count: p["count"] };
  });
  if (plans === undefined || steps === undefined || strategies === undefined || lanes === undefined) return undefined;
  return { plans, no_plan: v["no_plan"], steps, strategies, claimed: v["claimed"], unclaimed: v["unclaimed"], lanes };
}

/** One board, checked; `undefined` when malformed. */
export function decodeBoardValue(v: unknown): Board | undefined {
  if (!isObject(v) || !isOptStr(v["repo"]) || !isCount(v["total"]) || !isCount(v["truncated"]) || !isOptStr(v["queue_unreadable"])) return undefined;
  const columns = list(v["columns"], (c) => (isStr(c) ? c : undefined));
  const cards = list(v["cards"], card);
  const unreadable = list(v["unreadable"], card);
  const f = facets(v["facets"]);
  const sc = v["settled_counts"];
  const plans = v["plans"] === undefined ? [] : list(v["plans"], outline);
  const offset = v["offset"] === undefined ? 0 : v["offset"];
  const finishedPlans = v["finished_plans"] === undefined ? 0 : v["finished_plans"];
  if (columns === undefined || cards === undefined || unreadable === undefined || f === undefined || plans === undefined || !isCount(offset) || !isCount(finishedPlans)) return undefined;
  if (!isObject(sc) || !isCount(sc["landed"]) || !isCount(sc["cancelled"])) return undefined;
  return {
    repo: v["repo"] ?? null,
    columns,
    cards,
    unreadable,
    settled_counts: { landed: sc["landed"], cancelled: sc["cancelled"] },
    total: v["total"],
    truncated: v["truncated"],
    facets: f,
    queue_unreadable: v["queue_unreadable"] ?? null,
    plans,
    offset,
    finished_plans: finishedPlans,
  };
}

/** `task.board`'s answer. */
export function decodeBoard(o: Outcome<OpResponse>): Outcome<Board> {
  if (!o.ok) return o;
  const board = o.value.result === "board" ? decodeBoardValue(o.value["board"]) : undefined;
  return board === undefined ? failed("internal", "jkb serve did not answer with a well-formed `board`") : { ok: true, value: board };
}

/** `jkb_api::rbac::WorkflowMove`: what a fire did. */
export interface WorkflowMove {
  readonly moved: boolean;
  readonly phase: string;
  readonly event: string | null;
  /** Why nothing moved: a guard, the role check, or a stale `from`. */
  readonly refusal: string | null;
  readonly revoked: number;
}

/** `workflow.fire`'s answer. */
export function decodeWorkflowMove(o: Outcome<OpResponse>): Outcome<WorkflowMove> {
  if (!o.ok) return o;
  const m = o.value.result === "workflow_moved" ? o.value["outcome"] : undefined;
  if (!isObject(m) || typeof m["moved"] !== "boolean" || !isStr(m["phase"]) || !isOptStr(m["event"]) || !isOptStr(m["refusal"]) || !isCount(m["revoked"])) {
    return failed("internal", "jkb serve did not answer with a well-formed `workflow_moved`");
  }
  return { ok: true, value: { moved: m["moved"], phase: m["phase"], event: m["event"] ?? null, refusal: m["refusal"] ?? null, revoked: m["revoked"] } };
}

/**
 * `jkb_core::workflow::approvals::Governing`: the design governing a task (its last Design section),
 * as `workflow.show` serves it at `design_review`. jkb reads the body; nothing here parses it.
 */
export interface GoverningDesign {
  readonly text: string;
  /** One line of it; empty when the section is only its heading. */
  readonly summary: string;
  /** Its "Operator decisions:" paragraph, the designer's own words: shown, never enforced. */
  readonly decisions_text: string | null;
  /** What an approval names, so a design edited since it was read is refused. */
  readonly digest: string;
  /** The Design sections it replaced, oldest first. Empty from an older daemon. */
  readonly earlier: readonly string[];
}

/** `GoverningDesign`, checked; `undefined` when malformed. */
export function decodeGoverningDesign(v: unknown): GoverningDesign | undefined {
  if (!isObject(v) || !isStr(v["text"]) || !isStr(v["summary"]) || !isOptStr(v["decisions_text"]) || !isStr(v["digest"])) return undefined;
  const earlier = v["earlier"] === undefined ? [] : list(v["earlier"], (e) => (isStr(e) ? e : undefined));
  if (earlier === undefined) return undefined;
  return { text: v["text"], summary: v["summary"], decisions_text: v["decisions_text"] ?? null, digest: v["digest"], earlier };
}

/** `jkb_api::rbac::WorkflowView`, the part the app reads: where a task stands, and what the caller may fire. */
export interface WorkflowShown {
  readonly uid: string;
  readonly phase: string;
  /** The events the caller may fire from here. */
  readonly may_fire: readonly string[];
  /** Why only the operator may decide its design; empty when its strategy decides alone. */
  readonly operator_only: readonly OperatorKind[];
  /** Its governing design, at `design_review`; `null` in any other phase, or with no Design section. */
  readonly design: GoverningDesign | null;
}

/** `workflow.show`'s answer. */
export function decodeWorkflowShown(o: Outcome<OpResponse>): Outcome<WorkflowShown> {
  if (!o.ok) return o;
  const w = o.value.result === "workflow" ? o.value["workflow"] : undefined;
  const bad = failed<WorkflowShown>("internal", "jkb serve did not answer with a well-formed `workflow`");
  if (!isObject(w) || !isStr(w["uid"]) || !isStr(w["phase"])) return bad;
  const mayFire = list(w["may_fire"], (e) => (isStr(e) ? e : undefined));
  const only = w["operator_only"] === undefined ? [] : list(w["operator_only"], (k) => (isObject(k) && isStr(k["kind"]) && isStr(k["describe"]) ? { kind: k["kind"], describe: k["describe"] } : undefined));
  const design = w["design"] === undefined || w["design"] === null ? null : decodeGoverningDesign(w["design"]);
  if (mayFire === undefined || only === undefined || design === undefined) return bad;
  return { ok: true, value: { uid: w["uid"], phase: w["phase"], may_fire: mayFire, operator_only: only, design } };
}
