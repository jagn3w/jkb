//! The Sessions workspace's header and *Agents & rules* view as `session.summary` answers them, minus
//! the window: the request, the decoder, and the name as one line.
//
// The Rust side is the source of truth: `crates/jkb-core/src/timeline/summary.rs` decides every rung
// of the name ladder, every hold's phase and strategy, and every agent's role, from the facts that
// enforce them; `crates/jkb-api/src/lib.rs` carries it (`Request::SessionSummary`,
// `Response::SessionSummaries`). Nothing here re-decides any of it: `sessionLabel` only spells the
// rung Rust chose, with a start time in the reader's own time zone, which only the client knows.
//
// The decoders follow the wire's version-skew rule: response fields are only ever added, so a field
// this app does not know is ignored. A name rung this app does not know is kept by its rung and
// shown as the session's directory.

import type { ApprovalRef } from "./approvals.js";
import { decodeApprovalRef } from "./approvals.js";
import type { OpResponse, Outcome } from "./daemon.js";
import { failed } from "./daemon.js";
import { ROLE_FROM_CONTAINER_DEFAULT } from "./generated/wire.js";
import type { SessionSummary } from "./timeline.js";
import { decodeTimelineSummary } from "./timeline.js";
import type { WorkState } from "./work.js";
import { decodeWorkState } from "./work.js";

// `jkb_core::timeline::ROLE_FROM_CONTAINER_DEFAULT`, generated from it: a main agent's role
// assumed, not observed.
export { ROLE_FROM_CONTAINER_DEFAULT };

/** What the caller read from a session's checkout (`jkb_core::timeline::SessionHint`). */
export interface SessionHint {
  readonly session: string;
  readonly branch?: string;
  readonly repo?: string;
}

/** `jkb_core::timeline::SessionName`: the first rung of the ladder that exists. */
export type SessionName =
  /** The name the operator gave it (`session.rename`). */
  | { readonly rung: "operator"; readonly name: string }
  /**
   * The work it coordinates: claimed tasks in two or more groups, named by where that work lands
   * (`onto`, with the newest PR there), else by the plan they share.
   */
  | {
      readonly rung: "work";
      readonly onto: string | null;
      readonly pr: number | null;
      readonly plan: { readonly uid: string; readonly title: string } | null;
      readonly groups: number;
      readonly open: number;
    }
  | { readonly rung: "task"; readonly uid: string; readonly title: string; readonly more: number }
  | {
      readonly rung: "prompt";
      /** `discuss`, `play`, `task` or `new`. */
      readonly launch: string;
      readonly design: string;
      readonly design_title: string;
      readonly title: string;
      readonly subject: string | null;
      /** The start of the passage a *Discuss* was started on; null when none was recorded. */
      readonly quote: string | null;
    }
  /** Claude Code's own title: the operator's `/rename` inside Claude, else the one Claude generated. */
  | { readonly rung: "claude_title"; readonly title: string }
  /** The first line of the operator's first message. */
  | { readonly rung: "first_message"; readonly text: string }
  | { readonly rung: "branch"; readonly branch: string }
  | { readonly rung: "started"; readonly repo: string | null; readonly started_at_ms: number | null }
  /** A rung a newer daemon added. */
  | { readonly rung: "other"; readonly name: string };

/** `jkb_core::timeline::ToggleFacts`. */
export interface ToggleFacts {
  readonly name: string;
  readonly label: string;
  /** Who holds it; `operator` always does, first. */
  readonly roles: readonly string[];
  /**
   * For a phase-valued toggle (`edits_design`): the phases its holder holds it in. Empty for a
   * role-valued one, and from an older daemon.
   */
  readonly phases: readonly string[];
}

/** `jkb_core::timeline::StrategyFacts`. */
export interface StrategyFacts {
  readonly name: string;
  /** Pinned at the task's first move; `false` while it runs the current default. */
  readonly pinned: boolean;
  readonly describe: string;
  readonly graph: string;
  /** The phases the graph passes through when nothing goes back, in order. */
  readonly phases: readonly string[];
  readonly toggles: readonly ToggleFacts[];
  readonly repeated_rounds: number;
  /** `file` or `directory`. */
  readonly repeated_scope: string;
  /**
   * What a design change approved by its own author gets: `refuse`, `mark` or `allow`. `refuse` from
   * an older daemon, the value it enforced.
   */
  readonly self_approval: string;
  /**
   * Where it came from (`jkb_core::workflow::store::PinFrom`): `default` (the app default), `session`
   * (a session's strategy, pinned for `from_session`) or `operator` (pinned by hand). `default` from
   * an older daemon; a word a newer daemon added is kept as sent.
   */
  readonly from: string;
  /** The session whose strategy it is, when `from` is `session`. */
  readonly from_session: string | null;
}

