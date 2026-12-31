//! Approved without you: the designs a session approved because its strategy let it, read after the
//! fact (`workflow.approvals`), and Revisit (`workflow.revisit`), the operator's one action on one.
//
// The Rust side is the source of truth: `crates/jkb-core/src/workflow/approvals.rs` decides which
// approvals are listed, which design each approved, its diff, and what Revisit would do for the
// caller (`revisit`). Nothing here re-decides any of it: the words below only say what jkb answered.
// The decoders follow the wire's version-skew rule: a field this app does not know is ignored.

import type { OpResponse, Outcome } from "./daemon.js";
import { failed } from "./daemon.js";

/** A task, as an approval names it. */
export interface ApprovalTask {
  readonly uid: string;
  readonly title: string;
}

/** One approval as a session's card carries it (`jkb_core::workflow::approvals::ApprovalRef`): what the header counts. */
export interface ApprovalRef {
  /** The `approve_design` row's id: ascends with time, with no clock and no ties. */
  readonly row: number;
  readonly at: string;
  readonly task: ApprovalTask;
}

/** One line of the change from the earlier design to the approved one. */
export interface DiffLine {
  readonly kind: "same" | "added" | "removed";
  readonly text: string;
}

/** What Revisit would do, for the caller: jkb's verdict, never this app's. */
export interface RevisitVerdict {
  readonly allowed: boolean;
  readonly outcome: "returned" | "change_task" | null;
  readonly refusal: string | null;
}

/** One approval without you, in full (`jkb_core::workflow::approvals::Approval`). */
export interface Approval extends ApprovalRef {
  readonly actor: string;
  readonly session: string | null;
  readonly session_name: string | null;
  readonly role: string;
  readonly strategy: { readonly name: string; readonly version: number | null };
  readonly design: string;
  readonly earlier: string | null;
  readonly diff: readonly DiffLine[];
  readonly operator_decisions: string | null;
  readonly phase: string;
  readonly building: boolean;
  readonly building_since: string | null;
  readonly revisit: RevisitVerdict;
}

/**
 * One design waiting on you (`jkb_core::workflow::approvals::WaitingDesign`): its next actor is you,
 * by an operator-only toggle or because it touches one of your decisions.
 */
export interface WaitingDesign {
  readonly task: ApprovalTask;
  readonly repo: string | null;
  /** When it was submitted: the move that last entered design review. */
  readonly submitted_at: string;
  /** Who submitted it: that move's principal. */
  readonly submitted_by: string;
  /** The Claude Code session that principal speaks for, when exactly one; else `null`. */
  readonly session: string | null;
  /** Why only you may decide it (jkb's `operator_only` kinds); empty when its strategy names only you. */
  readonly operator_only: readonly string[];
}

/** What a Revisit did. */
export interface Revisited {
  readonly outcome: "returned" | "change_task";
  /** The task left waiting on you: the original when returned, the change task when one was filed. */
  readonly uid: string;
  readonly phase: string;
}

/** `workflow.approvals` for one session's approvals, newest first. */
export function approvalsOp(session: string): { readonly op: "workflow.approvals"; readonly session: string } {
  return { op: "workflow.approvals", session };
}

/** `workflow.waiting`: every design waiting on you, in any session or none, newest submission first. */
export function waitingOp(): { readonly op: "workflow.waiting" } {
  return { op: "workflow.waiting" };
}

/** `workflow.revisit` of approval `row` of task `uid`, with the operator's note when one was written. */
export function revisitOp(uid: string, row: number, note: string): { readonly op: "workflow.revisit"; readonly uid: string; readonly approval: number; readonly note?: string } {
  const n = note.trim();
  return n === "" ? { op: "workflow.revisit", uid, approval: row } : { op: "workflow.revisit", uid, approval: row, note: n };
}

type Rec = Record<string, unknown>;
const isObject = (v: unknown): v is Rec => typeof v === "object" && v !== null && !Array.isArray(v);
const isString = (v: unknown): v is string => typeof v === "string";
const isNumber = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);
const optString = (v: unknown): v is string | null | undefined => v === null || v === undefined || isString(v);
const nul = <T>(v: T | null | undefined): T | null => (v === undefined ? null : v);

function task(v: unknown): ApprovalTask | undefined {
  return isObject(v) && isString(v["uid"]) && isString(v["title"]) ? { uid: v["uid"], title: v["title"] } : undefined;
}

/** One `ApprovalRef`, or `undefined` when it is not one. */
export function decodeApprovalRef(v: unknown): ApprovalRef | undefined {
  if (!isObject(v) || !isNumber(v["row"]) || !isString(v["at"])) return undefined;
  const t = task(v["task"]);
  return t === undefined ? undefined : { row: v["row"], at: v["at"], task: t };
}

function diffLine(v: unknown): DiffLine | undefined {
  if (!isObject(v) || !isString(v["text"])) return undefined;
  const k = v["kind"];
  return k === "same" || k === "added" || k === "removed" ? { kind: k, text: v["text"] } : undefined;
}

