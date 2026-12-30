//! A jump to a task's arrival in the Design tab's Tasks view (beside `jump.ts`, which opens the
//! design): whether the task the jump names can be shown there, given the design's plans as read so
//! far. Pure, so the rule is tested without a window.

/** What the Tasks view does with a revealed task. */
export type Revealed =
  /** It is listed: the Tasks pane shows it. */
  | { readonly kind: "shown" }
  /** Not yet: the design's plans are still being read. */
  | { readonly kind: "wait" }
  /** The plans are read and it is not among them: say so, never an empty pane. */
  | { readonly kind: "missing" };

/** Whether task `uid` is among `tasks`, the design's listed tasks, once `loaded` says they were read. */
export function revealedTask(tasks: readonly { readonly uid: string }[], uid: string, loaded: boolean): Revealed {
  if (tasks.some((t) => t.uid === uid)) return { kind: "shown" };
  return loaded ? { kind: "missing" } : { kind: "wait" };
}

/** The notice a missing revealed task raises in the Design tab. */
export function notListedNotice(uid: string, design: string): string {
  return `${uid} is not in ${design}'s milestones, so it cannot be shown here.`;
}
