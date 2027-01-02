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

// ---- the Work floor (`work.floor`, `jkb_core::work_floor`) ------------------------------------------

/** `jkb_core::work_floor::Stage`, in the order a lane draws its columns. */
export const FLOOR_STAGES = ["design", "waiting", "building", "review", "ready", "landing"] as const;
export type FloorStage = (typeof FLOOR_STAGES)[number];

/** `jkb_core::work_floor::Verdict`: what an agent on a card is doing, from four signals. */
export const FLOOR_VERDICTS = ["working", "waiting_on_you", "quiet", "stuck", "stopped", "abandoned", "held_idle"] as const;
export type FloorVerdict = (typeof FLOOR_VERDICTS)[number];

/** `jkb_core::work_floor::Basis`: which signal the verdict rests on. */
export const FLOOR_BASES = ["tool_call", "transcript", "steps", "claim"] as const;
export type FloorBasis = (typeof FLOOR_BASES)[number];

/** `jkb_core::work_floor::WhyHere`: why a card is on a session's floor. */
export const WHY_HERE = ["held", "bound", "launched"] as const;
export type WhyHere = (typeof WHY_HERE)[number];

/** `jkb_core::work_floor::FloorWorker`. */
export interface FloorWorker {
  readonly session: string;
  readonly session_name: string;
  readonly agent_id: string | null;
  readonly agent_type: string | null;
  readonly role: string | null;
  readonly verdict: FloorVerdict;
  readonly basis: FloorBasis;
  readonly since_ms: number | null;
}

/** `jkb_core::work_floor::Card`: one open task on the floor. */
export interface FloorCard {
  readonly uid: string;
  readonly title: string;
  readonly stage: FloorStage;
  readonly stage_since_ms: number | null;
  readonly why_here: WhyHere | null;
  readonly group: string;
  readonly branch: string | null;
  readonly status: string;
  /** Its claim's owner id, what `task.release` names; `null` unclaimed, or from an older daemon. */
  readonly claimant: string | null;
  readonly workers: readonly FloorWorker[];
}

/** `jkb_core::work_floor::LaneRef`. */
export interface LaneRef {
  readonly repo: string;
  readonly branch: string;
}

/** `jkb_core::work_floor::Finished`. */
export interface FloorFinished {
  readonly uid: string;
  readonly title: string;
}

/** `jkb_core::work_floor::Lane`: one repository's staging branch. */
export interface FloorLane {
  readonly repo: string;
  readonly branch: string;
  readonly onto_lane: LaneRef | null;
  readonly stages: Readonly<Record<FloorStage, readonly FloorCard[]>>;
  readonly landed_24h: number;
  readonly cancelled_24h: number;
  readonly landed_recent: readonly FloorFinished[];
  readonly sessions: readonly string[];
  readonly newest_ms: number | null;
  /** What CI has said of its landings; `null` when nothing has landed on it. */
  readonly ci: LaneCi | null;
}

/** `jkb_core::work_floor::LaneCi`: a lane's CI in brief. */
export interface LaneCi {
  readonly landings: number;
  /** The newest landing CI verified green, numbered from 1. */
  readonly verified_through: number | null;
  /** When red: the failing jobs (or red runs) on the landing that broke it. */
  readonly red: readonly string[] | null;
}

/** `jkb_core::work_floor::LandedOnto`: what landed onto one branch in the last 24 hours. */
export interface LandedOnto {
  readonly onto: string;
  readonly count: number;
  readonly recent: readonly FloorFinished[];
}

/**
 * `jkb_core::work_floor::RetiredLane`: a staging branch git last said shares no history with trunk,
 * with the open tasks still landing on it. Never a lane.
 */
export interface RetiredLane {
  readonly branch: string;
  readonly read_at_ms: number;
  readonly open: readonly FloorFinished[];
}

