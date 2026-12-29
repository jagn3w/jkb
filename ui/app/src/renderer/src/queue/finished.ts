//! What each Tasks view leaves out while finished work is hidden (`finished.ts`), and how many: every
//! "finished" here is jkb's word on its answer (a step's `finished`, a card's settled column, a plan
//! entry's `facts.finished`, the board's `finished_plans`). Nothing here decides one from a status.

import { isTerminal, visibleTasks, type Board, type PlanStep, type QueueView, type StepRef, type TaskLine } from "@jkb/core";

/** One step of an expanded queue plan as drawn: the step, and its task rows. */
export interface ShownStep {
  readonly step: PlanStep;
  readonly lines: readonly TaskLine[];
}

/**
 * The steps of an expanded queue plan as drawn. Shown: every step and every task, as listed. Hidden:
 * no finished step, and no done or cancelled task of a live step — except a finished parent of an
 * open subtask, kept muted so the subtask sits under it (`visibleTasks`). An empty step is not
 * finished, so it stays.
 */
export function stepsShown(steps: readonly PlanStep[], show: boolean): readonly ShownStep[] {
  if (show) return steps.map((step) => ({ step, lines: step.tasks.map((task) => ({ task, muted: false })) }));
  return steps.filter((s) => s.finished !== true).map((step) => ({ step, lines: visibleTasks(step.tasks, (t) => !isTerminal(t.status)) }));
}

/** How many done or cancelled tasks the queue's plans hold: the Queue view's "Show finished (N)". */
export function queueFinished(view: QueueView): number {
  return view.entries.reduce((n, e) => n + (e.kind === "plan" ? (e.facts?.finished ?? 0) : 0), 0);
}

/** What a board answer leaves out while finished work is hidden. */
export interface FinishedHidden {
  /** The finished tasks that match the filters: the button's N. */
  readonly tasks: number;
  /** The plans whose every step is finished, left out of the Plans view. */
  readonly plans: number;
  /** The finished steps of the plans drawn. */
  readonly steps: number;
}

/** How much finished work `board` holds back: its settled counts, its left-out plans, its finished steps. */
export function finishedHidden(board: Board): FinishedHidden {
  return {
    tasks: board.settled_counts.landed + board.settled_counts.cancelled,
    plans: board.finished_plans ?? 0,
    steps: board.plans.reduce((n, p) => n + p.steps.filter((s) => s.finished === true).length, 0),
  };
}

/** A plan's steps as the Plans view draws them: every one when shown, else only those not finished. */
export function planStepsShown(steps: readonly StepRef[], show: boolean): readonly StepRef[] {
  return show ? steps : steps.filter((s) => s.finished !== true);
}
