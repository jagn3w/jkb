//! How a recorded pull request number is shown: `PR #5`, or — for a number recorded before the
//! repository moved to a new GitHub repository, whose numbers start again at 1 — `PR #5 (old
//! repository)`, explained on hover and never a link (the forge-epoch design: no surface prints a bare
//! old number a reader would follow into the new repository). Every pane that shows a task's recorded
//! pull request draws it with this, so none can forget the mark.

import { Explained } from "./Explained";
import { EXPLAIN } from "./explain";

export function PrLabel({ pr, oldRepository }: { readonly pr: number; readonly oldRepository: boolean }) {
  if (!oldRepository) return <>PR #{pr}</>;
  return <Explained text={EXPLAIN.design.oldRepositoryPr(pr)}>PR #{pr} (old repository)</Explained>;
}
