//! The Tasks tab's Plans view: every plan of the repository in the queue's order, each opened into
//! its steps (an empty step too) and each step into its tasks — how far each step has got, how many
//! of its tasks are being worked on, claimed or waiting, and each task's stage and who is on it.
//! While finished work is hidden (`finished.ts`), a finished step is not drawn, and its plan's header
//! says how many were left out; finished plans are not in the answer at all.
//
// Drawn from one `task.board` answer: `Board.plans` names every plan and step, and each card's lane
// says which step it is in. Nothing here derives a stage, a lane or a work state.

import type { Board, Card, PlanOutline, PlanWork, StepRef, Worker } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { PHASE_WORDS } from "../sessions/work";
import { SETTLED } from "./board";
import { RowNotices, sendWorkOf, targetKey, type Execution } from "./Execute";
import { planStepsShown } from "./finished";
import { planBlock } from "./inFlight";
import { WorkMark } from "./WorkMark";
import { planCountsWords } from "./workState";

/** Execute from the Plans view: on a plan, or on one of its steps; and the refusal it last drew. */
export interface PlansExecution {
  readonly execute: (target: { readonly design: string; readonly plan: string; readonly step?: string }) => void;
  readonly ex: Execution;
  /** The repository picked: what Send to's work is in. */
  readonly repo: string;
}

/** A stage in plain words. */
const words = (phase: string): string => PHASE_WORDS[phase] ?? phase.replaceAll("_", " ");

/** The cards of one step, in the answer's order. */
export function stepCards(board: Board, plan: PlanOutline, step: StepRef): readonly Card[] {
  return board.cards.filter((c) => c.lane.kind === "step" && c.lane.plan === plan.uid && c.lane.step === step.uid);
}

/** A step's tasks per stage, in the board's stage order, the finished ones last: the step's progress bar. */
export function stagesOf(board: Board, cards: readonly Card[]): readonly { readonly stage: string; readonly count: number }[] {
  const order = [...board.columns, ...SETTLED];
  return order.map((stage) => ({ stage, count: cards.filter((c) => c.column === stage).length })).filter((s) => s.count > 0);
}

/**
 * A step's unfinished tasks by work state, counted from the cards (each card's state is jkb's), with
 * the live sessions launched on its plan (`PlanOutline.sessions`): a step's launch names its plan, so
 * they are on every step of it.
 */
export function workCounts(cards: readonly Card[], sessions: readonly Worker[] = []): PlanWork {
  const n = (s: string): number => cards.filter((c) => c.work?.state === s).length;
  return { active: n("active"), claimed: n("claimed"), waiting: n("waiting"), who: [], sessions };
}

