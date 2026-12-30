//! *Jump* from a session (the Sessions tab design): to a passage in its design, or to a task in its
//! design's Tasks pane. A task with no design — no plan step places it — opens on the timeline
//! instead, the one other place a task is shown. Each is a jump through `navigation.ts`, so the top
//! bar's *Back* returns to the session it left.

import { useCallback } from "react";

import { decodeTaskDetail, planOps, type ArgvJump } from "@jkb/core";

import { morphKeys } from "../morph/plan";
import { useNavigation } from "../navigation";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/**
 * The `data-morph` keys of a Jump to `to` (the link morph): the passage's mark, falling back to its
 * design's title; or the task's title.
 */
export function jumpMorph(to: ArgvJump | undefined): string | undefined {
  if (to === undefined) return undefined;
  return to.kind === "span" ? morphKeys(to.span, to.design) : morphKeys(to.task);
}

/** Where a task opens: its design's Tasks pane, or the timeline when no design holds it. */
export type TaskTarget = { readonly kind: "design"; readonly design: string } | { readonly kind: "timeline" };

/** Where task `uid` opens, from what `task.show` says of its place. */
export async function taskTarget(uid: string): Promise<TaskTarget> {
  const shown = decodeTaskDetail(await op(planOps.show(uid)));
  return shown.ok && shown.value.design !== null ? { kind: "design", design: shown.value.design } : { kind: "timeline" };
}

/**
 * Jumps from a session: each returns once the move is asked for. The session is not passed on: the
 * Sessions tab reports where it is (`Navigation.here`), which is what *Back* returns to. The
 * argument is accepted, and ignored, for the callers that name it.
 */
export function useJump(_from?: string): {
  readonly jump: (to: ArgvJump) => Promise<void>;
  readonly openTask: (uid: string) => Promise<void>;
} {
  const nav = useNavigation();
  const openTask = useCallback(
    async (uid: string) => {
      const target = await taskTarget(uid);
      if (target.kind === "design") nav.openDesign(target.design, { task: uid });
      else nav.openTimeline("task", uid);
    },
    [nav],
  );
  const jump = useCallback(
    async (to: ArgvJump) => {
      if (to.kind === "span") nav.openDesign(to.design, { span: to.span });
      else await openTask(to.task);
    },
    [nav, openTask],
  );
  return { jump, openTask };
}
