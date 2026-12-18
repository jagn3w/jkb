import type { Board, Card } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { TaskRowView } from "../sessions/TaskRows";
import { PHASE_WORDS, taskRow } from "../sessions/work";
import { columnsOf, placeWords } from "./board";

/** A stage in plain words. */
const words = (phase: string): string => PHASE_WORDS[phase] ?? phase.replaceAll("_", " ");

/** One card as a List row: the shared task row, with who holds it, its plan › step and its moves. */
function Row({
  card,
  filteredPlan,
  onOpen,
  onMenu,
  notice,
}: {
  readonly card: Card;
  readonly filteredPlan: string | null | undefined;
  readonly onOpen: (card: Card) => void;
  readonly onMenu: (card: Card) => void;
  readonly notice: string | undefined;
}): React.JSX.Element {
  const place = placeWords(card, filteredPlan);
  return (
    <TaskRowView
      row={taskRow(card.hold, [])}
      selected={false}
      onOpen={() => onOpen(card)}
      onMenu={() => onMenu(card)}
      extra={
        <span className="list-row-extra">
          {card.claimed_by !== null && (
            <Explained text={EXPLAIN.board.claim(card.claimed_by)} className="muted">
              {card.claimed_by}
            </Explained>
          )}
          {place !== undefined && (
            <Explained text={EXPLAIN.board.place} className="muted list-row-place">
              {place}
            </Explained>
          )}
          <button type="button" className="bar-button" aria-haspopup="menu" aria-label={`Moves for ${card.hold.title}`} aria-description={EXPLAIN.board.menu} onClick={() => onMenu(card)}>
            ⋯
          </button>
          {notice !== undefined && (
            <Explained text={EXPLAIN.board.refused} className="board-card-notice">
              {notice}
            </Explained>
          )}
        </span>
      }
    />
  );
}

/**
 * The List view: the Board's cards and groups, one group per stage, drawn top to bottom as the shared
 * task rows, in the answer's order. Finished tasks are folded, as a session's finished rows are. Each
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
        <Row key={c.hold.uid} card={c} filteredPlan={filteredPlan} onOpen={onOpen} onMenu={onMenu} notice={notices.get(c.hold.uid)} />
      ))}
    </ul>
  );
  return (
    <div className="board-list">
      {columns.map(({ phase, cards }) => (
        <section key={phase} className="board-list-group" aria-label={words(phase)}>
          <h2 className="board-list-head">
            <Explained text={EXPLAIN.board.column(phase)}>{words(phase)}</Explained> <span className="muted">{cards.length}</span>
          </h2>
          {cards.length > 0 && rows(cards)}
        </section>
      ))}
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
