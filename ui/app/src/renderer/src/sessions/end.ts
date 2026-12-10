//! Ending a Claude session from the app (the integrated terminal design, "Ending a working session is
//! never one click"): what the confirm says, and how the end is recorded so the session shows *Ended*
//! with *Resume here* at once.
//
// Pure apart from the op call, which is injected, so every rule is tested directly.
//
// The only way to end one is *End session…* in the session header's `⋯` menu, behind a confirm that
// names the session and says what it is doing; its default is to keep it running. Once the app's
// terminal confirms its program ended, the app records the end in the registry itself
// (`session.gone`, the op a sweep uses for a process it proved gone: the app ended the process, so the
// end is proved). Without that, a killed `claude` sends no `SessionEnd`, and the registry kept the
// session live: it showed *Live elsewhere*, with no Resume.

import { failed, type OpRequest, type OpResponse, type Outcome, type SessionCard, type SessionHolder, type SessionRow } from "@jkb/core";

import { shortSpan, WORKING_WITHIN_MS } from "./workspace";

export type Op = (request: OpRequest) => Promise<Outcome<OpResponse>>;

/**
 * How far before its terminal's start a registry hold may say it started and still be the process
 * that terminal ran: the renderer's clock and the daemon's are the same machine's, and this covers
 * the time between the spawn and the renderer's stamp.
 */
export const START_SLACK_MS = 5_000;

/** A span as the confirm says it: "12s", "4m", "2h". */
export function agoWords(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  return s < 60 ? `${s}s` : shortSpan(ms);
}

/**
 * What the session is doing, in one sentence, for the confirm: working (its last tool call, and how
 * many subagents run), waiting on the operator, or idle.
 */
export function activityWords(
  row: Pick<SessionRow, "seenAt" | "needsInput">,
  card: Pick<SessionCard, "agents"> | undefined,
  now: number,
): string {
  const agents = card?.agents ?? [];
  const main = agents.find((a) => a.agent_id === null);
  const lastCall = [main?.last_event_ms ?? null, row.seenAt].filter((t): t is number => t !== null).reduce<number | null>((a, b) => (a === null || b > a ? b : a), null);
  const subagents = agents.filter((a) => a.agent_id !== null && (a.live || (a.last_event_ms !== null && now - a.last_event_ms <= WORKING_WITHIN_MS))).length;
  const working = agents.some((a) => a.live) || subagents > 0 || (lastCall !== null && now - lastCall <= WORKING_WITHIN_MS);
  if (row.needsInput) return "It is waiting for your input.";
  if (!working) return lastCall === null ? "It is idle." : `It is idle: last seen ${agoWords(now - lastCall)} ago.`;
  const parts = [
    ...(lastCall === null ? [] : [`last tool call ${agoWords(now - lastCall)} ago`]),
    ...(subagents === 0 ? [] : [subagents === 1 ? "1 subagent running" : `${subagents} subagents running`]),
  ];
  return parts.length === 0 ? "It is working." : `It is working: ${parts.join(", ")}.`;
}

/** The confirm: its question, what follows, and its two buttons — *Keep it running* the default. */
export function endConfirm(name: string, activity: string): { readonly title: string; readonly detail: string; readonly keep: string; readonly end: string } {
  return {
    title: `End ${name}? ${activity}`,
    detail: "Its Claude process is stopped. It shows as ended, and Resume here starts it again from where it was.",
    keep: "Keep it running",
    end: "End session",
  };
}

/**
 * The registry holds the app's terminal ran: the session's live holds that started at or after the
 * terminal's program did (less `START_SLACK_MS`). A hold that started before it is another process's
 * (a VS Code window on the same session), and is never ended here; nor is one with no start recorded.
 */
export function appHolds(holders: readonly SessionHolder[], session: string, startedAt: number): SessionHolder[] {
  return holders.filter((h) => h.session === session && h.endedAt === null && h.pid !== "" && h.startedAt !== null && h.startedAt >= startedAt - START_SLACK_MS);
}

/** `session.gone` for one hold: its process is proved gone. */
export function goneOp(h: Pick<SessionHolder, "session" | "pid" | "instance">): OpRequest {
  return { op: "session.gone", session: h.session, pid: h.pid, instance: h.instance };
}

/** Record the end of every hold in `holds`; answers the first failure, if any. */
export async function recordEnd(op: Op, holds: readonly SessionHolder[]): Promise<Outcome<number>> {
  let ended = 0;
  for (const h of holds) {
    const answer = await op(goneOp(h));
    if (!answer.ok) return answer;
    if (answer.value.result !== "session_gone") return failed("internal", "jkb serve did not answer session.gone with `session_gone`");
    if (answer.value["ended"] === true) ended++;
  }
  return { ok: true, value: ended };
}

/**
 * The sessions the app ended in this window, each with when: shown ended at once, before the
 * registry is read again. Kept only while the listing still holds a live hold that started before
 * the end (the one the app ended, not yet re-read); a hold started after it — a *Resume here* — is
 * the session live again.
 */
export type AppEnded = ReadonlyMap<string, number>;

/** `rows` with each session the app ended (`ended`) shown as ended: not live, ended when the app ended it. */
export function withAppEnded(rows: readonly SessionRow[], ended: AppEnded): SessionRow[] {
  if (ended.size === 0) return [...rows];
  return rows.map((r) => {
    const at = ended.get(r.session);
    if (at === undefined || !r.live) return r;
    // A process seen starting after the end is the session resumed: it is live.
    const resumed = r.holders.some((h) => h.endedAt === null && h.startedAt !== null && h.startedAt > at);
    if (resumed) return r;
    return { ...r, live: false, endedAt: at, endReason: "ended_here", notify: null, needsInput: false };
  });
}