/** `jkb_core::work_floor::RepoFloor`. */
export interface RepoFloor {
  readonly repo: string;
  readonly lanes: readonly FloorLane[];
  readonly retired: readonly RetiredLane[];
  /** What landed in the last 24 hours, by destination (a lane's or not). */
  readonly landed_onto: readonly LandedOnto[];
  readonly unbranched: readonly FloorCard[];
  readonly released: readonly FloorCard[];
}

/** `jkb_core::work_floor::Floor`. */
export interface Floor {
  readonly seq: string;
  readonly now_ms: number;
  readonly repos: readonly RepoFloor[];
}

/** `jkb_core::work_floor::FloorAnswer`: the floor, or that it has not moved since `seq`. */
export type FloorAnswer = { readonly kind: "floor"; readonly floor: Floor } | { readonly kind: "unchanged"; readonly seq: string };

/** `jkb_core::work_floor::FloorAsk`. */
export interface FloorAsk {
  readonly repos?: readonly string[];
  readonly session?: string;
}

const oneOf =
  <T extends string>(words: readonly T[]) =>
  (v: unknown): v is T =>
    typeof v === "string" && (words as readonly string[]).includes(v);
const isStage = oneOf(FLOOR_STAGES);
const isVerdict = oneOf(FLOOR_VERDICTS);
const isBasis = oneOf(FLOOR_BASES);
const isWhy = oneOf(WHY_HERE);

/** Every element decoded, or `undefined` when any is malformed (or `v` is no array). */
function every<T>(v: unknown, one: (x: unknown) => T | undefined): readonly T[] | undefined {
  if (!Array.isArray(v)) return undefined;
  const out: T[] = [];
  for (const x of v) {
    const d = one(x);
    if (d === undefined) return undefined;
    out.push(d);
  }
  return out;
}

function decodeFloorWorker(v: unknown): FloorWorker | undefined {
  if (!isObject(v) || !isStr(v["session"]) || !isStr(v["session_name"]) || !isVerdict(v["verdict"]) || !isBasis(v["basis"])) return undefined;
  const agent_id = optStr(v["agent_id"]);
  const agent_type = optStr(v["agent_type"]);
  const role = optStr(v["role"]);
  const since_ms = optNum(v["since_ms"]);
  if (agent_id === undefined || agent_type === undefined || role === undefined || since_ms === undefined) return undefined;
  return { session: v["session"], session_name: v["session_name"], agent_id, agent_type, role, verdict: v["verdict"], basis: v["basis"], since_ms };
}

function decodeCard(v: unknown): FloorCard | undefined {
  if (!isObject(v) || !isStr(v["uid"]) || !isStr(v["title"]) || !isStage(v["stage"]) || !isStr(v["group"]) || !isStr(v["status"])) return undefined;
  const stage_since_ms = optNum(v["stage_since_ms"]);
  const branch = optStr(v["branch"]);
  const why = v["why_here"];
  const why_here = why === null || why === undefined ? null : isWhy(why) ? why : undefined;
  const claimant = optStr(v["claimant"]);
  const workers = every(v["workers"] ?? [], decodeFloorWorker);
  if (stage_since_ms === undefined || branch === undefined || why_here === undefined || claimant === undefined || workers === undefined) return undefined;
  return { uid: v["uid"], title: v["title"], stage: v["stage"], stage_since_ms, why_here, group: v["group"], branch, status: v["status"], claimant, workers };
}

function decodeLaneCi(v: unknown): LaneCi | null | undefined {
  if (v === null || v === undefined) return null;
  if (!isObject(v) || !isCount(v["landings"])) return undefined;
  const verified_through = optNum(v["verified_through"]);
  const r = v["red"];
  const red = r === null || r === undefined ? null : every(r, (x) => (isStr(x) ? x : undefined));
  if (verified_through === undefined || red === undefined) return undefined;
  return { landings: v["landings"], verified_through, red };
}

function decodeLandedOnto(v: unknown): LandedOnto | undefined {
  if (!isObject(v) || !isStr(v["onto"]) || !isCount(v["count"])) return undefined;
  const recent = every(v["recent"] ?? [], decodeFinished);
  if (recent === undefined) return undefined;
  return { onto: v["onto"], count: v["count"], recent };
}

