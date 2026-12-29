import { useEffect, useState } from "react";

import { decodeWorkflowMove, decodeWorkflowShown, boardOps, type WorkflowShown } from "@jkb/core";

import { ClickGate } from "../executions/queue";
import { EscapedPre } from "../executions/Escaped";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { answerWords, changedSince, decisionButtons, decisionOp, isDesignChanged, type DesignDecisionEvent } from "./decideDesign";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/** One gate for the window: a design is approved or rejected once, however fast the clicks. */
const GATE = new ClickGate();

/** The kind jkb names a design that declared none of the operator's decisions. */
const UNDECLARED = "undeclared";

/**
 * A design waiting on the operator, in its own tab (the Sessions tab design, "A design waiting on you
 * opens as a sub-tab too"): the task's governing design as jkb serves it (`workflow.show`), read
 * again whenever `version` changes, with Approve and Reject, each taking a note. A decision names the
 * digest of the text on screen; one refused because the design changed reads it again, keeps the
 * note, and marks the text changed.
 */
export function DesignDecision({
  uid,
  title,
  version,
  onClose,
}: {
  readonly uid: string;
  readonly title: string;
  /** Changes whenever the session's feed says the task moved or changed: the design is read again. */
  readonly version: string;
  readonly onClose: () => void;
}): React.JSX.Element {
  const [shown, setShown] = useState<WorkflowShown | undefined>(undefined);
  const [failed, setFailed] = useState<string | undefined>(undefined);
  // The digest the tab first showed: what "changed since you opened it" is judged against.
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
      const digest = w.value.design?.digest;
      if (digest !== undefined) setOpened((o) => o ?? digest);
    });
    return () => {
      live = false;
    };
  }, [uid, version, reads]);

  const design = shown?.design ?? null;
  const buttons = decisionButtons(shown, note, busy);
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
      } else {
        setAnswer({ text: r.error.message, ok: false });
      }
      // Read again either way: a refusal because the design changed shows the new text, marked.
      if (!r.ok && !isDesignChanged(r.error.code)) return;
      setReads((n) => n + 1);
    } finally {
      GATE.release(uid);
      setBusy(false);
    }
  };

  return (
    <div className="review-run design-decision" aria-label={`The design of ${title}`}>
      <header className="overlay-head">
        <strong className="design-decision-title" data-morph-land={uid}>
          {title}
        </strong>
        <span className="muted">· design</span>
        <span className="spacer" />
        <button type="button" className="bar-button" onClick={onClose} aria-label="Close the design">
          ×
        </button>
      </header>
      <div className="overlay-body">
        {failed !== undefined && <p className="requests-failed">Cannot read the design: {failed}</p>}
        {shown === undefined && failed === undefined && <p className="muted">Reading the design…</p>}
        {design !== null && (
          <>
            {design.summary !== "" && <p className="review-summary">Summary: {design.summary}</p>}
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
            {design.decisions_text !== null && <EscapedPre text={design.decisions_text} className="design-decision-declared" />}
            {changed && (
              <p className="request-unverified design-decision-changed" role="status">
                changed since you opened it
              </p>
            )}
            <EscapedPre text={design.text} className="design-decision-text" />
            {design.earlier.length > 0 && (
              <details className="approved-fold design-decision-earlier">
                <summary>Earlier Design sections</summary>
                {design.earlier.map((e, i) => (
                  <EscapedPre key={i} text={e} className="design-decision-text" />
                ))}
              </details>
            )}
          </>
        )}
        {answer !== undefined && (
          <p className={answer.ok ? "request-started" : "request-said"} role="status">
            {answer.text}
          </p>
        )}
      </div>
      <footer className="overlay-foot design-decision-foot">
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
      </footer>
    </div>
  );
}
