//! Where a task or a plan stands, drawn the same on every view: a task's mark (being worked on now,
//! claimed, waiting) and a plan's counts, each explaining itself on hover with who and since when.

import type { PlanWork, WorkState } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { planCountsWords, STATE_MARK, workFacts } from "./workState";

/** A task's work state as a mark; nothing when jkb sent none (an older daemon). */
export function WorkMark({ work, now }: { readonly work: WorkState | null; readonly now: number }): React.JSX.Element | null {
  if (work === null) return null;
  const ended = work.state === "claimed" && work.holder_ended;
  return (
    <Explained text={EXPLAIN.workState.of(workFacts(work, now))} className="work-mark" data={{ "data-state": work.state, "data-ended": ended ? "true" : undefined }}>
      {STATE_MARK[work.state]}
      {ended ? " (session ended)" : ""}
    </Explained>
  );
}

/** A plan's counts by state; nothing when jkb sent none. */
export function PlanWorkMark({ work }: { readonly work: PlanWork | null }): React.JSX.Element | null {
  if (work === null) return null;
  return (
    <Explained text={EXPLAIN.workState.plan(work.active, work.claimed, work.waiting)} className="work-mark" data={{ "data-state": work.active > 0 ? "active" : work.claimed > 0 ? "claimed" : "waiting" }}>
      {planCountsWords(work)}
    </Explained>
  );
}