/** `jkb_core::timeline::Hold`: a task a session holds, or one only its subagents are bound to. */
export interface Hold {
  readonly uid: string;
  readonly title: string;
  readonly status: string | null;
  readonly phase: string | null;
  /** The session holds its claim; else it is bound-only (dimmed). */
  readonly claimed: boolean;
  readonly claimed_at_ms: number | null;
  readonly bound_agents: readonly string[];
  readonly strategy: StrategyFacts | null;
  /** Why its strategy could not be read; never replaced by a guess. */
  readonly unreadable: string | null;
  /** The branch its work is on (its one `branch=` facet); `null` when none, and from an older daemon. */
  readonly branch: string | null;
  /** Where that work lands, as most recently recorded: a staging or integration branch. */
  readonly onto: string | null;
  /** Its swarm group's lead task (its `swarm-lead=` facet). */
  readonly lead: string | null;
  /** The newest pull request its history records. */
  readonly pr: number | null;
  /** The dependencies it waits on: those not yet settled, in id order. */
  readonly waits_on: readonly { readonly uid: string; readonly title: string }[];
  /**
   * When the oldest of those dependency edges was made: how long it has waited, at most. `null` when
   * it waits on nothing, and from an older daemon.
   */
  readonly waits_since_ms: number | null;
  /** How many review rounds are recorded for it. */
  readonly review_rounds: number;
  /**
   * Why only you may approve or send back its design while it waits in design review (jkb's rule,
   * `Current::operator_only`): the kind names (`security`, `cost`, `reversal`, `flagged`, `revisit`,
   * `undeclared`, or one a newer jkb knows). Empty in any other phase, when the strategy decides
   * alone, and from an older daemon. No strategy or session grant widens past it.
   */
  readonly operator_only: readonly string[];
  /**
   * The group the Work view draws it in, as Rust decided it: `lead:<uid>`, `branch:<branch>` or
   * `task:<uid>`. From an older daemon, derived by the same rule (`groupOf`).
   */
  readonly group: string;
  /** The session's subagents bound to its group's lead when the lead is another task; else none. */
  readonly group_agents: readonly string[];
  /** The newest thing that happened on the task, by anyone; `null` when none is recorded. */
  readonly touched_ms: number | null;
  /**
   * The open tasks, in any session, with an unsettled `depends_on` edge to this one: what it holds
   * up. Empty when none, and from an older daemon.
   */
  readonly blocks: readonly { readonly uid: string; readonly title: string }[];
  /**
   * When it entered its current workflow step (for a hold whose record lags, its newest status
   * move); `null` when none is recorded, and from an older daemon.
   */
  readonly phase_since_ms: number | null;
  /**
   * Its status is past what its workflow phase allows: moved by hand, the workflow record not moved
   * with it. `implied` is the step the status implies (`review` or `landed`). `null` when they
   * agree, and from an older daemon.
   */
  readonly lag: RecordLag | null;
  /**
   * Earlier work, not held now, as Rust judged it: unclaimed, and untouched since the session's
   * current process started. `false` from an older daemon.
   */
  readonly earlier: boolean;
  /**
   * Where it stands at a glance (`jkb_core::work_state`): being worked on now, claimed, or waiting.
   * `null` for a settled task, and from an older daemon.
   */
  readonly work: WorkState | null;
  /**
   * Whether the session's strategy (its grant) applies to this task now, and why not when it does not
   * (`jkb_core::timeline::HoldGrant`). `null` outside a session's card, for a session with no
   * strategy, and from an older daemon.
   */
  readonly grant: HoldGrant | null;
}

/** `jkb_core::timeline::RecordLag`: a hold's status ahead of its workflow phase. */
export interface RecordLag {
  readonly status: string;
  /** `review` or `landed`; a word a newer daemon added is kept as sent. */
  readonly implied: string;
}

/** Whether a session's grant applies to one task it holds (`jkb_core::timeline::HoldGrant`). */
export interface HoldGrant {
  readonly applies: boolean;
  /**
   * Why not, when it does not: `unusable`, `out_of_scope`, `landing_out_of_scope`, `hand_pinned`,
   * `held_elsewhere` or `operator_decisions`; a word a newer daemon added is kept as sent.
   */
  readonly why: string | null;
  /** That reason in a few words, as jkb says it. */
  readonly describe: string | null;
  /** The toggles in effect for the session's main agent when it applies; empty when it does not. */
  readonly toggles: readonly ToggleFacts[];
}

/** A session's strategy as a grant (`jkb_core::timeline::SessionGrantFacts`). */
export interface SessionGrantFacts {
  readonly strategy: string;
  /** What it resolved from when it was set (`name` or `name@version`); `null` when it grants nothing. */
  readonly source: string | null;
  /** The repositories it applies in; empty when it grants nothing. */
  readonly repos: readonly string[];
  readonly set_at: string;
  /** Why it grants nothing (chosen before scopes existed, or unreadable); `null` when it grants. */
  readonly inert: string | null;
}

/** A hold's group by Rust's rule (`summary.rs` `group_key`), for an answer from a daemon that sent none. */
export function groupOf(h: Pick<Hold, "uid" | "lead" | "branch">): string {
  return h.lead !== null ? `lead:${h.lead}` : h.branch !== null ? `branch:${h.branch}` : `task:${h.uid}`;
}

