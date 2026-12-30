import { useSyncExternalStore } from "react";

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
    // Storage unavailable: a design opens at the default measure next time.
  }
}

// One choice for the window: every view that reads a design (the Document view, a design waiting on
// you) shows the same measure, and a pick in one moves the other at once.
const listeners = new Set<() => void>();
let current: Measure | undefined;

function read(): Measure {
  current ??= loadMeasure();
  return current;
}

function pick(m: Measure): void {
  saveMeasure(m);
  current = m;
  for (const l of listeners) l();
}

function subscribe(l: () => void): () => void {
  listeners.add(l);
  return () => listeners.delete(l);
}

/** The reading measure: restored at open, saved the moment it is picked, the same in every view. */
export function useMeasure(): { readonly measure: Measure; readonly setMeasure: (m: Measure) => void } {
  const measure = useSyncExternalStore(subscribe, read, () => DEFAULT_MEASURE);
  return { measure, setMeasure: pick };
}
