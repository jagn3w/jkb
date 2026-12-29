import { useState } from "react";

import { planProgress, sprintSize, strategyLabel, strategyName, strategyOption, type ExecPlan, type PlanStep, type PlanTask } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { useNavigation } from "../navigation";
import type { Plans } from "./usePlans";

function StepSpans({ spans }: { readonly spans: ExecPlan["steps"][number]["spans"] }): React.JSX.Element | null {
  if (spans.length === 0) return null;
  return (
    <ul className="step-spans" aria-label="Staged spans">
      {spans.map((s) => (
        <li key={s.uid} data-state={s.state}>
          <Explained text={EXPLAIN.design.spanState[s.state]}>{s.text.length > 80 ? `${s.text.slice(0, 79)}…` : s.text}</Explained>
        </li>
      ))}
    </ul>
  );
}

/**
 * A task in a list: its status, title and claim; choosing it opens it in the Tasks tab. A review
 * finding drawn under the task it was found in (`nestFindings`) is marked and indented one step by
 * its class, never by `depth`, so it never reads as a subtask.
 */
export function TaskRow({
  task,
  selected,
  onSelect,
  muted = false,
  finding,
  from,
}: {
  readonly task: PlanTask;
  readonly selected: boolean;
  readonly onSelect: (uid: string) => void;
  /** Drawn only as the parent of a row below it (`visibleTasks`). */
  readonly muted?: boolean;
  /** The uid of the task listed above that this review finding was found in. */
  readonly finding?: string;
  /** For a finding whose origin is listed elsewhere: that origin's title. */
  readonly from?: string;
}): React.JSX.Element {
  return (
    <li data-muted={muted || undefined} className={finding !== undefined ? "task-finding" : undefined}>
      <button
        type="button"
        className="plan-task"
        aria-pressed={selected}
        style={{ paddingLeft: `calc(var(--space-2) + ${task.depth} * var(--space-3))` }}
        onClick={() => onSelect(task.uid)}
        data-finding-of={finding}
        data-morph={task.uid}
      >
        {finding !== undefined && (
          <Explained text={EXPLAIN.design.finding} focusable={false}>
            <span className="finding-marker" aria-label="review finding">
              review finding
            </span>
          </Explained>
        )}
        <Explained text={EXPLAIN.design.taskStatus} focusable={false}>
          <span className="task-status" data-status={task.status ?? "unknown"}>
            {task.status ?? "?"}
          </span>
        </Explained>
        {muted ? (
          <Explained text={EXPLAIN.design.dimmedParent} focusable={false} className="task-title" data={{ "data-morph-box": "" }}>
            {task.title}
          </Explained>
        ) : (
          <span className="task-title" data-morph-box>
            {task.title}
          </span>
        )}
        {from !== undefined && <span className="task-from muted">from {from}</span>}
        {task.claimed_by !== null && (
          <Explained text={EXPLAIN.design.claimed} focusable={false}>
            <span className="task-claim">claimed</span>
          </Explained>
        )}
      </button>
    </li>
  );
}

/** A sprint's size against the cap: "N of 10 open", marked full at the cap; "N open" for a triage
 *  sprint; nothing from a daemon too old to say. Exported for the Tasks view's sprint rows. */
export function SprintSize({ step }: { readonly step: PlanStep }): React.JSX.Element | null {
  const size = sprintSize(step);
  if (size === undefined) return null;
  return (
    <Explained text={EXPLAIN.design.sprintSize(size.open, size.cap)} focusable={false}>
      <span className="sprint-size" data-full={size.full || undefined}>
        {size.cap === null ? `${size.open} open` : `${size.open} of ${size.cap} open`}
      </span>
    </Explained>
  );
}

/** A sprint's heading words: its text, after its place in the milestone ("sprint 2.") unless it is
 *  the milestone's only one, where an ordinal says nothing. */
export function sprintLabel(step: PlanStep, index: number, count: number): string {
  return count === 1 ? step.text : `sprint ${index + 1}. ${step.text}`;
}