/** `jkb_core::timeline::AgentFacts`. */
export interface AgentFacts {
  /** `null` for the session's main agent. */
  readonly agent_id: string | null;
  readonly agent_type: string | null;
  /** `null`: an untyped or unmapped subagent, which holds no role. */
  readonly role: string | null;
  /**
   * `credential` (a live ticket's minter: observed), `container_default` (no live ticket names the
   * minter, so the container credential's role: assumed), `agent_type` or `none`.
   */
  readonly role_from: string;
  /**
   * The role is assumed, not observed: `role_from` is `container_default`. A session started with a
   * role token acts as that token's role on its next call, which no read between calls can see.
   */
  readonly assumed: boolean;
  readonly grant: number | null;
  readonly task: string | null;
  readonly task_title: string | null;
  /** A ticket of its is live: it is making a tool call. */
  readonly live: boolean;
  /** Its newest recorded step (a move, a review round, a run request); `null` for one that wrote none. */
  readonly last_event_ms: number | null;
  /** When a subagent was first seen (its start); `null` for the main agent, and from an older jkb. */
  readonly started_ms: number | null;
  /**
   * The newest moment jkb recorded it at work: its start or latest resume, or its newest step, the
   * later. From an older jkb, its newest step.
   */
  readonly last_active_ms: number | null;
  /**
   * When it finished, or `null` while it runs: a subagent's recorded end (its stop, or its session's
   * last process end), else its session's end. An older jkb sends none, read as `null`.
   */
  readonly ended_ms: number | null;
}

/** `jkb_core::timeline::SessionCard`. */
export interface SessionCard {
  readonly summary: SessionSummary;
  readonly name: SessionName;
  readonly branch: string | null;
  readonly repo: string | null;
  readonly prompt: string | null;
  readonly holds: readonly Hold[];
  readonly agents: readonly AgentFacts[];
  /** The strategy the operator set on it, or `null` for the app default (and from an older daemon). */
  readonly strategy: string | null;
  /** That strategy as a grant, with its scope; `null` for the app default, and from an older daemon. */
  readonly grant: SessionGrantFacts | null;
  /** When its current process started (else its last one's): the "since" `Hold.earlier` is judged by. */
  readonly process_started_ms: number | null;
  /** The designs it approved without you, newest first: what the header counts. Empty from an older jkb. */
  readonly approved: readonly ApprovalRef[];
  /** Where its "work autonomously" switch stands; `null` from an older jkb, which has none. */
  readonly autonomy: AutonomyWatch | null;
}

/**
 * Where a session's "work autonomously" switch stands (`jkb_core::claude_session::autonomy::Watch`):
 * while it is on, jkb reminds the session, through its inbox, when it has sat idle with ready work.
 */
export interface AutonomyWatch {
  readonly on: boolean;
  /** `off`, `watching` or `nudged` (reminded within the last half hour); a newer word is kept as sent. */
  readonly state: string;
  /** The repo whose ready tasks it is reminded of, while on. */
  readonly repo: string | null;
  /** How long it must sit idle before a reminder (ms), while on. */
  readonly idle_after_ms: number | null;
  /** When it was switched on. */
  readonly since: number | null;
  /** Why it is not reminding the session now, in plain words, as Rust decided it. */
  readonly why: string | null;
  /** When a reminder may next be made, when time alone decides it. */
  readonly next_at: number | null;
  /** When the newest reminder since it was switched on was made. */
  readonly last_nudge_ms: number | null;
  /** How many reminders it made in the last 24 hours. */
  readonly nudges_today: number;
  /**
   * A live process of the session has an inbox jkb can post to. Without one (a host session, or one
   * not running) the switch is disabled, and says why.
   */
  readonly inbox: boolean;
}

/** The idle time a switch gets when none is chosen: 15 minutes (`IDLE_AFTER_DEFAULT_MS`). */
export const AUTONOMY_IDLE_DEFAULT_MIN = 15;
/** The shortest and longest idle times the operator may choose, in minutes. */
export const AUTONOMY_IDLE_MIN = 5;
export const AUTONOMY_IDLE_MAX = 240;

/**
 * `session.autonomy`: read where a session's switch stands (no `on`), or switch it on (with the repo
 * read from its checkout and the idle time in minutes) or off. Only the operator may switch it.
 */
export function sessionAutonomyOp(
  session: string,
  on?: boolean,
  repo?: string | null,
  idleAfterMin?: number,
): { readonly op: "session.autonomy"; readonly session: string; readonly on?: boolean; readonly repo?: string; readonly idle_after_min?: number } {
  if (on === undefined) return { op: "session.autonomy", session };
  if (!on) return { op: "session.autonomy", session, on };
  return {
    op: "session.autonomy",
    session,
    on,
    ...(repo === undefined || repo === null ? {} : { repo }),
    ...(idleAfterMin === undefined ? {} : { idle_after_min: idleAfterMin }),
  };
}

/**
 * `task.land_target`: record `onto` as the staging branch task `uid`'s work lands on — the Work tab's
 * offer for work recording none, taken by the operator. It writes the note `jkb task start --onto`
 * writes, and changes no status or claim.
 */
export function taskLandTargetOp(uid: string, onto: string): { readonly op: "task.land_target"; readonly uid: string; readonly onto: string } {
  return { op: "task.land_target", uid, onto };
}