function verdict(v: unknown): RevisitVerdict | undefined {
  if (!isObject(v) || typeof v["allowed"] !== "boolean" || !optString(v["refusal"])) return undefined;
  const o = v["outcome"] ?? null;
  if (o !== null && o !== "returned" && o !== "change_task") return undefined;
  return { allowed: v["allowed"], outcome: o, refusal: nul(v["refusal"]) };
}

function approval(v: unknown): Approval | undefined {
  const base = decodeApprovalRef(v);
  if (base === undefined || !isObject(v)) return undefined;
  const s = v["strategy"];
  const diff = Array.isArray(v["diff"]) ? v["diff"].map(diffLine) : undefined;
  const r = verdict(v["revisit"]);
  if (
    !isString(v["actor"]) ||
    !optString(v["session"]) ||
    !optString(v["session_name"]) ||
    !isString(v["role"]) ||
    !isObject(s) ||
    !isString(s["name"]) ||
    !(s["version"] === null || s["version"] === undefined || isNumber(s["version"])) ||
    !isString(v["design"]) ||
    !optString(v["earlier"]) ||
    diff === undefined ||
    diff.some((d) => d === undefined) ||
    !optString(v["operator_decisions"]) ||
    !isString(v["phase"]) ||
    typeof v["building"] !== "boolean" ||
    !optString(v["building_since"]) ||
    r === undefined
  ) {
    return undefined;
  }
  return {
    ...base,
    actor: v["actor"],
    session: nul(v["session"]),
    session_name: nul(v["session_name"]),
    role: v["role"],
    strategy: { name: s["name"], version: nul(s["version"] as number | null | undefined) },
    design: v["design"],
    earlier: nul(v["earlier"]),
    diff: diff as DiffLine[],
    operator_decisions: nul(v["operator_decisions"]),
    phase: v["phase"],
    building: v["building"],
    building_since: nul(v["building_since"]),
    revisit: r,
  };
}

/** `workflow.approvals`' answer. */
export function decodeApprovals(o: Outcome<OpResponse>): Outcome<readonly Approval[]> {
  if (!o.ok) return o;
  const bad = failed<readonly Approval[]>("internal", "jkb serve did not answer with well-formed `approvals`");
  const list = o.value["approvals"];
  if (o.value.result !== "approvals" || !Array.isArray(list)) return bad;
  const out = list.map(approval);
  return out.some((a) => a === undefined) ? bad : { ok: true, value: out as Approval[] };
}

function waitingDesign(v: unknown): WaitingDesign | undefined {
  if (!isObject(v) || !isString(v["submitted_at"]) || !isString(v["submitted_by"]) || !optString(v["repo"]) || !optString(v["session"])) return undefined;
  const t = task(v["task"]);
  const kinds = v["operator_only"] ?? [];
  if (t === undefined || !Array.isArray(kinds) || !kinds.every(isString)) return undefined;
  return {
    task: t,
    repo: nul(v["repo"]),
    submitted_at: v["submitted_at"],
    submitted_by: v["submitted_by"],
    session: nul(v["session"]),
    operator_only: kinds,
  };
}

/** `workflow.waiting`'s answer. */
export function decodeWaiting(o: Outcome<OpResponse>): Outcome<readonly WaitingDesign[]> {
  if (!o.ok) return o;
  const bad = failed<readonly WaitingDesign[]>("internal", "jkb serve did not answer with well-formed `designs`");
  const list = o.value["designs"];
  if (o.value.result !== "waiting" || !Array.isArray(list)) return bad;
  const out = list.map(waitingDesign);
  return out.some((d) => d === undefined) ? bad : { ok: true, value: out as WaitingDesign[] };
}

/** `workflow.revisit`'s answer. */
export function decodeRevisited(o: Outcome<OpResponse>): Outcome<Revisited> {
  if (!o.ok) return o;
  const bad = failed<Revisited>("internal", "jkb serve did not answer with a well-formed `revisited`");
  const r = o.value["revisited"];
  if (o.value.result !== "revisited" || !isObject(r) || !isString(r["uid"]) || !isString(r["phase"])) return bad;
  const outcome = r["outcome"];
  return outcome === "returned" || outcome === "change_task" ? { ok: true, value: { outcome, uid: r["uid"], phase: r["phase"] } } : bad;
}

/**
 * What Revisit will do, said before the click, from jkb's verdict: send the design back while nothing
 * is built, or file a change once building has begun. `since` is when building began, already in
 * words ("12 min ago"). `undefined` when jkb says there is nothing it could do.
 */
export function revisitWords(v: RevisitVerdict, since: string | undefined): string | undefined {
  switch (v.outcome) {
    case "returned":
      return "Send back to you: nothing is built yet, so the task waits for your approval";
    case "change_task":
      return `File a change: building began ${since ?? "already"}; it carries on, and the change comes to you`;
    default:
      return undefined;
  }
}

/** What a Revisit did, in one line. */
export function revisitedWords(r: Revisited): string {
  return r.outcome === "returned" ? "Sent back to you: the task waits for your approval." : "A change task was filed; its design comes to you.";
}
