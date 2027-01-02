import type { WaitingDesign } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { ago } from "./ApprovedWithoutYou";
import { openRow, type DecideRow, type RowOpeners } from "./work";

/** Where a waiting design came from, in words, beside the session the page shows. */
export function fromWords(d: Pick<DecideRow, "session">, shown: string): string {
  if (d.session === null) return "from no running session";
  return d.session === shown ? "from this session" : "from another session";
}

/**
 * **Designs waiting for you** (the Decisions page's first section): every design, in any session or
 * none, whose next actor is you (`workflow.waiting`), newest submission first. `designs` is jkb's
 * answer, `undefined` while it is read. A title opens the design, as the rail's does.
 */
export function WaitingForYou({
  designs,
  error,
  session,
  now,
  kinds,
  onDesign,
  onTask,
}: {
  readonly designs: readonly WaitingDesign[] | undefined;
  readonly error: string | undefined;
  /** The session the page shows. */
  readonly session: string;
  readonly now: number;
  /** The strategies listing's operator decision kinds, in words. */
  readonly kinds: readonly { readonly kind: string; readonly describe: string }[] | undefined;
} & RowOpeners): React.JSX.Element {
  return (
    <div className="waiting-for-you" aria-label="Designs waiting for you">
      {error !== undefined && <p className="error">{error}</p>}
      {designs === undefined && error === undefined && <p className="muted">Reading the designs waiting for you…</p>}
      {designs !== undefined && designs.length === 0 && (
        <p className="muted" data-waiting="none">
          No designs are waiting for you.
        </p>
      )}
      {designs !== undefined && designs.length > 0 && (
        <ul className="approved-list">
          {designs.map((d) => (
            <WaitingRow key={d.task.uid} design={d} session={session} now={now} kinds={kinds} onDesign={onDesign} onTask={onTask} />
          ))}
        </ul>
      )}
    </div>
  );
}

/**
 * One design waiting on you, as the Decisions page and the rail's Read & decide both draw it: its
 * title, its repository, when it was submitted, where it came from and why only you can approve it,
 * then *Read & decide*. The title and the button both open the design in its own tab of the session
 * shown (`openRow`).
 */
export function WaitingRow({
  design: d,
  session,
  now,
  kinds,
  onDesign,
  onTask,
}: {
  readonly design: Omit<DecideRow, "here">;
  /** The session the page shows. */
  readonly session: string;
  readonly now: number;
  /** The strategies listing's operator decision kinds, in words. */
  readonly kinds: readonly { readonly kind: string; readonly describe: string }[] | undefined;
} & RowOpeners): React.JSX.Element {
  const open = (): void => openRow({ uid: d.task.uid, title: d.task.title, right: { kind: "you", what: "approve its design", key: "approve_design" } }, { onDesign, onTask });
  const from = fromWords(d, session);
  return (
    <li className="approved-entry waiting-row" data-waiting-task={d.task.uid}>
      <p className="approved-head">
        <button type="button" className="link task-link" onClick={open} data-morph={d.task.uid}>
          {d.task.title}
        </button>
        <span className="muted">
          {d.repo === null ? "" : ` · ${d.repo}`}
          {d.submitted_at === null ? " · " : ` · submitted ${ago(d.submitted_at, now)} · `}
          <Explained text={EXPLAIN.agents.waitingFrom(from)}>{from}</Explained>
          {" · "}
        </span>
        <span className="needs-text">
          <Explained text={EXPLAIN.agents.waitingWhy(d.operator_only, kinds)}>only you can approve it</Explained>
        </span>
        <span className="request-actions">
          <button type="button" className="bar-button primary" data-morph={d.task.uid} aria-description={EXPLAIN.sessions.decideDesign} onClick={open}>
            Read &amp; decide
          </button>
        </span>
      </p>
    </li>
  );
}
