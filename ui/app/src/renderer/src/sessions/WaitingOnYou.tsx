import type { Hold } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { useOperatorKinds } from "./pageData";
import { onlyYouKinds } from "./work";

/**
 * "waiting on you", explained on hover: for a design jkb keeps for you (`operator_only`), which of
 * your decisions it touches, in the words the strategies listing serves for each (the window's one
 * read of it), and that no rule of the session can approve it; else what waiting on you means.
 */
export function WaitingOnYou({ hold }: { readonly hold: Pick<Hold, "phase"> & Partial<Pick<Hold, "operator_only">> }): React.JSX.Element {
  const kinds = useOperatorKinds();
  return <Explained text={EXPLAIN.work.youWhy(onlyYouKinds(hold), kinds)}>waiting on you</Explained>;
}
