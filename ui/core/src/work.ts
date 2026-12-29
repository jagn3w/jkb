//! Where a task stands at a glance, as `jkb_core::work_state` derives it once for every surface:
//! being worked on now, claimed (held, nobody on it now), or waiting. This module only decodes it.

/** `jkb_core::work_state::Worker`: an agent or session on a task now. */
export interface Worker {
  readonly session: string;
  readonly session_name: string;
  readonly agent_id: string | null;
  readonly role: string | null;
  readonly agent_type: string | null;
  readonly since_ms: number | null;
  readonly in_tool_call: boolean;
}

/** `jkb_core::work_state::HolderSession`. */
export type HolderSession = "live" | "ended" | "unknown";

/** `jkb_core::work_state::Holder`: who holds a task's claim. */
export interface Holder {
  readonly claimant: string;
  readonly session: string | null;
  readonly session_name: string | null;
  readonly session_state: HolderSession;
}

/** `jkb_core::work_state::Sent`. */
export interface Sent {
  readonly session: string;
  readonly at_ms: number;
}

/** `jkb_core::work_state::WorkState`. */
export type WorkState =
  | { readonly state: "active"; readonly who: readonly Worker[] }
  | {
      readonly state: "claimed";
      readonly holder: Holder;
      readonly idle_since_ms: number | null;
      readonly holder_ended: boolean;
      readonly sent: Sent | null;
    }
  | { readonly state: "waiting" };

/** The three states' words, in the order a filter lists them. */
export const WORK_STATES = ["active", "claimed", "waiting"] as const;
export type WorkStateName = (typeof WORK_STATES)[number];

/** `jkb_core::work_state::PlanWork`: a plan's (or step's) unfinished tasks by state, and who. */
export interface PlanWork {
  readonly active: number;
  readonly claimed: number;
  readonly waiting: number;
  readonly who: readonly Worker[];
  /**
   * The live sessions launched on the plan (`jkb_core::work_state::launched_live`): on it whether or
   * not they hold a claim now. Empty when none, and from a daemon older than the field.
   */
  readonly sessions: readonly Worker[];
}

function isObject(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}
const isStr = (v: unknown): v is string => typeof v === "string";
const optStr = (v: unknown): string | null | undefined => (v === null || v === undefined ? null : isStr(v) ? v : undefined);
const optNum = (v: unknown): number | null | undefined => (v === null || v === undefined ? null : typeof v === "number" ? v : undefined);
const isCount = (v: unknown): v is number => typeof v === "number" && Number.isInteger(v) && v >= 0;

function decodeWorker(v: unknown): Worker | undefined {
  if (!isObject(v) || !isStr(v["session"]) || !isStr(v["session_name"])) return undefined;
  const agent_id = optStr(v["agent_id"]);
  const role = optStr(v["role"]);
  const agent_type = optStr(v["agent_type"]);
  const since_ms = optNum(v["since_ms"]);
  if (agent_id === undefined || role === undefined || agent_type === undefined || since_ms === undefined) return undefined;
  return { session: v["session"], session_name: v["session_name"], agent_id, role, agent_type, since_ms, in_tool_call: v["in_tool_call"] === true };
}

/** A list of workers, checked: `[]` when absent, `undefined` when malformed. */
export function decodeWorkers(v: unknown): readonly Worker[] | undefined {
  if (v === undefined || v === null) return [];
  if (!Array.isArray(v)) return undefined;
  const out = v.map(decodeWorker);
  return out.some((w) => w === undefined) ? undefined : (out as Worker[]);
}

/** A work state, checked: `null` when absent (an older daemon, or a settled task), `undefined` when malformed. */
export function decodeWorkState(v: unknown): WorkState | null | undefined {
  if (v === null || v === undefined) return null;
  if (!isObject(v)) return undefined;
  switch (v["state"]) {
    case "waiting":
      return { state: "waiting" };
    case "active": {
      const who = decodeWorkers(v["who"]);
      return who === undefined ? undefined : { state: "active", who };
    }
    case "claimed": {
      const holder = decodeHolder(v["holder"]);
      const idle = optNum(v["idle_since_ms"]);
      if (holder === undefined || idle === undefined) return undefined;
      const s = v["sent"];
      let sent: Sent | null = null;
      if (s !== null && s !== undefined) {
        if (!isObject(s) || !isStr(s["session"]) || typeof s["at_ms"] !== "number") return undefined;
        sent = { session: s["session"], at_ms: s["at_ms"] };
      }
      return {
        state: "claimed",
        holder,
        idle_since_ms: idle,
        holder_ended: v["holder_ended"] === true,
        sent,
      };
    }
    default:
      return undefined;
  }
}

/** A plan's work counts, checked: `null` when absent, `undefined` when malformed. */
export function decodePlanWork(v: unknown): PlanWork | null | undefined {
  if (v === null || v === undefined) return null;
  if (!isObject(v) || !isCount(v["active"]) || !isCount(v["claimed"]) || !isCount(v["waiting"])) return undefined;
  const who = decodeWorkers(v["who"]);
  const sessions = decodeWorkers(v["sessions"]);
  return who === undefined || sessions === undefined ? undefined : { active: v["active"], claimed: v["claimed"], waiting: v["waiting"], who, sessions };
}

/**
 * `jkb_api::designs::InFlight`: why an Execute was refused (`in_flight`) — the live sessions launched
 * on the work, the tasks being worked on now and the first one on each, the tasks a session holds and
 * who holds them, and the tasks waiting. Each pair is a two-element array on the wire, as serde writes
 * a Rust tuple.
 */
export interface InFlight {
  readonly active: readonly (readonly [string, Worker])[];
  readonly claimed: readonly (readonly [string, Holder])[];
  readonly waiting: readonly string[];
  /** The plan or task uid each live session was launched on, and the session. Empty when none. */
  readonly sessions: readonly (readonly [string, Worker])[];
}

function decodeHolder(h: unknown): Holder | undefined {
  if (!isObject(h) || !isStr(h["claimant"]) || !["live", "ended", "unknown"].includes(h["session_state"] as string)) return undefined;
  const session = optStr(h["session"]);
  const session_name = optStr(h["session_name"]);
  if (session === undefined || session_name === undefined) return undefined;
  return { claimant: h["claimant"], session, session_name, session_state: h["session_state"] as HolderSession };
}

function decodePairs<T>(v: unknown, item: (x: unknown) => T | undefined): (readonly [string, T])[] | undefined {
  if (v === undefined || v === null) return [];
  if (!Array.isArray(v)) return undefined;
  const out: (readonly [string, T])[] = [];
  for (const p of v) {
    if (!Array.isArray(p) || p.length !== 2 || !isStr(p[0])) return undefined;
    const x = item(p[1]);
    if (x === undefined) return undefined;
    out.push([p[0], x]);
  }
  return out;
}

/** An `in_flight` refusal's detail, checked: `undefined` when absent or malformed. */
export function decodeInFlight(v: unknown): InFlight | undefined {
  if (!isObject(v)) return undefined;
  const active = decodePairs(v["active"], decodeWorker);
  const claimed = decodePairs(v["claimed"], decodeHolder);
  const sessions = decodePairs(v["sessions"], decodeWorker);
  const waiting = v["waiting"] ?? [];
  if (active === undefined || claimed === undefined || sessions === undefined || !Array.isArray(waiting) || !waiting.every(isStr)) return undefined;
  return { active, claimed, waiting: waiting as string[], sessions };
}
