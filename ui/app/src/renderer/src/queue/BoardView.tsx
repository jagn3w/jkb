import type { Board, Card } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { TaskCard } from "../sessions/TaskRows";
import { PHASE_WORDS } from "../sessions/work";
import { columnsOf, dropVerdict, type DropVerdict } from "./board";

/** A stage in plain words. */
const words = (phase: string): string => PHASE_WORDS[phase] ?? phase.replaceAll("_", " ");

/** What a column says while a card is dragged over the board: where it may go, and why not. */
function DropHint({ verdict }: { readonly verdict: DropVerdict }): React.JSX.Element | null {
  switch (verdict.kind) {
    case "same":
      return null;
    case "fire":
    case "choose":
      return (
        <Explained text={EXPLAIN.board.droppable} className="board-drop-hint">
          drop here
        </Explained>
      );
    case "role":
      return (
        <Explained text={EXPLAIN.board.refusedRole(verdict.why)} className="board-drop-hint muted">
          not yours to move here
        </Explained>
      );
    case "no_edge":
      return (
        <Explained text={EXPLAIN.board.noEdge(words(verdict.from), words(verdict.to), verdict.moves.map((m) => m.event.replaceAll("_", " ")))} className="board-drop-hint muted">
          no move here
        </Explained>
      );
  }
}

/**
 * The Board view: one column per unsettled stage, in jkb's order, its cards in the queue's order; the
 * finished tasks in one folded strip after them; the tasks whose rules cannot be read in a strip of
 * their own. Dragging a card marks every column it may go to, and every column it may not with why;
 * a drop on a refused column sends nothing and says why there. A card's menu makes the same moves.
 */
export function BoardView({
  board,
  filteredPlan,
  dragging,
  refused,
  onDragStart,
  onDragEnd,
  onDrop,
  onOpen,
  onMenu,
  onShowSettled,
  showSettled,
  notices,
}: {
  readonly board: Board;
  readonly filteredPlan: string | null | undefined;
  readonly dragging: Card | undefined;
  /** The column a drop was refused on, and why: shown in place until the next drag. */
  readonly refused: { readonly column: string; readonly verdict: DropVerdict } | undefined;
  readonly onDragStart: (card: Card) => void;
  readonly onDragEnd: () => void;
  readonly onDrop: (card: Card, column: string) => void;
  readonly onOpen: (card: Card) => void;
  readonly onMenu: (card: Card) => void;
  readonly onShowSettled: (show: boolean) => void;
  /** Whether the finished tasks were asked for ("Show finished"): the strip is open exactly then. */
  readonly showSettled: boolean;
  /** A refusal jkb answered for a card, by task. */
  readonly notices: ReadonlyMap<string, string>;
}): React.JSX.Element {
  const { columns, settled, unreadable } = columnsOf(board);
  const target = (column: string) => ({
    onDragOver: (e: React.DragEvent) => {
      if (dragging === undefined) return;
      // Every column takes the drop, so a refused one can say why where it was dropped.
      e.preventDefault();
      e.dataTransfer.dropEffect = dropVerdict(dragging, column).kind === "fire" || dropVerdict(dragging, column).kind === "choose" ? "move" : "none";
    },
    onDrop: (e: React.DragEvent) => {
      e.preventDefault();
      if (dragging !== undefined) onDrop(dragging, column);
    },
  });
  const verdictOn = (column: string): DropVerdict | undefined => (dragging === undefined ? undefined : dropVerdict(dragging, column));
  const card = (c: Card) => (
    <div key={c.hold.uid} className="board-card-wrap">
      <ul className="board-cards-one">
        <TaskCard card={c} filteredPlan={filteredPlan} onOpen={onOpen} onMenu={onMenu} onDragStart={(cc, e) => {
          e.dataTransfer.setData("text/plain", cc.hold.uid);
          e.dataTransfer.effectAllowed = "move";
          onDragStart(cc);
        }} onDragEnd={onDragEnd} />
      </ul>
      {notices.has(c.hold.uid) && (
        <Explained text={EXPLAIN.board.refused} className="board-card-notice">
          {notices.get(c.hold.uid)}
        </Explained>
      )}
    </div>
  );
  return (
    <div className="board" role="list" aria-label="Board">
      {columns.map(({ phase, cards }) => {
        const verdict = verdictOn(phase);
        const narrow = phase === "systemic_review" && cards.length === 0 && dragging === undefined;
        return (
          <section
            key={phase}
            role="listitem"
            className="board-column"
            aria-label={words(phase)}
            data-narrow={narrow || undefined}
            data-drop={verdict === undefined ? undefined : verdict.kind === "fire" || verdict.kind === "choose" ? "ok" : verdict.kind === "same" ? "same" : "refused"}
            {...target(phase)}
          >
            <header className="board-column-head">
              {narrow ? (
                <Explained text={EXPLAIN.board.systemicEmpty}>{words(phase)}</Explained>
              ) : (
                <Explained text={EXPLAIN.board.column(phase, board.queue_unreadable === null)}>{words(phase)}</Explained>
              )}
              {!narrow && <span className="muted board-count">{cards.length}</span>}
            </header>
            {verdict !== undefined && <DropHint verdict={verdict} />}
            {refused !== undefined && refused.column === phase && dragging === undefined && <DropHint verdict={refused.verdict} />}
            {!narrow && <div className="board-cards">{cards.map(card)}</div>}
          </section>
        );
      })}
      {/* The finished strip: drawn while the saved "Show finished" choice is on, or as the place to
          drop a card to cancel it while one is dragged. Otherwise nothing: no empty box. Closing it
          turns the choice off. */}
      {(showSettled || dragging !== undefined) && (
      <details
        className="board-settled"
        open={showSettled}
        onToggle={(e) => {
          const open = (e.target as HTMLDetailsElement).open;
          if (open !== showSettled) onShowSettled(open);
        }}
        {...target("cancelled")}
      >
        <summary>
          <Explained text={EXPLAIN.board.settled(board.settled_counts.landed, board.settled_counts.cancelled)}>
            Finished: {board.settled_counts.landed} landed, {board.settled_counts.cancelled} cancelled
          </Explained>
        </summary>
        {dragging !== undefined && <DropHint verdict={dropVerdict(dragging, "cancelled")} />}
        <div className="board-cards">{settled.map(card)}</div>
      </details>
      )}
      {unreadable.length > 0 && (
        <section className="board-unreadable" aria-label="Rules unreadable">
          <header className="board-column-head">
            <Explained text={EXPLAIN.board.unreadable}>Rules unreadable</Explained>
            <span className="muted board-count">{unreadable.length}</span>
          </header>
          <ul className="board-cards">
            {unreadable.map((c) => (
              <li key={c.hold.uid} className="task-card">
                <button type="button" className="link task-card-title" onClick={() => onOpen(c)} data-morph={c.hold.uid}>
                  {c.hold.title}
                </button>
                <span className="muted task-card-place">{c.hold.unreadable}</span>
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}
