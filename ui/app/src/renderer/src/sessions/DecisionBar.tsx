import { useEffect, useRef, useState } from "react";

import { decodeWorkflowMove, decodeWorkflowShown, boardOps, type GoverningDesign, type WorkflowShown } from "@jkb/core";

import { ClickGate } from "../executions/queue";
import { EscapedPre } from "../executions/Escaped";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { answerWords, changedSince, decisionButtons, decisionOp, decisionShown, isDesignChanged, READING_NEW_TEXT, screenHeld, type DesignDecisionEvent } from "./decideDesign";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/** One gate for the window: a design is approved or rejected once, however fast the clicks, wherever it is drawn. */
const GATE = new ClickGate();

/** The kind jkb names a design that declared none of the operator's decisions. */
const UNDECLARED = "undeclared";

/**
 * The decision on a design waiting on the operator, the one implementation of it (the Code Factory
 * design, "The Tasks pane is `task.show` and `task.edit`"): the task's governing design as jkb serves
 * it (`workflow.show`), read again whenever `version` changes and after a decision, with the declared
 * kinds, the "changed since you opened it" mark, a note, Approve and Reject, the answer and the line
 * that says why neither is offered. A decision names the digest of the text read; one refused because
 * the design changed reads it again, keeps the note, and marks the text changed. Its rules are
 * `decideDesign.ts`'s.
 *
 * - `always`: a session's design sub-tab (`DesignDecision`), which draws the design (its card and
 *   folds) through `children` between the "changed since you opened it" mark and the answer, the note
 *   and buttons in the sub-tab's footer. `body` goes on the scrolling body the design is drawn in.
 *   The card draws the summary, the declared kinds and the decisions, so the bar does not.
 * - `when-waiting`: any pane that opens a task (the Design tab's Tasks pane). Nothing is drawn until a
 *   read says the task waits on a decision the operator may make here (`decisionShown`); from then on
 *   the bar stays, so the answer and the "no longer waiting" line are seen, without the note and
 *   buttons, which have nothing left to decide. The task's text is the pane's own, so the bar does
 *   not repeat it: *Read the design* (`onReadDesign`) scrolls to it. Because the operator decides on
 *   the pane's text, not the bar's, Approve and Reject are held until the design that text governs
 *   by is jkb's, word for word (`screenHeld` over `screen`): when it is not — a stale refusal, or a
 *   design changed since the pane read the task — the bar asks the pane to read it again
 *   (`onStale`), and the pane's next read bumps `version`, so the bar reads the design after the text.
 */
