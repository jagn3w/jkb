//! Execute's in-flight refusal as the Tasks tab draws it, and what Execute's hover says before it is
//! clicked. jkb decides whether work is in flight (`design.prompt` refuses with `in_flight` and names
//! who holds what); this module only turns that answer, and a row's work state, into what to show and
//! which of the two explicit opt-ins (start only the waiting tasks, take over from ended sessions) to
//! offer.
//
// Pure, so the offers are pinned by a test without a window.

import { decodeSessionIs, sessionOps, type InFlight, type SessionIs, type OpRequest, type OpResponse, type Outcome, type PlanWork, type WorkState } from "@jkb/core";

import { clockWords, workerWords } from "./workState";

/**
 * One row of a refusal: a live session launched on the plan or task (`uid` is what it was launched
 * on), or a task and who is on it or holds it; and the session to open.
 */
export interface InFlightRow {
  readonly uid: string;
  /**
   * "session 'coordinator' is running this plan since 14:02", "jkb-implementer in session 'fleet' is
   * on it since 14:02", "claimed by session 'fleet'".
   */
  readonly words: string;
  /** The session to open or send to; `null` when the holder is not a session jkb knows. */
  readonly session: string | null;
  readonly sessionName: string | null;
  /** Held by a session that has ended: it can be taken over. */
  readonly ended: boolean;
}

/** A session a refusal names, once, for its "Open that session" / "Send to that session". */
export interface InFlightSession {
  readonly session: string;
  readonly name: string;
}

/** What a refusal shows, and the opt-ins it offers. */
export interface InFlightView {
  readonly rows: readonly InFlightRow[];
  /** Every live session named (an ended one has nobody to open or send to), each once, in order. */
  readonly sessions: readonly InFlightSession[];
  /** The live sessions launched on the work, each once: what "Start only the waiting" starts alongside. */
  readonly launched: readonly InFlightSession[];
  /** The tasks nobody holds: what "Start only the waiting" starts. */
  readonly waiting: readonly string[];
  /** The tasks held by ended sessions: what "Take over" reclaims. */
  readonly ended: readonly string[];
  /** Whether taking the ended ones over is enough to start everything (nothing else is in flight). */
  readonly takeOverStartsAll: boolean;
}

/** The refusal's rows, sessions and offers. */
export function inFlightView(detail: InFlight): InFlightView {
  const rows: InFlightRow[] = [];
  const launched: InFlightSession[] = [];
  for (const [uid, w] of detail.sessions) {
    // A launch names a plan (Execute on it or one of its steps) or a task; every plan uid is `plan:`.
    const what = uid.startsWith("plan:") ? "milestone" : "task";
    rows.push({
      uid,
      words: `session '${w.session_name}' is running this ${what}${w.since_ms === null ? "" : ` since ${clockWords(w.since_ms)}`}`,
      session: w.session,
      sessionName: w.session_name,
      ended: false,
    });
    if (!launched.some((s) => s.session === w.session)) launched.push({ session: w.session, name: w.session_name });
  }
  for (const [uid, w] of detail.active) {
    rows.push({
      uid,
      words: `${workerWords(w)} is on it${w.since_ms === null ? "" : ` since ${clockWords(w.since_ms)}`}`,
      session: w.session,
      sessionName: w.session_name,
      ended: false,
    });
  }
  for (const [uid, h] of detail.claimed) {
    const ended = h.session_state === "ended";
    const by = h.session_name === null ? h.claimant : `session '${h.session_name}'`;
    rows.push({
      uid,
      words: ended ? `claimed by ${by}, which has ended` : `claimed by ${by}`,
      session: h.session,
      sessionName: h.session_name,
      ended,
    });
  }
  const sessions: InFlightSession[] = [];
  for (const r of rows) {
    if (r.ended || r.session === null || sessions.some((s) => s.session === r.session)) continue;
    sessions.push({ session: r.session, name: r.sessionName ?? r.session });
  }
  const ended = rows.filter((r) => r.ended).map((r) => r.uid);
  return {
    rows,
    sessions,
    launched,
    waiting: detail.waiting,
    ended,
    // A session running the work is not taken over: it is live, so taking the ended claims over starts
    // nothing while it runs.
    takeOverStartsAll: ended.length > 0 && launched.length === 0 && rows.every((r) => r.ended),
  };
}

