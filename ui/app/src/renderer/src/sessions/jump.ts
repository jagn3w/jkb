//! *Jump* from a session (the Sessions tab design): to a passage in its design, or to a task in its
//! design's Tasks pane, each with *← Back to session*. A task with no design — no plan step places it
//! — opens on the timeline instead, the one other place a task is shown.

import { useCallback } from "react";

import { decodeTaskDetail, planOps, type ArgvJump } from "@jkb/core";

import { useNavigation } from "../navigation";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/** Where a task opens: its design's Tasks pane, or the timeline when no design holds it. */
export type TaskTarget = { readonly kind: "design"; readonly design: string } | { readonly kind: "timeline" };

/** Where task `uid` opens, from what `task.show` says of its place. */
export async function taskTarget(uid: string): Promise<TaskTarget> {
  const shown = decodeTaskDetail(await op(planOps.show(uid)));
  return shown.ok && shown.value.design !== null ? { kind: "design", design: shown.value.design } : { kind: "timeline" };
}

/** Jumps from `session`: each returns once the move is asked for. */
export function useJump(session: string | undefined): {
  readonly jump: (to: ArgvJump) => Promise<void>;
  readonly openTask: (uid: string) => Promise<void>;
} {
  const nav = useNavigation();
  const openTask = useCallback(
    async (uid: string) => {
      const target = await taskTarget(uid);
      if (target.kind === "design") nav.openDesign(target.design, session === undefined ? { task: uid } : { task: uid, back: session });
      else nav.openTimeline("task", uid);
    },
    [nav, session],
  );
  const jump = useCallback(
    async (to: ArgvJump) => {
      if (to.kind === "span") nav.openDesign(to.design, session === undefined ? { span: to.span } : { span: to.span, back: session });
      else await openTask(to.task);
    },
    [nav, session, openTask],
  );
  return { jump, openTask };
}
