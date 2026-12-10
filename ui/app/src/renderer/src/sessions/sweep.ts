//! *Check again* (the Sessions tab design, "A dead session is proved ended, so Resume appears without
//! waiting"): ask main for the container's session sweep, then re-read the registry. A session the
//! sweep proved ended is then Ended, with *Resume here*; one it could not judge stays *Live elsewhere*,
//! and the area says why. Kept apart from React so it is tested without a window.

import type { SweepAnswer } from "../../../shared/bridge";

/** What *Check again* says when the session is still held live after a sweep that finished. */
export const STILL_LIVE_NOTE =
  "Still live: the sweep could not prove its process gone. It may be running, or recorded with no process or from another container, which no sweep here can judge.";

/**
 * Sweep, THEN re-read — never the other way round, or the read would miss what the sweep ended — and
 * say what the operator should know: nothing when the re-read shows the session no longer live (it
 * is Ended), else why it still is. The re-read happens even when the sweep failed: a sweep that
 * stopped part-way may still have ended this one, and a re-read is what the area is drawn from.
 */
export async function checkAgain<R>(
  sweep: () => Promise<SweepAnswer>,
  reread: () => Promise<R>,
  stillLive: (reread: R) => boolean,
): Promise<{ readonly reread: R; readonly notice: string | undefined }> {
  let answer: SweepAnswer;
  try {
    answer = await sweep();
  } catch (e) {
    answer = { ok: false, error: e instanceof Error ? e.message : String(e) };
  }
  const after = await reread();
  if (!stillLive(after)) return { reread: after, notice: undefined };
  return { reread: after, notice: answer.ok ? STILL_LIVE_NOTE : `Could not check: ${answer.error}` };
}
