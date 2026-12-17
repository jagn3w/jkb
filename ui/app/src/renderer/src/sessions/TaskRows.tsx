//! How a session's tasks are drawn, in the one module the Work sub-tab and the terminal area both
//! import rows from (the Sessions tab design): an open task as a Work-tab row, and finished tasks as
//! one-line rows folded behind one disclosure. So a task is drawn the same way in both places.

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { waitsOnWords, type FinishedRow, type PhaseBar, type SessionWork, type TaskRow } from "./work";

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
 * One task row, the anatomy of the approved header rows: the claim glyph, the title (a link: it opens
 * the task's detail; one line, cut with an ellipsis), the phase bar, the phase in plain words (the raw
 * phase and the strategy in its explanation), and on the right "waiting on you: <what>" in the alert
 * colour, else the agent on it with ← when it is in a tool call, else, once the session has ended,
 * that resuming it picks the task up. A task a dependency blocks says what it waits on.
 */
export function TaskRowView({
  row,
  selected,
  onOpen,
}: {
  readonly row: TaskRow;
  readonly selected: boolean;
  readonly onOpen: (uid: string) => void;
}): React.JSX.Element {
  const waits = waitsOnWords(row);
  return (
    <li className="task-row" data-claimed={row.claimed ? "true" : "false"} data-selected={selected || undefined}>
      <span className="task-glyph" aria-label={row.claimed ? "claimed" : "worked by an agent"}>
        <Explained text={EXPLAIN.work.glyph} mark>
          {row.glyph}
        </Explained>
      </span>
      <button type="button" className="link task-title" onClick={() => onOpen(row.uid)} aria-current={selected || undefined}>
        {row.title}
      </button>
      <PhaseBarView bar={row.bar} />
      <span className="task-phase">
        <Explained text={EXPLAIN.work.rowPhase(row.notStarted, row.rawPhase, row.strategy)}>{row.phase}</Explained>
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
      {waits !== undefined && (
        <span className="task-waits muted">
          <Explained text={EXPLAIN.work.waits}>{waits}</Explained>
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
}: {
  readonly rows: readonly FinishedRow[];
  readonly onOpen: (uid: string) => void;
}): React.JSX.Element | null {
  if (rows.length === 0) return null;
  return (
    <details className="finished-fold">
      <summary>
        <Explained text={EXPLAIN.work.landed}>{rows.length} finished</Explained>
      </summary>
      <ul className="finished-rows">
        {rows.map((r) => (
          <li key={r.uid} className="finished-row">
            <button type="button" className="link finished-title" onClick={() => onOpen(r.uid)}>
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

/** A session's work: the open rows first, never folded, then the finished rows folded. */
export function OpenAndFinished({ work, onOpen }: { readonly work: SessionWork; readonly onOpen: (uid: string) => void }): React.JSX.Element | null {
  if (work.open.length === 0 && work.finished.length === 0) return null;
  return (
    <div className="session-work">
      {work.open.length > 0 && (
        <ul className="task-rows" aria-label="Its open tasks">
          {work.open.map((r) => (
            <TaskRowView key={r.uid} row={r} selected={false} onOpen={onOpen} />
          ))}
        </ul>
      )}
      <FinishedRows rows={work.finished} onOpen={onOpen} />
    </div>
  );
}
