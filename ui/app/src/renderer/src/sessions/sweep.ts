//! *Check again* (the Sessions tab design, "A dead session is proved ended, so Resume appears without
//! waiting"): ask main for the container's session sweep, then re-read the registry. A session the
//! sweep proved ended is then Ended, with *Resume here*; one it could not judge stays *Live elsewhere*,
//! and the area says why. Kept apart from React so it is tested without a window.

import type { Outcome } from "@jkb/core";

import type { SweepAnswer } from "../../../shared/bridge";
import type { Holders } from "./data";

/** What *Check again* says when the session is still held live after a sweep that finished. */
export const STILL_LIVE_NOTE =
  "Still live: the sweep could not prove its process gone. It may be running, or recorded with no process or from another container, which no sweep here can judge.";

/** What *Check again* says when the sweep ended one of the session's processes and another still holds it. */
export const ANOTHER_PROCESS_NOTE = "The sweep ended one of its processes, but another still holds it live.";

/** What the re-read found for the session: whether it is still live, or why it could not be read. */
export type Reread = { readonly ok: true; readonly live: boolean } | { readonly ok: false; readonly error: string };

/** What a registry listing (`loadHolders`) says of `session`: live while any of its rows is. */
export function registryReread(session: string): (listing: Outcome<Holders>) => Reread {
  return (listing) =>
    listing.ok
      ? { ok: true, live: listing.value.holders.some((h) => h.session === session && h.endedAt === null) }
      : { ok: false, error: listing.error.message };
}

/**
 * Sweep, THEN re-read — never the other way round, or the read would miss what the sweep ended — and
 * say what the operator should know. Nothing when the re-read shows the session no longer live (it is
 * Ended). When the re-read failed, that, and never "still live", which nobody read: with whether the
 * sweep's own answer names the session as ended. The re-read happens even when the sweep failed: a
 * sweep that stopped part-way may still have ended this one, and a re-read is what the area is drawn
 * from.
 */
export async function checkAgain<R>(
  session: string,
  sweep: () => Promise<SweepAnswer>,
  reread: () => Promise<R>,
  found: (reread: R) => Reread,
): Promise<{ readonly reread: R; readonly notice: string | undefined }> {
  let answer: SweepAnswer;
  try {
    answer = await sweep();
  } catch (e) {
    answer = { ok: false, error: e instanceof Error ? e.message : String(e) };
  }
  const after = await reread();
  const now = found(after);
  const endedBySweep = answer.ended?.includes(session) === true;
  if (!now.ok) {
    return {
      reread: after,
      notice: endedBySweep
        ? `The sweep ended this session, but the session list could not be re-read: ${now.error}. Refresh to see it ended.`
        : `Checked, but the session list could not be re-read: ${now.error}`,
    };
  }
  if (!now.live) return { reread: after, notice: undefined };
  if (endedBySweep) return { reread: after, notice: ANOTHER_PROCESS_NOTE };
  return { reread: after, notice: answer.ok ? STILL_LIVE_NOTE : `Could not check: ${answer.error}` };
}
