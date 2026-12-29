//! The tabs, as data: which exist, in what order, and how the keyboard moves between them.
//
// Pure (no React, no DOM), so the shell's navigation rules are tested without a window.
//
// The order is the order of use (the shell design, "Five tabs, in order of use, and Setup"):
// Sessions · Tasks · Design · Code · Shells · Setup, and the app opens on Sessions. The work manager
// (Tasks: its Queue, Plans, Board and List) is right after Sessions: the operator starts work from it
// (the work queue design; named Tasks, not Queue, by the operator's decision of 2026-12-20). Code is its own
// tab, after Design (the Code tab design, "A Code tab, read-only, after Design"). Workflows and
// Container are the two sections of Setup, not tabs.

export type TabId = "sessions" | "tasks" | "design" | "code" | "shells" | "setup";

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
    id: "sessions",
    label: "Sessions",
    // The Executions tab folded in here (operator, 2026-12-09): a session's run requests are its
    // side panel, and the timeline is reached by its *Timeline* link.
    summary: "Drive one Claude Code session: its terminal, the tasks it holds, its run requests, and who it acts as.",
    decision: "The Sessions tab is the session workspace, and the Executions tab folds into it",
  },
  {
    id: "tasks",
    label: "Tasks",
    // The work manager (operator, 2026-12-17; named Tasks 2026-12-20): each repository's plans and
    // Open work tasks in the order to work them, which is also the roadmap, as a Queue, its Plans, a
    // Board and a List. Claude proposes the order; the operator decides.
    summary: "Each repository's work: its plans and backlog tasks in the order to work them (ranked by Claude, decided by you, started with Execute), its plans step by step, and every task on a board or a list.",
    decision: "The work queue: Claude proposes an order, the operator decides",
  },
  {
    id: "design",
    label: "Design",
    summary: "Designs as live documents: spans, execution plans, tasks and the prompts that worked them.",
    decision: "D53.4–D53.6",
  },
  {
    id: "code",
    label: "Code",
    summary: "Read a repository's files and their changes, read-only: a checkout under the repos folder, its file tree, and each changed file's diff.",
    decision: "The Code tab: code and diffs, reached from a review",
  },
  {
    id: "shells",
    label: "Shells",
    // The bottom drawer's replacement (operator, 2026-12-10): login shells get a tab of their own, so
    // no tab's layout changes height at the bottom.
    summary: "Login shells in the container, or on this machine: New terminal, Shell here and + open one here; and preview a dev server running in the container.",
    decision: "The drawer is gone: shells have their own tab, and Container actions run headless",
  },
  {
    id: "setup",
    label: "Setup",
    // Workflows and Container, set up once and rarely visited again, as one tab (operator,
    // 2026-12-12). "Setup", not "Settings": it configures the agents and their sandbox, not the app.
    summary: "Configure the agents and their sandbox: Workflows (agent templates and strategies) and Container (build, verify, manage).",
    decision: "Setup: Workflows and Container, one tab",
  },
];

/**
 * The tab every window opens on: Sessions, where the work happens and requests wait for the
 * operator. Always this one, never the tab a previous window last showed: starting anywhere else
 * means a click every time the app is opened.
 */
export const DEFAULT_TAB: TabId = "sessions";

export function isTabId(value: unknown): value is TabId {
  return TABS.some((t) => t.id === value);
}

/** The Setup tab's two sections, each what used to be a tab of its own, unchanged inside. */
export type SetupSection = "workflows" | "container";

export interface SetupSectionSpec {
  readonly id: SetupSection;
  readonly label: string;
  /** One line on what the section is for. */
  readonly summary: string;
  /** The decision in docs/code-factory.md that governs it. */
  readonly decision: string;
}

/** The sections, in the order the Setup tab's row draws them. */
export const SETUP_SECTIONS: readonly SetupSectionSpec[] = [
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
];

/** The section Setup shows until a click or a jump picks another. */
export const DEFAULT_SETUP_SECTION: SetupSection = "workflows";

export function isSetupSection(value: unknown): value is SetupSection {
  return SETUP_SECTIONS.some((s) => s.id === value);
}

/** The section an arrow key in Setup's row moves to (wrapping, as the tabs do), or `undefined`. */
export function sectionForKey(current: SetupSection, key: string): SetupSection | undefined {
  const index = SETUP_SECTIONS.findIndex((s) => s.id === current);
  const n = SETUP_SECTIONS.length;
  const at = (i: number): SetupSection | undefined => SETUP_SECTIONS[((i % n) + n) % n]?.id;
  switch (key) {
    case "ArrowRight":
      return at(index + 1);
    case "ArrowLeft":
      return at(index - 1);
    case "Home":
      return SETUP_SECTIONS[0]?.id;
    case "End":
      return SETUP_SECTIONS[n - 1]?.id;
    default:
      return undefined;
  }
}

/**
 * The tab a key press moves to from `current`, or `undefined` when the key is not a tab key.
 * Arrows wrap (the WAI-ARIA tabs pattern), Home/End jump to the ends, and Cmd/Ctrl+1…n picks a
 * tab by position from anywhere in the window, so Sessions is Cmd+1.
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