export function PlansView({
  board,
  showFinished,
  onOpen,
  onMenu,
  execution,
}: {
  readonly board: Board;
  /** The saved "Show finished" choice: off draws no finished step. */
  readonly showFinished: boolean;
  readonly onOpen: (card: Card) => void;
  readonly onMenu: (card: Card) => void;
  readonly execution: PlansExecution | undefined;
}): React.JSX.Element {
  if (board.plans.length === 0) {
    return (
      <p className="muted plan-hint">
        {(board.finished_plans ?? 0) > 0 && !showFinished ? "No milestone here has work still in play: every one is finished." : "No milestones in this repository yet."}
      </p>
    );
  }
  const asked = (key: string): boolean => {
    const r = execution?.ex.refusal;
    return (r !== undefined && targetKey(r.target) === key) || execution?.ex.sendOpen?.key === key;
  };
  const notice = (key: string, what: string) => (execution === undefined ? null : <RowNotices ex={execution.ex} rowKey={key} what={what} />);
  const send = (p: PlanOutline, step?: string) => {
    if (execution === undefined) return;
    const target = step === undefined ? { kind: "plan" as const, design: p.design, plan: p.uid, repo: execution.repo } : { kind: "step" as const, design: p.design, plan: p.uid, step, repo: execution.repo };
    execution.ex.openSend(step ?? p.uid, sendWorkOf(target, step === undefined ? "this milestone" : "this sprint"));
  };
  return (
    <div className="plans-view">
      {board.plans.map((p) => {
        const steps = planStepsShown(p.steps, showFinished);
        const hidden = p.steps.length - steps.length;
        return (
        <section key={p.uid} className="plans-plan" aria-label={p.title}>
          <header className="pane-bar">
            <h2>{p.title}</h2>
            {hidden > 0 && (
              <Explained text={EXPLAIN.finished.stepsHidden(hidden)} className="muted plans-hidden">
                {hidden === 1 ? "1 finished sprint hidden" : `${hidden} finished sprints hidden`}
              </Explained>
            )}
            <span className="spacer" />
            {execution !== undefined && (
              <button
                type="button"
                className="bar-button play-button"
                disabled={execution.ex.busy}
                onClick={() => execution.execute({ design: p.design, plan: p.uid })}
                aria-description={EXPLAIN.execute.hover(EXPLAIN.queue.execute, planBlock(workCounts(p.steps.flatMap((s) => stepCards(board, p, s)), p.sessions)))}
              >
                ▶ Execute
              </button>
            )}
            {execution !== undefined && (
              <button type="button" className="bar-button" onClick={() => send(p)} aria-description={EXPLAIN.sendTo.button}>
                Send to…
              </button>
            )}
          </header>
          {notice(p.uid, "this milestone")}
          {steps.map((s) => {
            const cards = stepCards(board, p, s);
            const stages = stagesOf(board, cards);
            const counts = workCounts(cards, p.sessions);
            return (
              <details key={s.uid} className="plans-step" open={cards.length > 0 || asked(s.uid)}>
                <summary className="plans-step-head">
                  <Explained text={EXPLAIN.design.sprint} focusable={false}>
                    {p.steps.length === 1 ? s.text : `sprint ${s.number}. ${s.text}`}
                  </Explained>
                  <span className="plans-stages" aria-hidden="true">
                    {stages.map((g) => (
                      <span key={g.stage} className="plans-stage" data-stage={g.stage} style={{ flexGrow: g.count }} />
                    ))}
                  </span>
                  <Explained text={EXPLAIN.plans.stages(stages.map((g) => `${g.count} ${words(g.stage)}`))} className="muted">
                    {cards.length === 0 ? "no tasks" : `${cards.length} ${cards.length === 1 ? "task" : "tasks"}`}
                  </Explained>
                  {cards.length > 0 && (
                    <Explained text={EXPLAIN.workState.plan(counts.active, counts.claimed, counts.waiting)} className="work-mark">
                      {planCountsWords(counts)}
                    </Explained>
                  )}
                  {execution !== undefined && cards.length > 0 && (
                    <button
                      type="button"
                      className="bar-button play-button"
                      disabled={execution.ex.busy}
                      onClick={(e) => {
                        e.preventDefault();
                        execution.execute({ design: p.design, plan: p.uid, step: s.uid });
                      }}
                      aria-description={EXPLAIN.execute.hover(EXPLAIN.execute.step, planBlock(counts))}
                    >
                      ▶ Execute
                    </button>
                  )}
                  {execution !== undefined && cards.length > 0 && (
                    <button
                      type="button"
                      className="bar-button"
                      onClick={(e) => {
                        e.preventDefault();
                        send(p, s.uid);
                      }}
                      aria-description={EXPLAIN.sendTo.button}
                    >
                      Send to…
                    </button>
                  )}
                </summary>
                {notice(s.uid, "this sprint")}
                {cards.length > 0 && (
                  <ul className="plans-tasks">
                    {cards.map((c) => (
                      <li
                        key={c.hold.uid}
                        className="plans-task"
                        onContextMenu={(e) => {
                          e.preventDefault();
                          onMenu(c);
                        }}
                      >
                        <button type="button" className="link board-row-title" onClick={() => onOpen(c)} data-morph={c.hold.uid}>
                          <Explained text={EXPLAIN.full.name(c.hold.title)} focusable={false} className="board-row-name">
                            {c.hold.title}
                          </Explained>
                        </button>
                        <Explained text={EXPLAIN.board.stage(c.column)} className="muted">
                          {words(c.column)}
                        </Explained>
                        <WorkMark work={c.work} now={Date.now()} />
                      </li>
                    ))}
                  </ul>
                )}
              </details>
            );
          })}
        </section>
        );
      })}
    </div>
  );
}
