//! A session's *Work autonomously* switch (a field of its Settings page), in words: whether it can be
//! used, what its state says on the header line, and the idle time it takes. Rust decides every fact
//! (`session.autonomy`'s `watch`, carried on each summary card); this only spells them.

import { AUTONOMY_IDLE_MAX, AUTONOMY_IDLE_MIN, type AutonomyWatch } from "@jkb/core";

import { EXPLAIN } from "../explain";

/**
 * Why the switch cannot be used now, or `undefined` when it can: no summary read yet, a session with
 * no inbox jkb can post to (a host session, or one not running) while it is off, or no way to call
 * the op. A switch that is on can always be switched off.
 */
export function autonomyDisabled(watch: AutonomyWatch | null, canCall: boolean): string | undefined {
  if (!canCall) return "Switching this needs jkb serve.";
  if (watch === null) return "This jkb serve is older than the app: it has no Work autonomously.";
  if (!watch.on && !watch.inbox) return EXPLAIN.sessions.autonomyNoInbox;
  return undefined;
}

/** The header line's words for a switch that is on: reminded N minutes ago, or working autonomously. */
export function autonomyWords(watch: AutonomyWatch, nowMs: number): string {
  if (watch.state === "nudged" && watch.last_nudge_ms !== null) {
    const min = Math.max(0, Math.floor((nowMs - watch.last_nudge_ms) / 60_000));
    return `autonomous · reminded ${min} min ago`;
  }
  return "autonomous";
}

/** An idle time the operator typed, held to 5 to 240 whole minutes. */
export function clampIdle(min: number): number {
  if (!Number.isFinite(min)) return AUTONOMY_IDLE_MIN;
  return Math.min(AUTONOMY_IDLE_MAX, Math.max(AUTONOMY_IDLE_MIN, Math.round(min)));
}