/** `task.land_target`'s answer: the task, where it lands now, and where it was recorded to land before. */
export interface LandTargetSet {
  readonly uid: string;
  readonly onto: string;
  readonly previous: string | null;
}

/** `task.land_target`'s answer, checked. */
export function decodeLandTargetSet(o: Outcome<OpResponse>): Outcome<LandTargetSet> {
  if (!o.ok) return o;
  const v = o.value as Rec;
  if (v["result"] !== "land_target_set" || !isString(v["uid"]) || !isString(v["onto"]) || !optString(v["previous"])) {
    return failed<LandTargetSet>("internal", "jkb serve did not answer with a well-formed `land_target_set`");
  }
  return { ok: true, value: { uid: v["uid"], onto: v["onto"], previous: nul(v["previous"]) } };
}

/** `task.pr_facts`: what a task's history says of its landing, read before `task.close_merged`. */
export function taskPrFactsOp(uid: string): { readonly op: "task.pr_facts"; readonly uid: string } {
  return { op: "task.pr_facts", uid };
}

/** The part of `task.pr_facts`' answer `task.close_merged` is asked with: the landing history as read. */
export interface PrObserved {
  readonly live_landing: boolean;
  readonly resumed_at: string | null;
  readonly pr: number | null;
}

/** `task.pr_facts`' answer, checked, as `task.close_merged` echoes it. */
export function decodePrObserved(o: Outcome<OpResponse>): Outcome<PrObserved> {
  if (!o.ok) return o;
  const v = o.value as Rec;
  if (v["result"] !== "pr_facts" || !isBool(v["live_landing"]) || !optString(v["resumed_at"]) || !optNumber(v["pr"])) {
    return failed<PrObserved>("internal", "jkb serve did not answer with well-formed `pr_facts`");
  }
  return { ok: true, value: { live_landing: v["live_landing"], resumed_at: nul(v["resumed_at"]), pr: nul(v["pr"]) } };
}

/**
 * `task.close_merged`: record that task `uid`'s work is already in trunk (`observed_landed`), as the
 * repository proved it — the Work tab's "already in main" line, taken by the operator. `observed` is
 * the landing history `task.pr_facts` read, so a task put back to work meanwhile is held, not closed;
 * `pr` the pull request that merged it, `head` the merge commit.
 */
export function taskCloseMergedOp(
  uid: string,
  observed: PrObserved,
  pr: number | null,
  head: string | null,
): {
  readonly op: "task.close_merged";
  readonly uid: string;
  readonly merged: "yes";
  readonly observed: PrObserved;
  readonly pr?: number;
  readonly head?: string;
  readonly dry_run: false;
} {
  return { op: "task.close_merged", uid, merged: "yes", observed, ...(pr === null ? {} : { pr }), ...(head === null ? {} : { head }), dry_run: false };
}

/** `task.close_merged`'s answer: `null` when it closed, else why it was held. */
export function decodeCloseMerged(o: Outcome<OpResponse>): Outcome<string | null> {
  if (!o.ok) return o;
  const v = o.value as Rec;
  if (v["result"] !== "closed" || !optString(v["refusal"])) {
    return failed<string | null>("internal", "jkb serve did not answer with a well-formed `closed`");
  }
  return { ok: true, value: nul(v["refusal"]) };
}

/**
 * `session.rename`: the operator names a session, the first rung of its name, kept with the session.
 * An empty name clears it, and the rung below names the session again.
 */
export function sessionRenameOp(session: string, name: string): { readonly op: "session.rename"; readonly session: string; readonly name: string } {
  return { op: "session.rename", session, name };
}

/**
 * `session.strategy`: the operator sets a strategy on a session, applying in the repositories
 * `repos` names (at least one), or `null` for the app default, which clears it and names none. With
 * `preview`, nothing is written and the answer names what it would widen now.
 */
export function sessionStrategyOp(
  session: string,
  strategy: string | null,
  repos: readonly string[],
  preview: boolean,
): { readonly op: "session.strategy"; readonly session: string; readonly strategy?: string; readonly repos?: readonly string[]; readonly preview: boolean } {
  return strategy === null ? { op: "session.strategy", session, preview } : { op: "session.strategy", session, strategy, repos, preview };
}

/**
 * A session's landing gate (`jkb_types::SessionGate`): `local` runs the full gate on every landing (the
 * default); `ci` runs the fast gate locally and leaves the full set to CI when the staging branch is
 * pushed, with fast landings paused while CI is red. Only the operator sets it.
 */
export type SessionGate = "local" | "ci";

/** `session.gate.get` (no gate) or `session.gate.set`. */
export function sessionGateOp(
  session: string,
  gate?: SessionGate,
): { readonly op: "session.gate.get"; readonly session: string } | { readonly op: "session.gate.set"; readonly session: string; readonly gate: SessionGate } {
  return gate === undefined ? { op: "session.gate.get", session } : { op: "session.gate.set", session, gate };
}

/** `session.gate.*`'s answer: the session's gate now. */
export function decodeSessionGate(o: Outcome<OpResponse>): Outcome<SessionGate> {
  if (!o.ok) return o;
  const v = o.value as Record<string, unknown>;
  const gate = v["gate"];
  if (v["result"] !== "session_gate" || (gate !== "local" && gate !== "ci")) {
    return failed<SessionGate>("internal", "jkb serve did not answer with a well-formed `session_gate`");
  }
  return { ok: true, value: gate };
}

