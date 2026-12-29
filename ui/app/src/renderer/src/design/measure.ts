//! The Document view's reading measure (operator-approved, 2026-12-24): how wide a line of prose may
//! run, one of three presets the operator picks, kept per window like the sidebar's width. Code blocks
//! and tables are never held to it. Pure, so the tests read the same answers as the tab.

/** The presets, in the order the control shows them. */
export type Measure = "narrow" | "wide" | "full";

export const MEASURES: readonly Measure[] = ["narrow", "wide", "full"];

/** Wide: the measure a design opens at until the operator picks another. */
export const DEFAULT_MEASURE: Measure = "wide";

/** The longest a prose line may be: a CSS length for `--design-measure`. Full is the editor's width. */
export function measureLength(m: Measure): string {
  switch (m) {
    case "narrow":
      return "80ch";
    case "wide":
      return "100ch";
    case "full":
      return "100%";
  }
}

/** Where the chosen measure is kept, and how it reads back: a missing or unknown one is the default. */
export const MEASURE_KEY = "jkb.app.design.measure";

export function parseMeasure(stored: string | null): Measure {
  return MEASURES.find((m) => m === stored) ?? DEFAULT_MEASURE;
}

/**
 * Whether the thread margin collapses to its bar: only when it has nothing to show, no card shown
 * and no comment being started.
 */
export function marginCollapsed(shownCount: number, drafting: boolean): boolean {
  return shownCount === 0 && !drafting;
}