export function DecisionBar({
  uid,
  version,
  mode,
  onDecided,
  onReadDesign,
  body,
  children,
  screen,
  onStale,
}: {
  readonly uid: string;
  /** Changes whenever what shows the task says it moved or changed: the design is read again. */
  readonly version: string | number;
  readonly mode: "always" | "when-waiting";
  /** After jkb answered a decision: whatever shows the task reads it again. */
  readonly onDecided?: () => void;
  /** `when-waiting`: show the design in the task's own text. */
  readonly onReadDesign?: () => void;
  /** `always`: the scrolling body's attributes (the sub-tab's reading measure, its scroll target). */
  readonly body?: { readonly ref?: React.Ref<HTMLDivElement>; readonly style?: React.CSSProperties; readonly "data-measure"?: string };
  /** `always`: the design, drawn under the changed mark, with the kinds it declared. */
  readonly children?: (design: GoverningDesign, operatorOnly: WorkflowShown["operator_only"]) => React.ReactNode;
  /** `when-waiting`: the task's text on screen (`undefined` while it is read), and whether it is the operator's unsaved edit. */
  readonly screen?: { readonly text: string; readonly draft: boolean } | undefined;
  /** `when-waiting`: read the task's text again, because the design changed under it. */
  readonly onStale?: () => void;
}): React.JSX.Element | null {
  const [shown, setShown] = useState<WorkflowShown | undefined>(undefined);
  const [failed, setFailed] = useState<string | undefined>(undefined);
  // Whether a read said it waits on the operator: the `when-waiting` bar stays from then on.
  const [seenWaiting, setSeenWaiting] = useState(false);
  // The digest the bar first showed: what "changed since you opened it" is judged against.
  const [opened, setOpened] = useState<string | undefined>(undefined);
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  const [answer, setAnswer] = useState<{ readonly text: string; readonly ok: boolean } | undefined>(undefined);
  const [reads, setReads] = useState(0);
  useEffect(() => {
    let live = true;
    void op(boardOps.show(uid)).then((r) => {
      if (!live) return;
      const w = decodeWorkflowShown(r);
      if (!w.ok) {
        setFailed(w.error.message);
        return;
      }
      setFailed(undefined);
      setShown(w.value);
      setSeenWaiting((seen) => decisionShown(w.value, seen));
      const digest = w.value.design?.digest;
      if (digest !== undefined) setOpened((o) => o ?? digest);
    });
    return () => {
      live = false;
    };
  }, [uid, version, reads]);

  const design = shown?.design ?? null;
  // The pane's text must govern by jkb's design before anything is decided on it.
  const held = mode === "when-waiting" && design !== null ? screenHeld(screen, design) : undefined;
  const buttons = decisionButtons(shown, note, busy, held);
  // A design the text on screen does not show is read into the pane once per digest: the pane's
  // read bumps `version`, and the bar reads the design again after it.
  const asked = useRef<string | undefined>(undefined);
  const stale = held === READING_NEW_TEXT && screen !== undefined ? design?.digest : undefined;
  useEffect(() => {
    if (stale === undefined || asked.current === stale) return;
    asked.current = stale;
    onStale?.();
  }, [stale, onStale]);
  const changed = changedSince(opened, design?.digest);
  const decide = async (event: DesignDecisionEvent): Promise<void> => {
    if (design === null || !GATE.take(uid)) return;
    setBusy(true);
    setAnswer(undefined);
    try {
      const r = decodeWorkflowMove(await op(decisionOp(uid, event, note, design.digest)));
      if (r.ok) {
        setAnswer(answerWords(event, r.value));
        if (r.value.moved) setNote("");
        onDecided?.();
      } else {
        setAnswer({ text: r.error.message, ok: false });
      }
      // Read again either way: a refusal because the design changed shows the new text, marked. In
      // the pane the text is the pane's, so it is read again too, and the decision held until it is.
      if (!r.ok && !isDesignChanged(r.error.code)) return;
      if (!r.ok) onStale?.();
      setReads((n) => n + 1);
    } finally {
      GATE.release(uid);
      setBusy(false);
    }
  };

  const changedMark = changed && (
    <p className="request-unverified design-decision-changed" role="status">
      changed since you opened it
    </p>
  );
  const marks = (d: GoverningDesign): React.JSX.Element => (
    <>
      {d.summary !== "" && <p className="review-summary">Summary: {d.summary}</p>}
      {shown !== undefined && shown.operator_only.length > 0 && (
        <p className="design-decision-kinds">
          <span className="muted">Declared:</span>
          {shown.operator_only.map((k) => (
            <Explained key={k.kind} className="decision-kind" text={EXPLAIN.sessions.declaredKind(k.describe)} data={{ "data-kind": k.kind }}>
              {k.kind}
            </Explained>
          ))}
          {shown.operator_only.some((k) => k.kind === UNDECLARED) && <span className="muted">the designer declared nothing, so it counts as touching all of them</span>}
        </p>
      )}
      {d.decisions_text !== null && <EscapedPre text={d.decisions_text} className="design-decision-declared" />}
      {changedMark}
    </>
  );
  const said = answer !== undefined && (
    <p className={answer.ok ? "request-started" : "request-said"} role="status">
      {answer.text}
    </p>
  );
  const controls = (
    <>
      <label className="design-decision-note">
        <span className="sr-only">Your note for the designer</span>
        <textarea value={note} rows={2} placeholder="Your note: needed to reject, optional to approve" onChange={(e) => setNote(e.target.value)} />
      </label>
      <button
        type="button"
        className="bar-button primary"
        disabled={!buttons.approve.enabled}
        aria-description={buttons.approve.why ?? EXPLAIN.sessions.approveDesign}
        onClick={() => void decide("approve_design")}
      >
        Approve
      </button>
      <button type="button" className="bar-button" disabled={!buttons.reject.enabled} aria-description={buttons.reject.why ?? EXPLAIN.sessions.rejectDesign} onClick={() => void decide("reject_design")}>
        Reject
      </button>
      {buttons.blocked !== undefined && <span className="request-blocked">{buttons.blocked}</span>}
      {held !== undefined && buttons.blocked === undefined && (
        <span className="muted decision-held" role="status">
          {held}
        </span>
      )}
    </>
  );

  if (mode === "always") {
    return (
      <>
        <div {...body} className="overlay-body design-decision-body">
          {failed !== undefined && <p className="requests-failed">Cannot read the design: {failed}</p>}
          {shown === undefined && failed === undefined && <p className="muted">Reading the design…</p>}
          {changedMark}
          {design !== null && children?.(design, shown?.operator_only ?? [])}
          {said}
        </div>
        <footer className="overlay-foot design-decision-foot">{controls}</footer>
      </>
    );
  }

  if (!decisionShown(shown, seenWaiting)) return null;
  // Decided here or elsewhere since: what happened and why nothing is left to decide, no controls.
  const waiting = buttons.blocked === undefined;
  return (
    <section className="decision-bar" aria-label="The design decision" data-waiting={waiting}>
      <header className="decision-bar-head">
        <Explained text={EXPLAIN.design.waitingOnYouDesign} className="decision-bar-title">
          {waiting ? "Waiting on you: approve this design" : "Design decision"}
        </Explained>
        <span className="spacer" />
        {waiting && onReadDesign !== undefined && (
          <button type="button" className="link" onClick={onReadDesign} aria-description={EXPLAIN.design.readTheDesign}>
            Read the design
          </button>
        )}
      </header>
      {failed !== undefined && <p className="requests-failed">Cannot read the design: {failed}</p>}
      {design !== null && marks(design)}
      {said}
      {waiting ? (
        <div className="decision-bar-controls design-decision-foot">{controls}</div>
      ) : (
        // After a decision made here its answer says it all; otherwise, why nothing is left to decide.
        answer?.ok !== true && <p className="muted decision-bar-moved">{buttons.blocked}</p>
      )}
    </section>
  );
}