function decodeLane(v: unknown): FloorLane | undefined {
  if (!isObject(v) || !isStr(v["repo"]) || !isStr(v["branch"]) || !isObject(v["stages"])) return undefined;
  if (!isCount(v["landed_24h"]) || !isCount(v["cancelled_24h"])) return undefined;
  const o = v["onto_lane"];
  let onto_lane: LaneRef | null = null;
  if (o !== null && o !== undefined) {
    if (!isObject(o) || !isStr(o["repo"]) || !isStr(o["branch"])) return undefined;
    onto_lane = { repo: o["repo"], branch: o["branch"] };
  }
  const raw = v["stages"];
  const stages = {} as Record<FloorStage, readonly FloorCard[]>;
  for (const s of FLOOR_STAGES) {
    const cards = every(raw[s] ?? [], decodeCard);
    if (cards === undefined) return undefined;
    stages[s] = cards;
  }
  const landed_recent = every(v["landed_recent"] ?? [], decodeFinished);
  const sessions = every(v["sessions"] ?? [], (x) => (isStr(x) ? x : undefined));
  const newest_ms = optNum(v["newest_ms"]);
  const ci = decodeLaneCi(v["ci"]);
  if (landed_recent === undefined || sessions === undefined || newest_ms === undefined || ci === undefined) return undefined;
  return { repo: v["repo"], branch: v["branch"], onto_lane, stages, landed_24h: v["landed_24h"], cancelled_24h: v["cancelled_24h"], landed_recent, sessions, newest_ms, ci };
}

function decodeFinished(x: unknown): FloorFinished | undefined {
  return isObject(x) && isStr(x["uid"]) && isStr(x["title"]) ? { uid: x["uid"], title: x["title"] } : undefined;
}

function decodeRetired(v: unknown): RetiredLane | undefined {
  if (!isObject(v) || !isStr(v["branch"]) || typeof v["read_at_ms"] !== "number") return undefined;
  const open = every(v["open"] ?? [], decodeFinished);
  if (open === undefined) return undefined;
  return { branch: v["branch"], read_at_ms: v["read_at_ms"], open };
}

function decodeRepoFloor(v: unknown): RepoFloor | undefined {
  if (!isObject(v) || !isStr(v["repo"])) return undefined;
  const lanes = every(v["lanes"] ?? [], decodeLane);
  const retired = every(v["retired"] ?? [], decodeRetired);
  const landed_onto = every(v["landed_onto"] ?? [], decodeLandedOnto);
  const unbranched = every(v["unbranched"] ?? [], decodeCard);
  const released = every(v["released"] ?? [], decodeCard);
  if (lanes === undefined || retired === undefined || landed_onto === undefined || unbranched === undefined || released === undefined) return undefined;
  return { repo: v["repo"], lanes, retired, landed_onto, unbranched, released };
}

/**
 * A `work.floor` answer's `floor` field, checked: the floor, or `{unchanged: seq}`; `undefined` when
 * malformed (an unknown stage or verdict included, so a newer daemon's word is never drawn as another).
 */
export function decodeFloorAnswer(v: unknown): FloorAnswer | undefined {
  if (!isObject(v)) return undefined;
  if (isStr(v["unchanged"]) && v["repos"] === undefined) return { kind: "unchanged", seq: v["unchanged"] };
  if (!isStr(v["seq"]) || typeof v["now_ms"] !== "number") return undefined;
  const repos = every(v["repos"] ?? [], decodeRepoFloor);
  return repos === undefined ? undefined : { kind: "floor", floor: { seq: v["seq"], now_ms: v["now_ms"], repos } };
}

/** Every card on a lane, in stage order. */
export function laneCards(lane: FloorLane): readonly FloorCard[] {
  return FLOOR_STAGES.flatMap((s) => lane.stages[s]);
}
