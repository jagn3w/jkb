import type { ClaimedFilter, Facets } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { STATE_FILTERS, STATE_LABEL, type StateFilter } from "./workState";

/** How the Board and List group their cards: by stage (the columns), or by plan step (lanes). */
export type GroupBy = "stage" | "step";

/** The Board and List views' filters: what `task.board` is asked with, beside the tab's repo picker. */
export interface ViewFilter {
  /** A plan's uid; `null` for the tasks under no plan; `undefined` for every plan. */
  readonly plan: string | null | undefined;
  readonly step: string | undefined;
  readonly strategy: string | undefined;
  readonly claimed: ClaimedFilter;
  readonly state: StateFilter;
  readonly groupBy: GroupBy;
}

export const NO_FILTER: ViewFilter = { plan: undefined, step: undefined, strategy: undefined, claimed: "any", state: "all", groupBy: "stage" };

/** The picker value of "no plan", which no plan's uid can be. */
const NO_PLAN = "\u0000none";

/**
 * The filter bar: how to group (by stage or by plan step), plan, step (the chosen plan's only), rules,
 * claim and work-state pickers, filled from the answer's facets — so each offers only what exists, and
 * every option says how many tasks it shows. Whether finished tasks are shown is not a filter: it is
 * the one saved "Show finished" choice in the tab's header (`finished.ts`). `grouping` is false for a
 * view that does not group (Plans).
 */
export function FilterBar({
  facets,
  filter,
  onChange,
  grouping = true,
}: {
  readonly facets: Facets | undefined;
  readonly filter: ViewFilter;
  readonly onChange: (f: ViewFilter) => void;
  readonly grouping?: boolean;
}): React.JSX.Element {
  const planValue = filter.plan === undefined ? "" : filter.plan === null ? NO_PLAN : filter.plan;
  const steps = (facets?.steps ?? []).filter((s) => s.plan === filter.plan);
  return (
    <div className="board-filters" role="group" aria-label="Filters">
      {grouping && (
        <span className="view-switch" role="group" aria-label="Group by">
          <Explained text={EXPLAIN.board.groupBy}>Group by</Explained>
          {(["stage", "step"] as const).map((g) => (
            <button
              key={g}
              type="button"
              className="bar-button"
              aria-pressed={filter.groupBy === g}
              data-active={filter.groupBy === g || undefined}
              onClick={() => onChange({ ...filter, groupBy: g })}
              aria-description={g === "stage" ? EXPLAIN.board.groupByStage : EXPLAIN.board.groupBySprint}
            >
              {g === "stage" ? "Stage" : "Sprint"}
            </button>
          ))}
        </span>
      )}
      <label className="picker">
        <Explained text={EXPLAIN.board.filter.plan}>Milestone</Explained>
        <select
          aria-label="Milestone"
          value={planValue}
          disabled={facets === undefined}
          onChange={(e) => {
            const v = e.target.value;
            onChange({ ...filter, plan: v === "" ? undefined : v === NO_PLAN ? null : v, step: undefined });
          }}
        >
          <option value="">Every milestone</option>
          {(facets?.no_plan ?? 0) > 0 && <option value={NO_PLAN}>No milestone ({facets?.no_plan})</option>}
          {(facets?.plans ?? []).map((p) => (
            <option key={p.uid} value={p.uid}>
              {p.title} ({p.count})
            </option>
          ))}
        </select>
      </label>
      {typeof filter.plan === "string" && steps.length > 0 && (
        <label className="picker">
          <Explained text={EXPLAIN.board.filter.step}>Sprint</Explained>
          <select aria-label="Sprint" value={filter.step ?? ""} onChange={(e) => onChange({ ...filter, step: e.target.value === "" ? undefined : e.target.value })}>
            <option value="">Every sprint</option>
            {steps.map((s) => (
              <option key={s.uid} value={s.uid}>
                {s.text} ({s.count})
              </option>
            ))}
          </select>
        </label>
      )}
      <label className="picker">
        <Explained text={EXPLAIN.board.filter.strategy}>Rules</Explained>
        <select
          aria-label="Rules"
          value={filter.strategy ?? ""}
          disabled={facets === undefined}
          onChange={(e) => onChange({ ...filter, strategy: e.target.value === "" ? undefined : e.target.value })}
        >
          <option value="">Any rules</option>
          {(facets?.strategies ?? []).map((s) => (
            <option key={s.name} value={s.name}>
              {s.name} ({s.count})
            </option>
          ))}
        </select>
      </label>
      <label className="picker">
        <Explained text={EXPLAIN.board.filter.claimed}>Taken</Explained>
        <select aria-label="Taken" value={filter.claimed} onChange={(e) => onChange({ ...filter, claimed: e.target.value as ClaimedFilter })}>
          <option value="any">Anyone's</option>
          <option value="claimed">Taken ({facets?.claimed ?? 0})</option>
          <option value="unclaimed">Not taken ({facets?.unclaimed ?? 0})</option>
        </select>
      </label>
      <label className="picker">
        <Explained text={EXPLAIN.queue.stateFilter}>Show</Explained>
        <select aria-label="Show" value={filter.state} onChange={(e) => onChange({ ...filter, state: e.target.value as StateFilter })}>
          {STATE_FILTERS.map((f) => (
            <option key={f} value={f}>
              {STATE_LABEL[f]}
            </option>
          ))}
        </select>
      </label>
    </div>
  );
}
