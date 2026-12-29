//! Running one of the Container tab's actions (D53.8), minus React: the confirmation, the re-attach
//! record, and the headless run main starts — with one action at a time, from the click until its run
//! ends — and the tab's rows as main's events move them.
//
// Pure apart from what is injected, so the order, the gate and the rows are tested without a window.
// The run itself is main's (`containerRuns.ts`): headless, on the path run requests use, with no
// terminal (the integrated terminal design, "The drawer is gone: shells have their own tab, and
// Container actions run headless").

import { CONTAINER_ACTIONS, type ContainerAction, type ContainerResult } from "@jkb/core";

import type { ContainerRunEvent, ContainerRunView } from "../../../shared/containerRun";

/** What running an action reaches outside itself. */
export interface ActionRunDeps {
  confirm(message: string): boolean;
  /** Called before the run starts: the re-attach record, for an action that tears down. */
  beforeRun(action: ContainerAction): Promise<void>;
  /** Ask main to run it headless (`window.jkb.container.run`): its row, or why it did not start. */
  start(action: ContainerAction): Promise<ContainerResult<ContainerRunView>>;
  notice(message: string | undefined): void;
}

/**
 * One action at a time. Taken SYNCHRONOUSLY, before the first await: the tab's `running` state is set
 * only after main has answered and the sessions were read, so a second click on Build in between saw
 * nothing running and started a second run.sh against the same container, whose end then went
 * unnoticed (review s8 round 2). Held from the click until the tab releases it when the run ends;
 * released at once by every path that starts nothing.
 */
export class ActionGate {
  private held = false;

  get busy(): boolean {
    return this.held;
  }

  take(): boolean {
    if (this.held) return false;
    this.held = true;
    return true;
  }

  release(): void {
    this.held = false;
  }
}

/**
 * Run `action`: its row once main started it (or it failed to start, which is a row too), or
 * `undefined` when nothing was asked of main (busy, declined) or main refused (no kit, another action
 * running).
 */
export async function runAction(action: ContainerAction, gate: ActionGate, deps: ActionRunDeps): Promise<ContainerRunView | undefined> {
  const spec = CONTAINER_ACTIONS.find((a) => a.id === action);
  if (spec === undefined || !gate.take()) return undefined;
  let running = false;
  try {
    if (spec.ends && !deps.confirm(`${spec.label} the container? ${spec.summary}`)) return undefined;
    deps.notice(undefined);
    await deps.beforeRun(action);
    const answer = await deps.start(action);
    if (!answer.ok) {
      deps.notice(answer.error);
      return undefined;
    }
    running = answer.value.endedAt === null;
    return answer.value;
  } finally {
    if (!running) gate.release();
  }
}

/** How many rows the tab shows: as many as main keeps. */
export const ROWS_SHOWN = 10;

/**
 * The rows after a main event: a run's row replaces the one with its id, or goes on top when it is
 * new (newest first). Output moves no row.
 */
export function withRunEvent(rows: readonly ContainerRunView[], event: ContainerRunEvent): readonly ContainerRunView[] {
  if (event.kind !== "run") return rows;
  const at = rows.findIndex((r) => r.id === event.run.id);
  if (at < 0) return [event.run, ...rows].slice(0, ROWS_SHOWN);
  return rows.map((r, i) => (i === at ? event.run : r));
}

/** Whether `id`'s run has ended, as `rows` say: what releases the gate and re-reads the status. */
export function hasEnded(rows: readonly ContainerRunView[], id: number): boolean {
  const run = rows.find((r) => r.id === id);
  return run !== undefined && run.endedAt !== null;
}
