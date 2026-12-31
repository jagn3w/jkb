//! "Record as landed", the operator's action on work git says is already in trunk: shared by the Work
//! tab's list (a group's built tasks) and the floor (one card).

import { useState } from "react";

import { decodeCloseMerged, decodePrObserved, taskCloseMergedOp, taskPrFactsOp } from "@jkb/core";

import { EXPLAIN } from "../explain";

/**
 * Record `uids` as landed: for each, what its landing history says now (`task.pr_facts`), then
 * `task.close_merged` with the repository's proof (`pr`, `commit`). A task jkb holds back (put back to
 * work meanwhile) says why.
 */
export function RecordLanded({ uids, pr, commit }: { readonly uids: readonly string[]; readonly pr: number | null; readonly commit: string | null }): React.JSX.Element {
  const [state, setState] = useState<{ readonly busy: boolean; readonly said?: string }>({ busy: false });
  const take = async (): Promise<void> => {
    setState({ busy: true });
    const held: string[] = [];
    for (const uid of uids) {
      const facts = decodePrObserved(await window.jkb.op(taskPrFactsOp(uid)));
      if (!facts.ok) {
        setState({ busy: false, said: facts.error.message });
        return;
      }
      const r = decodeCloseMerged(await window.jkb.op(taskCloseMergedOp(uid, facts.value, pr ?? facts.value.pr, commit)));
      if (!r.ok) {
        setState({ busy: false, said: r.error.message });
        return;
      }
      if (r.value !== null) held.push(r.value);
    }
    setState({ busy: false, ...(held.length === 0 ? {} : { said: held.join("; ") }) });
  };
  return (
    <>
      {" "}
      <button type="button" className="bar-button" aria-description={EXPLAIN.work.recordLanded} disabled={state.busy || uids.length === 0} onClick={() => void take()}>
        Record as landed
      </button>
      {state.said !== undefined && <span className="error">{` ${state.said}`}</span>}
    </>
  );
}