function PlanCard({
  plan,
  selectedTask,
  onSelect,
  onPlay,
  busy,
}: {
  readonly plan: ExecPlan;
  readonly selectedTask: string | undefined;
  readonly onSelect: (uid: string) => void;
  readonly onPlay?: (plan: ExecPlan) => void;
  readonly busy: boolean;
}): React.JSX.Element {
  const nav = useNavigation();
  return (
    <article className="plan-card" data-archived={plan.archived}>
      <header>
        <h3>
          <Explained text={EXPLAIN.design.milestone} focusable={false}>
            {plan.title}
          </Explained>
        </h3>
        <Explained text={EXPLAIN.design.milestoneProgress} className="muted milestone-progress">
          {planProgress(plan)}
        </Explained>
        <button type="button" className="link" data-leaves onClick={() => nav.openTimeline("plan", plan.uid)} aria-description={EXPLAIN.design.planTimeline}>
          Timeline
        </button>
        {onPlay !== undefined && (
          <button type="button" className="bar-button play-button" disabled={busy} onClick={() => onPlay(plan)}>
            ▶ Play
          </button>
        )}
      </header>
      {plan.steps.length === 0 ? (
        <p className="muted plan-hint">
          No sprints — <code>jkb design milestone sprint {plan.uid} &lt;text&gt;</code>
        </p>
      ) : (
        <ol className="plan-steps" data-single={plan.steps.length === 1 || undefined}>
          {plan.steps.map((step, i) => (
            <li key={step.uid}>
              <div className="step-text">
                <Explained text={EXPLAIN.design.sprint} focusable={false}>
                  {sprintLabel(step, i, plan.steps.length)}
                </Explained>
                <SprintSize step={step} />
              </div>
              <StepSpans spans={step.spans} />
              {step.tasks.length === 0 ? (
                <p className="muted plan-hint">No tasks yet.</p>
              ) : (
                <ul className="plan-tasks">
                  {step.tasks.map((t) => (
                    <TaskRow key={t.uid} task={t} selected={t.uid === selectedTask} onSelect={onSelect} />
                  ))}
                </ul>
              )}
            </li>
          ))}
        </ol>
      )}
    </article>
  );
}

/** The strategy a *Play* pins its tasks to, shared by the Plans and Tasks tabs. */
export function StrategyPicker({ plans }: { readonly plans: Plans }): React.JSX.Element {
  const { strategies, strategy, setStrategy } = plans;
  return (
    <label className="picker">
      <Explained text={EXPLAIN.design.strategyPicker}>Strategy</Explained>
      <select
        value={strategy ?? ""}
        disabled={strategies === undefined}
        onChange={(e) => setStrategy(e.target.value === "" ? undefined : e.target.value)}
        aria-label="Strategy"
      >
        <option value="">
          Each task's own{strategies === undefined ? "" : ` (default ${strategyLabel(strategies.default)})`}
        </option>
        {(strategies?.strategies ?? []).map((s) => (
          <option key={s.name} value={strategyName(s.name)}>
            {strategyOption(s, strategies?.default ?? "")}
          </option>
        ))}
      </select>
    </label>
  );
}

/**
 * The Milestones view (D53.6, formerly Plans): the design's live milestones (jkb's execution plans),
 * their sprints (jkb's steps) with each one's size against the cap, the spans staged into each and
 * the tasks under it, with *Play*, and the archived milestones in a history drawer. Choosing a task
 * opens it in the Tasks tab.
 */
export function PlansView({
  design,
  plans,
  onOpenTask,
}: {
  readonly design: string;
  readonly plans: Plans;
  readonly onOpenTask: (uid: string) => void;
}): React.JSX.Element {
  const [history, setHistory] = useState(false);
  const { listing, live, archived, busy } = plans;
  return (
    <section className="view plans-view" aria-label="Milestones">
      <header className="pane-bar">
        <h2>
          <Explained text={EXPLAIN.design.milestones}>Milestones</Explained>
        </h2>
        <span className="spacer" />
        <StrategyPicker plans={plans} />
        <button type="button" className="bar-button" onClick={() => void plans.load()} aria-label="Refresh milestones">
          ↻
        </button>
      </header>
      <div className="view-body">
        {listing.kind === "failed" ? (
          <p className="muted plan-hint">Cannot list milestones: {listing.message}</p>
        ) : listing.kind === "loading" ? (
          <p className="muted plan-hint">Loading milestones…</p>
        ) : live.length === 0 ? (
          <p className="muted plan-hint">
            No live milestones. Create one with{" "}
            <code>jkb design milestone create {design} &lt;title&gt; --sprint &lt;text&gt;</code>.
          </p>
        ) : (
          live.map((p) => (
            <PlanCard
              key={p.uid}
              plan={p}
              selectedTask={undefined}
              onSelect={onOpenTask}
              busy={busy}
              onPlay={(plan) => void plans.play("plan", plan.uid)}
            />
          ))
        )}
        <footer className="history">
          <button
            type="button"
            className="bar-button"
            aria-expanded={history}
            disabled={archived.length === 0}
            onClick={() => setHistory((h) => !h)}
          >
            History · {archived.length} archived
          </button>
          {history && archived.length > 0 && (
            <div className="history-drawer" aria-label="Archived milestones">
              {archived.map((p) => (
                <PlanCard key={p.uid} plan={p} selectedTask={undefined} onSelect={onOpenTask} busy={busy} />
              ))}
            </div>
          )}
        </footer>
      </div>
    </section>
  );
}