/**
 * Why Execute would be refused, from the row's work state before it is clicked, so a refusal is never
 * a surprise (`EXPLAIN.execute.wouldRefuse` says it): the button stays enabled, and jkb's own answer is
 * drawn in place when it is pressed. `undefined` when nothing is in the way.
 */
export type ExecuteBlock =
  | { readonly kind: "active"; readonly who: string }
  | { readonly kind: "claimed"; readonly holder: string }
  | { readonly kind: "ended"; readonly holder: string }
  | { readonly kind: "sent" }
  | { readonly kind: "plan"; readonly inFlight: number; readonly waiting: number }
  | { readonly kind: "session"; readonly name: string; readonly since: string | null; readonly waiting: number };

/** A task's block: waiting (or no state from an older daemon) is none. */
export function taskBlock(work: WorkState | null): ExecuteBlock | undefined {
  if (work === null || work.state === "waiting") return undefined;
  if (work.state === "active") {
    const first = work.who[0];
    return { kind: "active", who: first === undefined ? "someone" : workerWords(first) };
  }
  const holder = work.holder.session_name === null ? work.holder.claimant : `session '${work.holder.session_name}'`;
  if (work.sent !== null) return { kind: "sent" };
  return work.holder_ended ? { kind: "ended", holder } : { kind: "claimed", holder };
}

/**
 * A plan's (or a step's) block: a live session launched on the plan first (it is on the plan whether
 * or not it holds anything), else its counts; none when nothing in it is in flight.
 */
export function planBlock(work: PlanWork | null): ExecuteBlock | undefined {
  if (work === null) return undefined;
  const s = work.sessions[0];
  if (s !== undefined) return { kind: "session", name: s.session_name, since: s.since_ms === null ? null : clockWords(s.since_ms), waiting: work.waiting };
  if (work.active + work.claimed === 0) return undefined;
  return { kind: "plan", inFlight: work.active + work.claimed, waiting: work.waiting };
}

/** How often Execute asks whether the session it launched has started, and for how long at most (60 s). */
export const START_POLL_MS = 250;
export const START_POLL_TRIES = 240;

/**
 * Wait until the session Execute launched is one jkb counts (`session.state` reads it live), or has
 * already ended, asking at most `tries` times, `waitMs` apart. jkb refuses a second Execute on the
 * work only once that session is live (Claude's start registers it), not when the launch is merely
 * recorded, so Execute holds its button until then: in this window, nothing in the gap between the
 * record and Claude's start can start a second session. A second window, or `jkb design prompt` from
 * a terminal, in that gap is not covered. A session that never starts (its terminal failed) gives
 * the button back after the last try, never holds it. Answers the last state read (`unknown` when
 * the bound ran out).
 */
export async function launchStarted(
  op: (request: OpRequest) => Promise<Outcome<OpResponse>>,
  session: string,
  tries: number = START_POLL_TRIES,
  waitMs: number = START_POLL_MS,
  sleep: (ms: number) => Promise<void> = (ms) => new Promise((r) => setTimeout(r, ms)),
): Promise<SessionIs> {
  for (let i = 0; i < tries; i++) {
    const got = decodeSessionIs(await op(sessionOps.state(session)));
    if (got.ok && got.value !== "unknown") return got.value;
    if (i + 1 < tries) await sleep(waitMs);
  }
  return "unknown";
}

/**
 * Run `f` unless a run held by `held` is still going, holding it until `f` settles: a call made
 * meanwhile (a second click on Execute, before the button re-renders disabled or while it waits for
 * the session it launched to start) is dropped, never a second run.
 */
export async function whileHeld(held: { current: boolean }, f: () => Promise<void>): Promise<void> {
  if (held.current) return;
  held.current = true;
  try {
    await f();
  } finally {
    held.current = false;
  }
}