/**
 * A task a `session.strategy` widens (or would): one the session holds, or one waiting unclaimed at
 * `design_review` or `landable`, in scope (`jkb_api::timeline::StrategyWiden`).
 */
export interface StrategyWiden {
  readonly uid: string;
  readonly title: string;
  readonly phase: string;
  /** Who acts at that phase now (`operator`, `coordinator`, …). */
  readonly now: string;
  /** Who acts there under the strategy. */
  readonly after: string;
}

/** `session.strategy`'s answer. */
export interface SessionStrategyAnswer {
  /** The session's strategy now (for a preview, before the choice); `null` for the app default. */
  readonly strategy: string | null;
  /** Its scope now; empty for the app default, and for a choice that grants nothing. */
  readonly repos: readonly string[];
  readonly applied: boolean;
  readonly widens: readonly StrategyWiden[];
  /** Every repository jkb knows, by key: what a scope may name. Empty from an older daemon. */
  readonly known: readonly string[];
}

/** The request, as `jkb_api::Request` serializes it: the sessions named, or every live one. */
export function sessionSummaryOp(sessions: readonly SessionHint[]): { readonly op: "session.summary"; readonly sessions?: readonly SessionHint[] } {
  return sessions.length === 0 ? { op: "session.summary" } : { op: "session.summary", sessions };
}

// ---- decoding ---------------------------------------------------------------------------------

type Rec = Record<string, unknown>;
const isObject = (v: unknown): v is Rec => typeof v === "object" && v !== null && !Array.isArray(v);
const isString = (v: unknown): v is string => typeof v === "string";
const isNumber = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);
const isBool = (v: unknown): v is boolean => typeof v === "boolean";
const optString = (v: unknown): v is string | null | undefined => v === null || v === undefined || isString(v);
const optNumber = (v: unknown): v is number | null | undefined => v === null || v === undefined || isNumber(v);
const nul = <T>(v: T | null | undefined): T | null => (v === undefined ? null : v);
const strings = (v: unknown): v is string[] => Array.isArray(v) && v.every(isString);

function all<T>(v: unknown, one: (x: unknown) => T | undefined): T[] | undefined {
  if (!Array.isArray(v)) return undefined;
  const out: T[] = [];
  for (const x of v) {
    const d = one(x);
    if (d === undefined) return undefined;
    out.push(d);
  }
  return out;
}

function name(v: unknown): SessionName | undefined {
  if (!isObject(v) || !isString(v["rung"])) return undefined;
  switch (v["rung"]) {
    case "operator":
      return isString(v["name"]) ? { rung: "operator", name: v["name"] } : undefined;
    case "claude_title":
      return isString(v["title"]) ? { rung: "claude_title", title: v["title"] } : undefined;
    case "first_message":
      return isString(v["text"]) ? { rung: "first_message", text: v["text"] } : undefined;
    case "work": {
      const plan = v["plan"];
      const p = plan === null || plan === undefined ? null : isObject(plan) && isString(plan["uid"]) && isString(plan["title"]) ? { uid: plan["uid"], title: plan["title"] } : undefined;
      return p !== undefined && optString(v["onto"]) && optNumber(v["pr"]) && isNumber(v["groups"]) && isNumber(v["open"])
        ? { rung: "work", onto: nul(v["onto"]), pr: nul(v["pr"]), plan: p, groups: v["groups"], open: v["open"] }
        : undefined;
    }
    case "task":
      return isString(v["uid"]) && isString(v["title"]) && isNumber(v["more"])
        ? { rung: "task", uid: v["uid"], title: v["title"], more: v["more"] }
        : undefined;
    case "prompt":
      return isString(v["launch"]) &&
        isString(v["design"]) &&
        isString(v["design_title"]) &&
        isString(v["title"]) &&
        optString(v["subject"]) &&
        optString(v["quote"])
        ? {
            rung: "prompt",
            launch: v["launch"],
            design: v["design"],
            design_title: v["design_title"],
            title: v["title"],
            subject: nul(v["subject"]),
            quote: nul(v["quote"]),
          }
        : undefined;
    case "branch":
      return isString(v["branch"]) ? { rung: "branch", branch: v["branch"] } : undefined;
    case "started":
      return optString(v["repo"]) && optNumber(v["started_at_ms"])
        ? { rung: "started", repo: nul(v["repo"]), started_at_ms: nul(v["started_at_ms"]) }
        : undefined;
    default:
      return { rung: "other", name: v["rung"] };
  }
}

function toggle(v: unknown): ToggleFacts | undefined {
  if (!isObject(v) || !isString(v["name"]) || !isString(v["label"]) || !strings(v["roles"])) return undefined;
  const phases = v["phases"] === undefined ? [] : v["phases"];
  if (!strings(phases)) return undefined;
  return { name: v["name"], label: v["label"], roles: v["roles"], phases };
}

