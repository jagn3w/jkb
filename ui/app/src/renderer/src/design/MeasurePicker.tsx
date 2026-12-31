import { EXPLAIN } from "../explain";
import { MEASURES, type Measure } from "./measure";

const MEASURE_LABEL: Record<Measure, string> = { narrow: "Narrow", wide: "Wide", full: "Full" };

/**
 * The reading measure's control: Narrow, Wide or Full. One picker for every view that reads a design
 * (the Design tab's Document view, a design waiting on you), over one stored choice (`useMeasure`).
 */
export function MeasurePicker({ measure, onPick }: { readonly measure: Measure; readonly onPick: (m: Measure) => void }): React.JSX.Element {
  return (
    <div className="segmented measure-picker" role="radiogroup" aria-label="Reading width">
      {MEASURES.map((m) => (
        <button
          key={m}
          type="button"
          role="radio"
          aria-checked={measure === m}
          className="bar-button"
          data-measure={m}
          data-active={measure === m ? "true" : undefined}
          aria-description={EXPLAIN.design.measure[m]}
          onClick={() => onPick(m)}
        >
          {MEASURE_LABEL[m]}
        </button>
      ))}
    </div>
  );
}
