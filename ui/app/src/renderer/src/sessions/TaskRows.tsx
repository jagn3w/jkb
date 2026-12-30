//! How a session's tasks are drawn, in the one module the Work sub-tab and the terminal area both
//! import rows from (the Sessions tab design): an open task as a Work-tab row, and finished tasks as
//! one-line rows folded behind one disclosure. So a task is drawn the same way in both places.

import { phaseWord, type Card } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { boardRow, cardWaits, depsWords, placeWords, roleWords, strategyMark } from "../queue/board";
import { WorkMark } from "../queue/WorkMark";
import { spanAgo, spanWords } from "./span";
import { openRow, type FinishedRow, type PhaseBar, type RowOpeners, type RowTime, type SessionWork, type TaskRow } from "./work";

/** What a board card or List row waits on: you, else its dependencies, else who acts next. */
function CardWaitsView({ card }: { readonly card: Card }): React.JSX.Element | null {
  const waits = cardWaits(card);
  switch (waits.kind) {
    case "you":
      return (
        <span className="needs-text">
          <Explained text={EXPLAIN.work.you}>waiting on you</Explained>: {waits.what}
        </span>
      );
    case "deps":
      return (
        <Explained text={EXPLAIN.board.deps} className="muted">
          {depsWords(waits)}
        </Explained>
      );
    case "next":
      return (
        <Explained text={EXPLAIN.board.next(waits.role)} className="muted">
          next: {roleWords(waits.role)}
        </Explained>
      );
    case "none":
      return null;
  }
}

/**
 * One task as a board card (the work manager's Board view): its priority, its title (a link: it opens
 * the task, one line, cut with an ellipsis), the plan and step it sits under unless the filter names
 * the plan already, who holds it, what it waits on (you, else its dependencies, else who acts next),
 * and its rules when they are not the app default. The ⋯ button, or a right-click, opens its moves.
 */
export function TaskCard({
  card,
  filteredPlan,
  onOpen,
  onMenu,
  onDragStart,
  onDragEnd,
}: {
  readonly card: Card;
  readonly filteredPlan: string | null | undefined;
  readonly onOpen: (card: Card) => void;
  readonly onMenu: (card: Card) => void;
  readonly onDragStart?: (card: Card, e: React.DragEvent) => void;
  readonly onDragEnd?: () => void;
}): React.JSX.Element {
  const place = placeWords(card, filteredPlan);
  const mark = strategyMark(card);
  return (
    <li
      className="task-card"
      data-claimed={card.claimed_by !== null || undefined}
      draggable={onDragStart !== undefined && card.moves.length > 0}
      onDragStart={onDragStart === undefined ? undefined : (e) => onDragStart(card, e)}
      onDragEnd={onDragEnd}
      onContextMenu={(e) => {
        e.preventDefault();
        onMenu(card);
      }}
    >
      <div className="task-card-top">
        {card.priority !== null && (
          <Explained text={EXPLAIN.board.priority(card.priority)} className="task-card-priority">
            p{card.priority}
          </Explained>
        )}
        <button type="button" className="link task-card-title" onClick={() => onOpen(card)} data-morph={card.hold.uid}>
          {card.hold.title}
        </button>
        <button type="button" className="bar-button task-card-menu" aria-haspopup="menu" aria-label={`Moves for ${card.hold.title}`} aria-description={EXPLAIN.board.menu} onClick={() => onMenu(card)}>
          ⋯
        </button>
      </div>
      {place !== undefined && (
        <Explained text={EXPLAIN.board.place} className="task-card-place muted">
          {place}
        </Explained>
      )}
      <div className="task-card-foot">
        {card.claimed_by !== null && (
          <Explained text={EXPLAIN.board.claim(card.claimed_by)} className="task-card-claim">
            ● {card.claimed_by}
          </Explained>
        )}
        <CardWaitsView card={card} />
        <WorkMark work={card.work} now={Date.now()} />
        {mark !== undefined && (
          <Explained text={EXPLAIN.board.strategy(mark)} className="task-card-strategy">
            {mark}
          </Explained>
        )}
      </div>
    </li>
  );
}

/** The five-step progress bar, from the strategy's phases. */
export function PhaseBarView({ bar }: { readonly bar: PhaseBar }): React.JSX.Element {
  return (
    <span className="phase-bar" aria-hidden="true">
      {bar.steps.map((s, i) => (
        <span key={s} className="phase-step" data-done={i < bar.done || undefined} data-current={i === bar.current || undefined} />
      ))}
    </span>
  );
}