function strategy(v: unknown): StrategyFacts | null | undefined {
  if (v === null || v === undefined) return null;
  if (
    !isObject(v) ||
    !isString(v["name"]) ||
    !isBool(v["pinned"]) ||
    !isString(v["describe"]) ||
    !isString(v["graph"]) ||
    !strings(v["phases"]) ||
    !isNumber(v["repeated_rounds"]) ||
    !isString(v["repeated_scope"])
  ) {
    return undefined;
  }
  const toggles = all(v["toggles"], toggle);
  if (toggles === undefined || !optString(v["from"]) || !optString(v["from_session"]) || !optString(v["self_approval"])) {
    return undefined;
  }
  return {
    name: v["name"],
    pinned: v["pinned"],
    describe: v["describe"],
    graph: v["graph"],
    phases: v["phases"],
    toggles,
    repeated_rounds: v["repeated_rounds"],
    repeated_scope: v["repeated_scope"],
    self_approval: v["self_approval"] ?? "refuse",
    from: v["from"] ?? "default",
    from_session: nul(v["from_session"]),
  };
}

/** One hold, checked; `undefined` when malformed: what a session card and a board card carry. */
export function decodeHold(v: unknown): Hold | undefined {
  if (
    !isObject(v) ||
    !isString(v["uid"]) ||
    !isString(v["title"]) ||
    !optString(v["status"]) ||
    !optString(v["phase"]) ||
    !isBool(v["claimed"]) ||
    !optNumber(v["claimed_at_ms"]) ||
    !strings(v["bound_agents"]) ||
    !optString(v["unreadable"])
  ) {
    return undefined;
  }
  const s = strategy(v["strategy"]);
  if (s === undefined) return undefined;
  // Added later, each left out when it says nothing, and absent from an older daemon: read as none.
  const refs = taskRefs(v["waits_on"]);
  const blocks = taskRefs(v["blocks"]);
  const lag = recordLag(v["lag"]);
  if (
    refs === undefined ||
    blocks === undefined ||
    lag === undefined ||
    !optNumber(v["phase_since_ms"]) ||
    !optNumber(v["waits_since_ms"]) ||
    !optString(v["branch"]) ||
    !optString(v["onto"]) ||
    !optString(v["lead"]) ||
    !optNumber(v["pr"]) ||
    !optNumber(v["review_rounds"]) ||
    !(v["operator_only"] === undefined || strings(v["operator_only"])) ||
    !optString(v["group"]) ||
    !(v["group_agents"] === undefined || strings(v["group_agents"])) ||
    !optNumber(v["touched_ms"]) ||
    !(v["earlier"] === undefined || isBool(v["earlier"]))
  ) {
    return undefined;
  }
  const work = decodeWorkState(v["work"]);
  if (work === undefined) return undefined;
  const grant = holdGrant(v["grant"]);
  if (grant === undefined) return undefined;
  const lead = nul(v["lead"]);
  const branch = nul(v["branch"]);
  const group = isString(v["group"]) && v["group"] !== "" ? v["group"] : groupOf({ uid: v["uid"], lead, branch });
  return {
    uid: v["uid"],
    title: v["title"],
    status: nul(v["status"]),
    phase: nul(v["phase"]),
    claimed: v["claimed"],
    claimed_at_ms: nul(v["claimed_at_ms"]),
    bound_agents: v["bound_agents"],
    strategy: s,
    unreadable: nul(v["unreadable"]),
    branch: nul(v["branch"]),
    onto: nul(v["onto"]),
    lead: nul(v["lead"]),
    pr: nul(v["pr"]),
    waits_on: refs,
    waits_since_ms: nul(v["waits_since_ms"]),
    review_rounds: v["review_rounds"] ?? 0,
    operator_only: (v["operator_only"] as string[] | undefined) ?? [],
    group,
    group_agents: (v["group_agents"] as string[] | undefined) ?? [],
    touched_ms: nul(v["touched_ms"]),
    blocks,
    phase_since_ms: nul(v["phase_since_ms"]),
    lag,
    earlier: (v["earlier"] as boolean | undefined) ?? false,
    work,
    grant,
  };
}

/** A list of task references (uid and title), absent read as none; `undefined` when malformed. */
function taskRefs(v: unknown): { readonly uid: string; readonly title: string }[] | undefined {
  const list = v ?? [];
  return Array.isArray(list) && list.every((w) => isObject(w) && isString(w["uid"]) && isString(w["title"]))
    ? list.map((w: Rec) => ({ uid: w["uid"] as string, title: w["title"] as string }))
    : undefined;
}

/** A hold's `lag`: `null` when absent, `undefined` when malformed. */
function recordLag(v: unknown): RecordLag | null | undefined {
  if (v === null || v === undefined) return null;
  if (!isObject(v) || !isString(v["status"]) || !isString(v["implied"])) return undefined;
  return { status: v["status"], implied: v["implied"] };
}

/** A hold's `grant`: `null` when absent, `undefined` when malformed. */
function holdGrant(v: unknown): HoldGrant | null | undefined {
  if (v === null || v === undefined) return null;
  if (!isObject(v) || !isBool(v["applies"]) || !optString(v["why"]) || !optString(v["describe"])) return undefined;
  const toggles = all(v["toggles"] ?? [], toggle);
  if (toggles === undefined) return undefined;
  return { applies: v["applies"], why: nul(v["why"]), describe: nul(v["describe"]), toggles };
}

