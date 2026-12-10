//! The five tabs, as data: which exist, in what order, and how the keyboard moves between them.
//
// Pure (no React, no DOM), so the shell's navigation rules are tested without a window.

export type TabId = "design" | "workflows" | "container" | "sessions" | "shells";

export interface TabSpec {
  readonly id: TabId;
  readonly label: string;
  /** One line on what the tab is for. */
  readonly summary: string;
  /** The decision in docs/code-factory.md that governs it. */
  readonly decision: string;
}

export const TABS: readonly TabSpec[] = [
  {
    id: "design",
    label: "Design",
    summary: "Designs as live documents: spans, execution plans, tasks and the prompts that worked them.",
    decision: "D53.4–D53.6",
  },
  {
    id: "workflows",
    label: "Workflows",
    summary: "Agent templates and strategies as data, drawn as a graph beside the task lifecycle.",
    decision: "D53.7",
  },
  {
    id: "container",
    label: "Container",
    summary: "Build, verify and manage the dev container through its installed kit.",
    decision: "D53.8",
  },
  {
    id: "sessions",
    label: "Sessions",
    // The Executions tab folded in here (operator, 2026-12-09): a session's run requests are its
    // side panel, and the timeline is reached by its *Timeline* link.
    summary: "Drive one Claude Code session: its terminal, the tasks it holds, its run requests, and who it acts as.",
    decision: "The Sessions tab is the session workspace, and the Executions tab folds into it",
  },
  {
    id: "shells",
    label: "Shells",
    // The bottom drawer's replacement (operator, 2026-12-10): login shells get a tab of their own, so
    // no tab's layout changes height at the bottom.
    summary: "Login shells in the container, or on this machine: New terminal, Shell here and + open one here.",
    decision: "The drawer is gone: shells have their own tab, and Container actions run headless",
  },
];

export const DEFAULT_TAB: TabId = "design";

export function isTabId(value: unknown): value is TabId {
  return TABS.some((t) => t.id === value);
}

/**
 * The tab a key press moves to from `current`, or `undefined` when the key is not a tab key.
 * Arrows wrap (the WAI-ARIA tabs pattern), Home/End jump to the ends, and Cmd/Ctrl+1…5 picks a
 * tab by position from anywhere in the window.
 */
export function tabForKey(
  current: TabId,
  key: string,
  modifiers: { readonly mod: boolean } = { mod: false },
): TabId | undefined {
  const index = TABS.findIndex((t) => t.id === current);
  const at = (i: number): TabId | undefined => TABS[((i % TABS.length) + TABS.length) % TABS.length]?.id;
  if (modifiers.mod) {
    const n = Number(key);
    return Number.isInteger(n) && n >= 1 && n <= TABS.length ? TABS[n - 1]?.id : undefined;
  }
  switch (key) {
    case "ArrowRight":
      return at(index + 1);
    case "ArrowLeft":
      return at(index - 1);
    case "Home":
      return TABS[0]?.id;
    case "End":
      return TABS[TABS.length - 1]?.id;
    default:
      return undefined;
  }
}