/**
 * One task as a List row (the work manager's List view): the Work tab's row anatomy, in board terms.
 * The glyph says whether anyone holds the task (● claimed by its owner, ○ unclaimed), never whether
 * this session does; the stage is said plainly (`phaseWords`), with no guess at whether anyone has
 * started it; then what it waits on, who holds it, the plan › step it sits under and its moves.
 */
export function BoardRowView({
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
  const row = boardRow(card);
  const place = placeWords(card, filteredPlan);
  return (
    <li
      className="task-row board-row"
      data-claimed={card.claimed_by === null ? "false" : "true"}
      onContextMenu={(e) => {
        e.preventDefault();
        onMenu(card);
      }}
    >
      <span className="task-glyph" aria-label={row.claimLabel}>
        <Explained text={EXPLAIN.board.holder(card.claimed_by)} mark>
          {row.glyph}
        </Explained>
      </span>
      <button type="button" className="link board-row-title" onClick={() => onOpen(card)} data-morph={card.hold.uid}>
        {/* The title takes the row's free width, up to two lines; the whole of it on hover. */}
        <Explained text={EXPLAIN.full.name(card.hold.title)} focusable={false} className="board-row-name">
          {card.hold.title}
        </Explained>
      </button>
      <PhaseBarView bar={row.bar} />
      <span className="task-phase">
        <Explained text={EXPLAIN.board.stage(row.rawPhase)}>{row.phase}</Explained>
      </span>
      <span className="task-right">
        <CardWaitsView card={card} />
      </span>
      <span className="list-row-extra">
        <WorkMark work={card.work} now={Date.now()} />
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
    </li>
  );
}

/** A task named on a row (what it waits on, what it holds up): a link that goes to it. */
function TaskLink({
  task,
  kind,
  onGo,
}: {
  readonly task: { readonly uid: string; readonly title: string };
  readonly kind: "waits" | "holds";
  readonly onGo: (uid: string) => void;
}): React.JSX.Element {
  return (
    <button type="button" className="link task-link" aria-description={kind === "waits" ? EXPLAIN.work.waitsLink : EXPLAIN.work.holdsUp} onClick={() => onGo(task.uid)}>
      {task.title}
    </button>
  );
}

/**
 * A row's time line, from recorded times only: what it waits on and for how long, how long it has
 * been in its step, and its last activity when that came later. The exact times are its hover.
 */
function TimeLine({ time, onGo }: { readonly time: RowTime; readonly onGo: (uid: string) => void }): React.JSX.Element {
  const parts: React.ReactNode[] = [];
  if (time.waits !== null) {
    parts.push(
      <span key="waits">
        <Explained text={EXPLAIN.work.waits}>waiting on</Explained> <TaskLink task={time.waits.first} kind="waits" onGo={onGo} />
        {time.waits.more > 0 && ` +${time.waits.more}`}
        {time.waits.for_ms !== null && ` for ${spanWords(time.waits.for_ms)}`}
      </span>,
    );
  }
  const told: string[] = [];
  if (time.step !== null) told.push(`${time.step.words} for ${spanWords(time.step.for_ms)}`);
  if (time.last_ago_ms !== null) told.push(`last activity ${spanAgo(time.last_ago_ms)}`);
  if (told.length > 0) {
    parts.push(
      <Explained key="time" text={EXPLAIN.work.time(time.at)}>
        {told.join(" · ")}
      </Explained>,
    );
  }
  return (
    <span className="task-time muted">
      {parts.map((p, i) => (
        <span key={i}>
          {i > 0 && " · "}
          {p}
        </span>
      ))}
    </span>
  );
}

/**
 * One task row, the anatomy of the approved header rows: the claim glyph, the title (a link: it opens
 * the task's detail; one line, cut with an ellipsis), the phase bar, the phase in plain words (the raw
 * phase and the strategy in its explanation; a status moved past its workflow record draws the
 * status's step, marked), and on the right "waiting on you: <what>" in the alert colour, else the
 * agent on it with ← when it is in a tool call, else, once the session has ended, that resuming it
 * picks the task up. Under it, its time line (what it waits on first), and what it holds up; each
 * task named is a link (`onGo`, else `onOpen`).
 */
export function TaskRowView({
  row,
  selected,
  onOpen,
  onGo = onOpen,
  flash = false,
  land = false,
}: {
  readonly row: TaskRow;
  readonly selected: boolean;
  readonly onOpen: (uid: string) => void;
  /** Go to a task this row names: its row when it is drawn, else its detail. */
  readonly onGo?: (uid: string) => void;
  /** Highlighted for a moment: a link elsewhere went to it. */
  readonly flash?: boolean;
  /** Where a link to this task lands (the link morph's `data-morph-land`): the Work page's rows. */
  readonly land?: boolean;
}): React.JSX.Element {
  const [held, ...more] = row.blocks;
  return (
    <li className="task-row" data-task={row.uid} data-claimed={row.claimed ? "true" : "false"} data-selected={selected || undefined} data-flash={flash || undefined}>
      <span className="task-glyph" aria-label={row.claimed ? "claimed" : "worked by an agent"}>
        <Explained text={EXPLAIN.work.glyph} mark>
          {row.glyph}
        </Explained>
      </span>
      <button
        type="button"
        className="link task-title"
        onClick={() => onOpen(row.uid)}
        aria-current={selected || undefined}
        data-morph={row.uid}
        data-morph-land={land ? row.uid : undefined}
      >
        {row.title}
      </button>
      <PhaseBarView bar={row.bar} />
      <span className="task-phase">
        <Explained text={EXPLAIN.work.rowPhase(row.notStarted, row.rawPhase, row.strategy)}>{row.phase}</Explained>
        {row.lag !== null && (
          <>
            {" "}
            <Explained text={EXPLAIN.work.lag(phaseWord(row.rawPhase))} mark className="task-lag">
              ✱
            </Explained>
          </>
        )}
      </span>
      <span className="task-right">
        {row.right.kind === "you" && (
          <span className="needs-text">
            <Explained text={EXPLAIN.work.you}>waiting on you</Explained>: {row.right.what}
          </span>
        )}
        {row.right.kind === "agent" && (
          <span className="muted">
            <Explained text={EXPLAIN.work.agentOnIt}>
              {row.right.name}
              {row.right.live && " ←"}
            </Explained>
          </span>
        )}
        {row.right.kind === "resume" && (
          <span className="muted">
            <Explained text={EXPLAIN.work.resume}>a resume picks it up</Explained>
          </span>
        )}
      </span>
      {row.time !== null && <TimeLine time={row.time} onGo={onGo} />}
      {held !== undefined && (
        <span className="task-waits muted">
          <Explained text={EXPLAIN.work.holdsUp}>holds up</Explained> <TaskLink task={held} kind="holds" onGo={onGo} />
          {more.length > 0 && ` +${more.length}`}
        </span>
      )}
    </li>
  );
}

/**
 * Finished tasks, folded behind a disclosure that counts them and is closed each time it is drawn.
 * Opened, each is one line: its title, a link that opens the task, cut with an ellipsis (the whole
 * title is in the task it opens, so the cut opens no card), then how it ended in muted ink. No
 * glyph, no claim and no phase bar: they are finished.
 */
export function FinishedRows({
  rows,
  onOpen,
  open = false,
  selected,
}: {
  readonly rows: readonly FinishedRow[];
  readonly onOpen: (uid: string) => void;
  /** Drawn open: a jump named one of its rows while finished work is hidden. */
  readonly open?: boolean;
  /** The row whose detail is open. */
  readonly selected?: string;
}): React.JSX.Element | null {
  if (rows.length === 0) return null;
  return (
    <details className="finished-fold" open={open || undefined}>
      <summary>
        <Explained text={EXPLAIN.work.landed}>{rows.length} finished</Explained>
      </summary>
      <ul className="finished-rows">
        {rows.map((r) => (
          <li key={r.uid} className="finished-row" data-selected={r.uid === selected || undefined}>
            <button type="button" className="link finished-title" onClick={() => onOpen(r.uid)} data-morph={r.uid}>
              {r.title}
            </button>
            <span className="muted finished-end">
              <Explained text={EXPLAIN.work.end(r.end)}>{r.end}</Explained>
            </span>
          </li>
        ))}
      </ul>
    </details>
  );
}

/**
 * A session's work: the open rows first, never folded, then the finished rows folded. An open row's
 * title opens where the rail's would (`openRow`: a design waiting on you opens the design); the tasks
 * a row names, and the finished rows, open the task.
 */
export function OpenAndFinished({ work, onTask, onDesign }: { readonly work: SessionWork } & RowOpeners): React.JSX.Element | null {
  if (work.open.length === 0 && work.finished.length === 0) return null;
  return (
    <div className="session-work">
      {work.open.length > 0 && (
        <ul className="task-rows" aria-label="Its open tasks">
          {work.open.map((r) => (
            <TaskRowView key={r.uid} row={r} selected={false} onOpen={() => openRow(r, { onDesign, onTask })} onGo={onTask} />
          ))}
        </ul>
      )}
      <FinishedRows rows={work.finished} onOpen={onTask} />
    </div>
  );
}