/** A card's `grant`: `null` when absent, `undefined` when malformed. */
function sessionGrant(v: unknown): SessionGrantFacts | null | undefined {
  if (v === null || v === undefined) return null;
  if (!isObject(v)) return undefined;
  const repos = v["repos"] ?? [];
  if (!isString(v["strategy"]) || !optString(v["source"]) || !strings(repos) || !isString(v["set_at"]) || !optString(v["inert"])) return undefined;
  return { strategy: v["strategy"], source: nul(v["source"]), repos, set_at: v["set_at"], inert: nul(v["inert"]) };
}

function agent(v: unknown): AgentFacts | undefined {
  if (
    !isObject(v) ||
    !optString(v["agent_id"]) ||
    !optString(v["agent_type"]) ||
    !optString(v["role"]) ||
    !isString(v["role_from"]) ||
    !optNumber(v["grant"]) ||
    !optString(v["task"]) ||
    !optString(v["task_title"]) ||
    !isBool(v["live"]) ||
    !optNumber(v["last_event_ms"]) ||
    !optNumber(v["ended_ms"]) ||
    !optNumber(v["started_ms"]) ||
    !optNumber(v["last_active_ms"])
  ) {
    return undefined;
  }
  return {
    agent_id: nul(v["agent_id"]),
    agent_type: nul(v["agent_type"]),
    role: nul(v["role"]),
    role_from: v["role_from"],
    assumed: v["role_from"] === ROLE_FROM_CONTAINER_DEFAULT,
    grant: nul(v["grant"]),
    task: nul(v["task"]),
    task_title: nul(v["task_title"]),
    live: v["live"],
    last_event_ms: nul(v["last_event_ms"]),
    ended_ms: nul(v["ended_ms"]),
    started_ms: nul(v["started_ms"]),
    // An older jkb sends no activity time: its newest recorded step stands in.
    last_active_ms: nul(v["last_active_ms"]) ?? nul(v["last_event_ms"]),
  };
}

function card(v: unknown): SessionCard | undefined {
  if (!isObject(v) || !optString(v["branch"]) || !optString(v["repo"]) || !optString(v["prompt"]) || !optString(v["strategy"]) || !optNumber(v["process_started_ms"])) return undefined;
  const summary = decodeTimelineSummary(v["summary"]);
  const n = name(v["name"]);
  const holds = all(v["holds"], decodeHold);
  const agents = all(v["agents"], agent);
  // Left out when there are none, and absent from an older daemon: read as none.
  const approved = all(v["approved"] ?? [], decodeApprovalRef);
  // Absent from an older daemon, which has no switch.
  const autonomy = v["autonomy"] === undefined || v["autonomy"] === null ? null : decodeAutonomyWatch(v["autonomy"]);
  const grant = sessionGrant(v["grant"]);
  if (summary === undefined || n === undefined || holds === undefined || agents === undefined || approved === undefined || autonomy === undefined || grant === undefined) return undefined;
  return {
    summary,
    name: n,
    branch: nul(v["branch"]),
    repo: nul(v["repo"]),
    prompt: nul(v["prompt"]),
    holds,
    agents,
    strategy: nul(v["strategy"]),
    grant,
    process_started_ms: nul(v["process_started_ms"]),
    approved,
    autonomy,
  };
}

function widen(v: unknown): StrategyWiden | undefined {
  if (!isObject(v) || !isString(v["uid"]) || !isString(v["title"]) || !isString(v["phase"]) || !isString(v["now"]) || !isString(v["after"])) {
    return undefined;
  }
  return { uid: v["uid"], title: v["title"], phase: v["phase"], now: v["now"], after: v["after"] };
}

/** `session.strategy`'s answer. */
export function decodeSessionStrategy(o: Outcome<OpResponse>): Outcome<SessionStrategyAnswer> {
  if (!o.ok) return o;
  const bad = failed<SessionStrategyAnswer>("internal", "jkb serve did not answer with a well-formed `session_strategy`");
  const v = o.value as Rec;
  const repos = v["repos"] ?? [];
  const known = v["known"] ?? [];
  if (v["result"] !== "session_strategy" || !optString(v["strategy"]) || !isBool(v["applied"]) || !strings(repos) || !strings(known)) return bad;
  const widens = all(v["widens"], widen);
  return widens === undefined ? bad : { ok: true, value: { strategy: nul(v["strategy"]), repos, applied: v["applied"], widens, known } };
}

