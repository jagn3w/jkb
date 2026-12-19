import type { ClaimedFilter, Facets } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";

/** The Board and List views' filters: what `task.board` is asked with, beside the tab's repo picker. */
export interface ViewFilter {
  /** A plan's uid; `null` for the tasks under no plan; `undefined` for every plan. */
  readonly plan: string | null | undefined;
  readonly step: string | undefined;
  readonly strategy: string | undefined;
  readonly claimed: ClaimedFilter;
  readonly settled: boolean;
}

export const NO_FILTER: ViewFilter = { plan: undefined, step: undefined, strategy: undefined, claimed: "any", settled: false };

/** The picker value of "no plan", which no plan's uid can be. */
const NO_PLAN = "\u0000none";

/**
 * The filter bar: plan, step (the chosen plan's only), rules and claim pickers, filled from the
 * answer's facets — so each offers only what exists, and every option says how many tasks it shows —
 * and whether finished tasks are listed too.
 */
export function FilterBar({
  facets,
  filter,
  onChange,
}: {
  readonly facets: Facets | undefined;
  readonly filter: ViewFilter;
  readonly onChange: (f: ViewFilter) => void;
}): React.JSX.Element {
  const planValue = filter.plan === undefined ? "" : filter.plan === null ? NO_PLAN : filter.plan;
  const steps = (facets?.steps ?? []).filter((s) => s.plan === filter.plan);
  return (
    <div className="board-filters" role="group" aria-label="Filters">
      <label className="picker">
        <Explained text={EXPLAIN.board.filter.plan}>Plan</Explained>
        <select
          aria-label="Plan"
          value={planValue}
          disabled={facets === undefined}
          onChange={(e) => {
            const v = e.target.value;
            onChange({ ...filter, plan: v === "" ? undefined : v === NO_PLAN ? null : v, step: undefined });
          }}
        >
          <option value="">Every plan</option>
          {(facets?.no_plan ?? 0) > 0 && <option value={NO_PLAN}>No plan ({facets?.no_plan})</option>}
          {(facets?.plans ?? []).map((p) => (
            <option key={p.uid} value={p.uid}>
              {p.title} ({p.count})
            </option>
          ))}
        </select>
      </label>
      {typeof filter.plan === "string" && steps.length > 0 && (
        <label className="picker">
          <Explained text={EXPLAIN.board.filter.step}>Step</Explained>
          <select aria-label="Step" value={filter.step ?? ""} onChange={(e) => onChange({ ...filter, step: e.target.value === "" ? undefined : e.target.value })}>
            <option value="">Every step</option>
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
      <label className="picker board-settled">
        <input type="checkbox" checked={filter.settled} onChange={(e) => onChange({ ...filter, settled: e.target.checked })} />
        <Explained text={EXPLAIN.board.filter.settled}>Finished too</Explained>
      </label>
    </div>
  );
}
