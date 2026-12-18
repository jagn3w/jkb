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

import type { OpResponse, Outcome } from "./daemon.js";
import { failed } from "./daemon.js";
import type { SessionSummary } from "./timeline.js";
import { decodeTimelineSummary } from "./timeline.js";

/** `jkb_core::timeline::ROLE_FROM_CONTAINER_DEFAULT`: a main agent's role assumed, not observed. */
export const ROLE_FROM_CONTAINER_DEFAULT = "container_default";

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
  /** How many review rounds are recorded for it. */
  readonly review_rounds: number;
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
   * Earlier work, not held now, as Rust judged it: unclaimed, and untouched since the session's
   * current process started. `false` from an older daemon.
   */
  readonly earlier: boolean;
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
  /** The strategy the operator chose for its work, or `null` for the app default (and from an older daemon). */
  readonly strategy: string | null;
  /** When its current process started (else its last one's): the "since" `Hold.earlier` is judged by. */
  readonly process_started_ms: number | null;
}

/**
 * `session.rename`: the operator names a session, the first rung of its name, kept with the session.
 * An empty name clears it, and the rung below names the session again.
 */
export function sessionRenameOp(session: string, name: string): { readonly op: "session.rename"; readonly session: string; readonly name: string } {
  return { op: "session.rename", session, name };
}

/**
 * `session.strategy`: the operator chooses the strategy for a session's work, `null` for the app
 * default. With `preview`, nothing is written and the answer names the tasks it would change.
 */
export function sessionStrategyOp(
  session: string,
  strategy: string | null,
  preview: boolean,
  from?: string,
): { readonly op: "session.strategy"; readonly session: string; readonly strategy?: string; readonly preview: boolean; readonly from?: string } {
  // `from`: move only the tasks that run that strategy now (one *Tasks on other rules* group).
  const scoped = from === undefined ? {} : { from };
  return strategy === null ? { op: "session.strategy", session, preview, ...scoped } : { op: "session.strategy", session, strategy, preview, ...scoped };
}

/** A task a `session.strategy` pins (or would), and what it ran (`jkb_api::timeline::StrategyChange`). */
export interface StrategyChange {
  readonly uid: string;
  readonly title: string;
  /** The strategy it ran: a preset, or `name@version`. */
  readonly from: string;
  /** `default`, `session` or `operator`, as `StrategyFacts.from`. */
  readonly from_source: string;
  readonly from_session: string | null;
}

/** `session.strategy`'s answer. */
export interface SessionStrategyAnswer {
  /** The session's strategy now (for a preview, before the choice); `null` for the app default. */
  readonly strategy: string | null;
  readonly applied: boolean;
  readonly changes: readonly StrategyChange[];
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
  const waits = v["waits_on"] ?? [];
  const refs =
    Array.isArray(waits) && waits.every((w) => isObject(w) && isString(w["uid"]) && isString(w["title"]))
      ? waits.map((w: Rec) => ({ uid: w["uid"] as string, title: w["title"] as string }))
      : undefined;
  if (
    refs === undefined ||
    !optString(v["branch"]) ||
    !optString(v["onto"]) ||
    !optString(v["lead"]) ||
    !optNumber(v["pr"]) ||
    !optNumber(v["review_rounds"]) ||
    !optString(v["group"]) ||
    !(v["group_agents"] === undefined || strings(v["group_agents"])) ||
    !optNumber(v["touched_ms"]) ||
    !(v["earlier"] === undefined || isBool(v["earlier"]))
  ) {
    return undefined;
  }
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
    review_rounds: v["review_rounds"] ?? 0,
    group,
    group_agents: (v["group_agents"] as string[] | undefined) ?? [],
    touched_ms: nul(v["touched_ms"]),
    earlier: (v["earlier"] as boolean | undefined) ?? false,
  };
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
  if (summary === undefined || n === undefined || holds === undefined || agents === undefined) return undefined;
  return {
    summary,
    name: n,
    branch: nul(v["branch"]),
    repo: nul(v["repo"]),
    prompt: nul(v["prompt"]),
    holds,
    agents,
    strategy: nul(v["strategy"]),
    process_started_ms: nul(v["process_started_ms"]),
  };
}

function change(v: unknown): StrategyChange | undefined {
  if (!isObject(v) || !isString(v["uid"]) || !isString(v["title"]) || !isString(v["from"]) || !isString(v["from_source"]) || !optString(v["from_session"])) {
    return undefined;
  }
  return { uid: v["uid"], title: v["title"], from: v["from"], from_source: v["from_source"], from_session: nul(v["from_session"]) };
}

/** `session.strategy`'s answer. */
export function decodeSessionStrategy(o: Outcome<OpResponse>): Outcome<SessionStrategyAnswer> {
  if (!o.ok) return o;
  const bad = failed<SessionStrategyAnswer>("internal", "jkb serve did not answer with a well-formed `session_strategy`");
  const v = o.value as Rec;
  if (v["result"] !== "session_strategy" || !optString(v["strategy"]) || !isBool(v["applied"])) return bad;
  const changes = all(v["changes"], change);
  return changes === undefined ? bad : { ok: true, value: { strategy: nul(v["strategy"]), applied: v["applied"], changes } };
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
