import type { Board, Card } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { BoardRowView } from "../sessions/TaskRows";
import { PHASE_WORDS } from "../sessions/work";
import { columnsOf } from "./board";

/** A stage in plain words. */
const words = (phase: string): string => PHASE_WORDS[phase] ?? phase.replaceAll("_", " ");

/**
 * The List view: the Board's cards and groups, one group per stage, drawn top to bottom as the shared
 * board rows (the Work tab's anatomy, in board terms), in the answer's order. Finished tasks are folded, as a session's finished rows are. Each
 * row's menu makes the same moves as a drag on the board.
 */
export function ListView({
  board,
  filteredPlan,
  onOpen,
  onMenu,
  onShowSettled,
  showSettled,
  notices,
}: {
  readonly board: Board;
  readonly filteredPlan: string | null | undefined;
  readonly onOpen: (card: Card) => void;
  readonly onMenu: (card: Card) => void;
  readonly onShowSettled: (show: boolean) => void;
  readonly showSettled: boolean;
  readonly notices: ReadonlyMap<string, string>;
}): React.JSX.Element {
  const { columns, settled, unreadable } = columnsOf(board);
  const rows = (cards: readonly Card[]) => (
    <ul className="task-rows">
      {cards.map((c) => (
        <BoardRowView key={c.hold.uid} card={c} filteredPlan={filteredPlan} onOpen={onOpen} onMenu={onMenu} notice={notices.get(c.hold.uid)} />
      ))}
    </ul>
  );
  return (
    <div className="board-list">
      {columns.map(({ phase, cards }) => (
        <section key={phase} className="board-list-group" aria-label={words(phase)}>
          <h2 className="board-list-head">
            <Explained text={EXPLAIN.board.column(phase, board.queue_unreadable === null)}>{words(phase)}</Explained> <span className="muted">{cards.length}</span>
          </h2>
          {cards.length > 0 && rows(cards)}
        </section>
      ))}
      {showSettled && (
      <details
        className="finished-fold board-list-group"
        open={showSettled}
        onToggle={(e) => {
          const open = (e.target as HTMLDetailsElement).open;
          if (open !== showSettled) onShowSettled(open);
        }}
      >
        <summary>
          <Explained text={EXPLAIN.board.settled(board.settled_counts.landed, board.settled_counts.cancelled)}>
            Finished: {board.settled_counts.landed} landed, {board.settled_counts.cancelled} cancelled
          </Explained>
        </summary>
        {rows(settled)}
      </details>
      )}
      {unreadable.length > 0 && (
        <section className="board-list-group" aria-label="Rules unreadable">
          <h2 className="board-list-head">
            <Explained text={EXPLAIN.board.unreadable}>Rules unreadable</Explained> <span className="muted">{unreadable.length}</span>
          </h2>
          {rows(unreadable)}
        </section>
      )}
    </div>
  );
}
