import { useCallback, useState } from "react";

import { DEFAULT_MEASURE, MEASURE_KEY, parseMeasure, type Measure } from "./measure";

function loadMeasure(): Measure {
  try {
    return parseMeasure(window.localStorage.getItem(MEASURE_KEY));
  } catch {
    return DEFAULT_MEASURE;
  }
}

function saveMeasure(measure: Measure): void {
  try {
    window.localStorage.setItem(MEASURE_KEY, measure);
  } catch {
    // Storage unavailable: the Document view opens at the default measure next time.
  }
}

/** The Document view's reading measure: restored at open, saved the moment it is picked. */
export function useMeasure(): { readonly measure: Measure; readonly setMeasure: (m: Measure) => void } {
  const [measure, setState] = useState<Measure>(loadMeasure);
  const setMeasure = useCallback((m: Measure) => {
    saveMeasure(m);
    setState(m);
  }, []);
  return { measure, setMeasure };
}
