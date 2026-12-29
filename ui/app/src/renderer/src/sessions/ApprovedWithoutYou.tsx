import { useState } from "react";

import { phaseWord, revisitWords, roleWord, strategyLabel, type Approval } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { shortSpan } from "./workspace";

/** The section id the header's "N approved without you" scrolls to. */
export const SECTION_APPROVED = "agents-rules-approved";

/** "12m ago", from an RFC 3339 instant; the instant itself when it cannot be read. */
function ago(at: string, now: number): string {
  const ms = Date.parse(at);
  return Number.isFinite(ms) ? `${shortSpan(now - ms)} ago` : at;
}

/** The roles a stored label names (`coordinator`, or comma-joined), in words. */
function rolesWords(role: string): string {
  return role
    .split(",")
    .map((r) => roleWord(r.trim()))
    .join(", ");
}

/** One approval: what it was, why nothing waited on you, the design and its change, and Revisit. */
function Entry({
  a,
  fresh,
  now,
  onTask,
  onRevisit,
  busy,
}: {
  readonly a: Approval;
  readonly fresh: boolean;
  readonly now: number;
  readonly onTask: (uid: string) => void;
  readonly onRevisit: (a: Approval, note: string) => void;
  readonly busy: boolean;
}): React.JSX.Element {
  const [asking, setAsking] = useState(false);
  const [note, setNote] = useState("");
  const strategy = strategyLabel(a.strategy.version === null ? a.strategy.name : `${a.strategy.name}@${a.strategy.version}`);
  const consequence = revisitWords(a.revisit, a.building_since === null ? undefined : ago(a.building_since, now));
  const cancelled = a.phase === "cancelled";
  return (
    <li className="approved-entry" data-row={a.row} data-new={fresh ? "true" : undefined}>
      <p className="approved-head">
        <button type="button" className="link task-link" onClick={() => onTask(a.task.uid)} data-morph={a.task.uid}>
          {a.task.title}
        </button>
        {fresh && (
          <span className="approved-new">
            {" "}
            <Explained text={EXPLAIN.agents.approvedNew}>new</Explained>
          </span>
        )}
        <span className="muted">
          {" "}
          · approved {ago(a.at, now)} by {a.session_name ?? "this session"} ({rolesWords(a.role)})
        </span>
      </p>
      <p className="approved-now">
        Now: <strong>{phaseWord(a.phase)}</strong>
      </p>
      <p className="approved-why">
        <Explained text={EXPLAIN.agents.whyWithoutYou}>Why without you</Explained>: {strategy} lets the {rolesWords(a.role)} approve designs
      </p>
      {a.operator_decisions === null ? (
        <p className="muted approved-decisions" data-decisions="none">
          This design did not say which of your decisions it touches
        </p>
      ) : (
        <pre className="approved-decisions">{a.operator_decisions}</pre>
      )}
      <details className="approved-fold" data-fold="design">
        <summary>The design</summary>
        <pre className="approved-design">{a.design}</pre>
      </details>
      <details className="approved-fold" data-fold="diff">
        <summary>What changed</summary>
        {a.earlier === null ? (
          <p className="muted">The first design for this task</p>
        ) : (
          <pre className="approved-diff">
            {a.diff.map((l, i) => (
              <span key={i} className={`diff-line diff-${l.kind}`}>
                {l.kind === "added" ? "+ " : l.kind === "removed" ? "- " : "  "}
                {l.text}
                {"\n"}
              </span>
            ))}
          </pre>
        )}
      </details>
      {!cancelled && consequence === undefined && a.revisit.refusal !== null && <p className="muted approved-revisit">{a.revisit.refusal}</p>}
      {!cancelled && consequence !== undefined && (
        <div className="approved-revisit" data-outcome={a.revisit.outcome}>
          <p className="muted">{consequence}</p>
          {!asking ? (
            <button
              type="button"
              className="bar-button"
              disabled={!a.revisit.allowed || busy}
              aria-description={a.revisit.allowed ? EXPLAIN.agents.revisit : (a.revisit.refusal ?? EXPLAIN.agents.revisit)}
              onClick={() => setAsking(true)}
            >
              Revisit…
            </button>
          ) : (
            <div className="approved-confirm">
              <label>
                A note for whoever takes it up (optional)
                <textarea value={note} rows={2} onChange={(e) => setNote(e.target.value)} />
              </label>
              <button
                type="button"
                className="bar-button"
                disabled={busy}
                onClick={() => {
                  onRevisit(a, note);
                  setAsking(false);
                }}
              >
                {a.revisit.outcome === "returned" ? "Send back to you" : "File a change"}
              </button>{" "}
              <button type="button" className="link" onClick={() => setAsking(false)}>
                Keep as approved
              </button>
            </div>
          )}
        </div>
      )}
    </li>
  );
}

/**
 * **Approved without you** (the Sessions design): the designs this session approved because its
 * strategy let it, newest first, read after the fact and never a gate. `approvals` is jkb's answer
 * (`workflow.approvals`), `undefined` while it is read; `fresh` says which rows are new to you, as
 * they were when the page opened. What Revisit would do, and whether you may, is jkb's verdict.
 */
export function ApprovedWithoutYou({
  approvals,
  error,
  fresh,
  now,
  onTask,
  onRevisit,
  busy,
  notice,
}: {
  readonly approvals: readonly Approval[] | undefined;
  readonly error: string | undefined;
  readonly fresh: (a: Approval) => boolean;
  readonly now: number;
  readonly onTask: (uid: string) => void;
  readonly onRevisit: (a: Approval, note: string) => void;
  readonly busy: boolean;
  /** What the last Revisit did, or why it was refused. */
  readonly notice: string | undefined;
}): React.JSX.Element {
  return (
    <div className="approved-without-you" id={SECTION_APPROVED} aria-label="Approved without you">
      <h4>
        <Explained text={EXPLAIN.agents.approvedWithoutYou}>Approved without you</Explained>
      </h4>
      {notice !== undefined && (
        <p className="design-notice" role="status">
          {notice}
        </p>
      )}
      {error !== undefined && <p className="error">{error}</p>}
      {approvals === undefined && error === undefined && <p className="muted">Reading what this session approved…</p>}
      {approvals !== undefined && approvals.length === 0 && <p className="muted" data-approved="none">No design approved without you in this session.</p>}
      {approvals !== undefined && approvals.length > 0 && (
        <ul className="approved-list">
          {approvals.map((a) => (
            <Entry key={a.row} a={a} fresh={fresh(a)} now={now} onTask={onTask} onRevisit={onRevisit} busy={busy} />
          ))}
        </ul>
      )}
    </div>
  );
}
