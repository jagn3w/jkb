import { failedRun, inProgress, type ContainerNeed } from "./containerNeeds";

/**
 * The container's needs-you mark, as both the Setup tab and its Container section draw it: cyan while
 * it is being built, red when the last Build or Verify failed, and the waiting-for-you yellow
 * otherwise. Its explanation is the caller's, which wraps it.
 */
export function NeedDot({ id, need }: { readonly id: string; readonly need: ContainerNeed }): React.JSX.Element {
  const building = inProgress(need);
  return (
    <span
      id={id}
      className={building ? "needs-dot needs-dot-progress" : "needs-dot"}
      data-tone={failedRun(need) ? "failed" : undefined}
      aria-hidden="true"
      aria-label={building ? "The container is being built" : "The container needs you"}
    />
  );
}
