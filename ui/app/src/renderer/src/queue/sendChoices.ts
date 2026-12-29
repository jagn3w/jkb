//! Send to's picker, without a window: which sessions it lists and what it says of each — its name,
//! its repository, what it holds now, and whether it is busy — from `session.summary`'s cards. jkb
//! decides whether a send is allowed (`session.send` refuses another repository, a session that is not
//! running, work another session is on); this only orders and words the choices.

import { sessionLabel, type SessionCard } from "@jkb/core";

/** One session the picker offers. */
export interface SendChoice {
  readonly session: string;
  readonly name: string;
  readonly repo: string | null;
  /** The titles of what it holds now. */
  readonly holds: readonly string[];
  /** How many of its agents are running now (its main agent's tool call included). */
  readonly running: number;
  /** In another repository than the work: offered, but jkb will refuse it, so it says so. */
  readonly otherRepo: boolean;
  /**
   * jkb records no single repository for it (its tasks name none, or more than one): offered, but
   * jkb refuses a send to it, so it says so. The same reading as `session.send`'s, since the cards are read with
   * no checkout's repository.
   */
  readonly unknownRepo: boolean;
}

/**
 * The running sessions, those jkb will send this work to first (in its repository), then the
 * busiest, then by name. A
 * session not running is left out: jkb refuses a send to it.
 */
export function sendChoices(cards: readonly SessionCard[], repo: string | null, time: (ms: number) => string): readonly SendChoice[] {
  return cards
    .filter((c) => c.summary.state === "live")
    .map((c) => ({
      session: c.summary.session,
      name: sessionLabel(c, time),
      repo: c.repo,
      holds: c.holds.filter((h) => h.claimed && !h.earlier).map((h) => h.title),
      running: c.agents.filter((a) => a.ended_ms === null && (a.agent_id !== null || a.live)).length,
      otherRepo: repo !== null && c.repo !== null && c.repo !== repo,
      unknownRepo: c.repo === null,
    }))
    .sort((a, b) => refused(a) - refused(b) || b.running - a.running || a.name.localeCompare(b.name));
}

/** Whether jkb will refuse a send to `c`, as a sort key: those it takes come first. */
function refused(c: SendChoice): number {
  return Number(c.otherRepo || c.unknownRepo);
}

/** What a choice says of itself, short: "jkb · holds 2 · busy (1 running)", or "no single repository · …". */
export function choiceWords(c: SendChoice): string {
  const parts: string[] = [];
  parts.push(c.repo ?? "no single repository");
  parts.push(c.holds.length === 0 ? "holds nothing" : `holds ${c.holds.length}`);
  parts.push(c.running === 0 ? "idle" : `busy (${c.running} running)`);
  return parts.join(" · ");
}