/** One switch's state, checked; `undefined` when malformed. */
export function decodeAutonomyWatch(v: unknown): AutonomyWatch | undefined {
  if (!isObject(v) || !isBool(v["on"]) || !isString(v["state"]) || !optString(v["why"]) || !optNumber(v["since"]) || !optNumber(v["next_at"]) || !optNumber(v["last_nudge_ms"])) {
    return undefined;
  }
  const s = v["settings"];
  if (!(s === undefined || s === null || (isObject(s) && isString(s["repo"]) && isNumber(s["idle_after_ms"])))) return undefined;
  const settings = isObject(s) ? { repo: s["repo"] as string, idle_after_ms: s["idle_after_ms"] as number } : null;
  const today = v["nudges_today"];
  if (!(today === undefined || isNumber(today)) || !(v["inbox"] === undefined || isBool(v["inbox"]))) return undefined;
  return {
    on: v["on"],
    state: v["state"],
    repo: settings?.repo ?? null,
    idle_after_ms: settings?.idle_after_ms ?? null,
    since: nul(v["since"]),
    why: nul(v["why"]),
    next_at: nul(v["next_at"]),
    last_nudge_ms: nul(v["last_nudge_ms"]),
    nudges_today: today ?? 0,
    inbox: (v["inbox"] as boolean | undefined) ?? false,
  };
}

/** `session.autonomy`'s answer: where the session's switch stands now. */
export function decodeSessionAutonomy(o: Outcome<OpResponse>): Outcome<AutonomyWatch> {
  if (!o.ok) return o;
  const v = o.value as Rec;
  const w = v["result"] === "session_autonomy" ? decodeAutonomyWatch(v["watch"]) : undefined;
  return w === undefined ? failed<AutonomyWatch>("internal", "jkb serve did not answer with a well-formed `session_autonomy`") : { ok: true, value: w };
}

/** `session.summary`'s answer. */
export function decodeSessionSummaries(o: Outcome<OpResponse>): Outcome<readonly SessionCard[]> {
  if (!o.ok) return o;
  const bad = failed<readonly SessionCard[]>("internal", "jkb serve did not answer with well-formed `session_summaries`");
  if (o.value.result !== "session_summaries") return bad;
  const cards = all(o.value["sessions"], card);
  return cards === undefined ? bad : { ok: true, value: cards };
}

// ---- the name as one line ---------------------------------------------------------------------

/**
 * A session's name as one line: the rung Rust chose, spelled as `SessionName::label` spells it, with
 * a start time as `time` spells it (the reader's own time zone). A rung this app does not know reads
 * as the session's directory, else its id.
 */
export function sessionLabel(c: Pick<SessionCard, "name" | "summary">, time: (ms: number) => string): string {
  const n = c.name;
  switch (n.rung) {
    case "operator":
      return n.name;
    case "claude_title":
      return n.title;
    case "first_message":
      return n.text;
    case "work": {
      const subject = n.onto !== null ? (n.pr !== null ? `${n.onto} (PR #${n.pr})` : n.onto) : n.plan !== null ? `Plan: ${n.plan.title}` : "Work";
      return n.open > 0 ? `${subject} · ${n.open} of ${n.groups} groups open` : `${subject} · ${n.groups} groups`;
    }
    case "task":
      return n.more > 0 ? `${n.title} +${n.more}` : n.title;
    case "prompt":
      switch (n.launch) {
        case "discuss":
          return n.quote === null ? `Discuss: ${n.design_title}` : `Discuss: ${n.design_title} — "${n.quote}"`;
        case "play":
          return `Play: ${n.title}`;
        case "task":
          return `Task: ${n.title}`;
        default:
          // Never chosen now: a *New prompt*'s title is the button's word, not a name.
          return n.title;
      }
    case "branch":
      return n.branch;
    case "started": {
      const who = n.repo === null ? "session" : `${n.repo} session`;
      return n.started_at_ms === null ? who : `${who}, started ${time(n.started_at_ms)}`;
    }
    default:
      return c.summary.cwd ?? c.summary.session;
  }
}

// ---- Send to a running session ----------------------------------------------------------------

/**
 * `session.send`: the operator sends tasks (or plan steps, or plans: their unfinished tasks) to a
 * running session, with an optional note. It names no repository: jkb reads the session's from its
 * own records and refuses a task in another, or a session it records none for. jkb builds the
 * request's text and delivers it; the app never writes it.
 */
export function sessionSendOp(
  session: string,
  targets: readonly string[],
  note: string,
): { readonly op: "session.send"; readonly session: string; readonly targets: readonly string[]; readonly note?: string } {
  return {
    op: "session.send",
    session,
    targets: [...targets],
    ...(note.trim() === "" ? {} : { note }),
  };
}

/** `jkb_api::send::SendAnswer`: what a send recorded. */
export interface SendAnswer {
  /** The request carrying it, `send-<n>`. */
  readonly request: string;
  readonly tasks: readonly string[];
  /** The request's text, as the session reads it. */
  readonly text: string;
}

/** `session.send`'s answer, checked. */
export function decodeSessionSent(o: Outcome<OpResponse>): Outcome<SendAnswer> {
  if (!o.ok) return o;
  const r = o.value;
  const s = r["sent"];
  if (r.result !== "session_sent" || typeof s !== "object" || s === null) return failed("internal", `unexpected answer to session.send: ${r.result}`);
  const v = s as Record<string, unknown>;
  if (typeof v["request"] !== "string" || typeof v["text"] !== "string" || !Array.isArray(v["tasks"]) || !v["tasks"].every((t) => typeof t === "string")) {
    return failed("internal", "session.send's answer is malformed");
  }
  return { ok: true, value: { request: v["request"], text: v["text"], tasks: v["tasks"] as string[] } };
}
