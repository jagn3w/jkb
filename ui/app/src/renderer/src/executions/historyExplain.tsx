//! What the session history's derived words mean, said once (the shell design, "Every derived word
//! explains itself, for operators at every level"), and the one look an explained word has ("A link
//! and an explanation look different, and nothing else reacts to the pointer"): a dotted underline,
//! the help cursor, and a card after 400 ms on hover or on keyboard focus. Clicking it does nothing.
//
// Kept in one module so the app-wide `explain.ts`, when it lands, can take these entries as they are.

import type { JournalChip } from "@jkb/core";

/** The history overlay's explanations, by term. */
export const HISTORY_EXPLAIN = {
  stalled:
    "This session holds a task but has recorded no step in jkb for 30 minutes or more. Typing and tool calls in its terminal don't count. Look at its terminal: it may be waiting on you, or stuck.",
  asOf: "When this history was read. It is not live: Refresh, or opening it again, reads it anew.",
  tasks:
    "The tasks this session holds a claim on, each with the phase it is in and when the claim was taken. Click one to show only that task's history.",
  quiet: "Nothing was recorded in jkb for this long: no task moved, no review, no run request. The session may still have been working in its terminal.",
  fold: "The session's own comings and goings: when a Claude process started or ended it, and the tasks it claimed.",
  views:
    "The same events three ways. Journal: every event, newest first. By task: one block per task. Lanes: one line per task over time, to see when things happened.",
  lanes: "Each mark is one event. Drag across the lanes to list the events of a time range below.",
  chips: {
    moves: "A task moving between phases or statuses, and the session claiming tasks.",
    reviews: "Review rounds recorded on a task, and reviews waived.",
    runs: "Commands this session asked you to run for it, and how each ended.",
    prompts: "The design prompt this session was started with.",
    problems: "A move a guard refused, and a run that failed, was refused or did not exit 0. Shown in red, whatever their kind.",
  } satisfies Record<JournalChip, string>,
} as const;

/**
 * Text with an explanation: the dotted underline, and the card on hover or focus. Inside a control
 * that takes the focus itself (a sub-tab), `focusable={false}` keeps it out of the tab order: the
 * card still opens on hover, and the control's own focus shows it.
 */
export function Explained({
  text,
  children,
  focusable = true,
}: {
  readonly text: string;
  readonly children: React.ReactNode;
  readonly focusable?: boolean;
}): React.JSX.Element {
  return (
    <span className="explained" tabIndex={focusable ? 0 : undefined}>
      {children}
      <span className="explain-card" role="tooltip">
        {text}
      </span>
    </span>
  );
}
