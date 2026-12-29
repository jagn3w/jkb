import { EXPLAIN } from "./explain";

/** How much finished work the view on screen holds back: tasks (the label's N), and what else its hover names. */
export interface HeldBack {
  readonly tasks: number;
  readonly plans?: number;
  readonly steps?: number;
  readonly branches?: number;
}

/**
 * The one "Show finished" button (`finished.ts`): a pressed-state button that keeps its label while
 * pressed, counting the finished tasks the view leaves out (nothing at 0). The Tasks tab draws it in its
 * header, a session's Work sub-tab on the first line of its tree.
 */
export function ShowFinishedButton({
  view,
  shown,
  held,
  onChange,
}: {
  readonly view: "queue" | "plans" | "board" | "list" | "work";
  readonly shown: boolean;
  /** `undefined` while the view's answer is being read: the label has no count yet. */
  readonly held: HeldBack | undefined;
  readonly onChange: (on: boolean) => void;
}): React.JSX.Element {
  const n = held?.tasks ?? 0;
  return (
    <button
      type="button"
      className="bar-button show-finished"
      aria-pressed={shown}
      data-active={shown || undefined}
      onClick={() => onChange(!shown)}
      aria-description={EXPLAIN.finished.button(view, shown, n, held?.plans ?? 0, held?.steps ?? 0, held?.branches ?? 0)}
    >
      Show finished{n > 0 ? ` (${n})` : ""}
    </button>
  );
}
