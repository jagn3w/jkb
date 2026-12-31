import { useEffect, useMemo, useRef, useState } from "react";

import { designOutline, headText, partLineCount, type DesignOutline, type GoverningDesign, type WorkflowShown } from "@jkb/core";

import { measureLength } from "../design/measure";
import { MeasurePicker } from "../design/MeasurePicker";
import { useMeasure } from "../design/useMeasure";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { DecisionBar } from "./DecisionBar";
import { DesignHeading, DesignOutlineText, DesignText } from "./DesignText";

/** The kind jkb names a design that declared none of the operator's decisions. */
const UNDECLARED = "undeclared";

/** Where a part is drawn: in the card (the decisions, the questions) or as fold `n` of the design. */
type Place = { readonly in: "card"; readonly block: "decisions" | "questions" } | { readonly in: "fold"; readonly n: number };

/**
 * The design under the card: the words on its head line and its lead, open, then each part but the
 * card's as a fold of its own, closed, with Open all / Close all. `open` and `onOpen` are the tab's,
 * so Contents can open a fold.
 */
export function DesignFolds({
  outline,
  folds,
  open,
  onOpen,
}: {
  readonly outline: DesignOutline;
  readonly folds: readonly number[];
  readonly open: ReadonlySet<number>;
  readonly onOpen: (next: ReadonlySet<number>) => void;
}): React.JSX.Element {
  const words = headText(outline.head);
  const all = folds.length > 0 && folds.every((n) => open.has(n));
  return (
    <section className="design-parts" aria-label="The design">
      <div className="design-parts-head">
        <h3 className="design-card-label">The design</h3>
        {folds.length > 0 && (
          <button type="button" className="link" data-open-all={all ? "close" : "open"} onClick={() => onOpen(all ? new Set() : new Set(folds))}>
            {all ? "Close all" : "Open all"}
          </button>
        )}
      </div>
      {words !== "" && <DesignText part={{ heading: null, source: outline.head, lines: [{ kind: "text", text: words, indent: 0 }] }} />}
      {outline.lead !== null && <DesignText part={outline.lead} />}
      {folds.map((n) => {
        const part = outline.parts[n];
        if (part === undefined) return null;
        return (
          <details
            key={n}
            className="design-part"
            data-part={n}
            open={open.has(n)}
            onToggle={(e) => {
              const now = e.currentTarget.open;
              if (now === open.has(n)) return;
              const next = new Set(open);
              if (now) next.add(n);
              else next.delete(n);
              onOpen(next);
            }}
          >
            <summary>{part.heading !== null && <DesignHeading heading={part.heading} />}</summary>
            <DesignText part={part} heading={false} />
          </details>
        );
      })}
    </section>
  );
}

/**
 * The card a design waiting on you opens with, never folded: its summary, the decisions it declared
 * as chips, your decisions (its "Operator decisions:" paragraph, drawn here only), its open questions
 * with the answers it assumes, and its contents, each entry opening and showing its part.
 */
export function DesignCard({
  design,
  operatorOnly,
  outline,
  onGoTo,
}: {
  readonly design: GoverningDesign;
  readonly operatorOnly: WorkflowShown["operator_only"];
  readonly outline: DesignOutline;
  readonly onGoTo: (n: number) => void;
}): React.JSX.Element {
  return (
    <section className="design-card" aria-label="What it decides">
      {design.summary !== "" && <p className="review-summary design-card-summary">{design.summary}</p>}
      {operatorOnly.length > 0 && (
        <p className="design-decision-kinds">
          <span className="muted">Declared:</span>
          {operatorOnly.map((k) => (
            <Explained key={k.kind} className="decision-kind" text={EXPLAIN.sessions.declaredKind(k.describe)} data={{ "data-kind": k.kind }}>
              {k.kind}
            </Explained>
          ))}
          {operatorOnly.some((k) => k.kind === UNDECLARED) && <span className="muted">the designer declared nothing, so it counts as touching all of them</span>}
        </p>
      )}
      <div className="design-card-block" data-card="decisions">
        <h3 className="design-card-label">Your decisions</h3>
        {outline.decisions === null ? (
          <p className="muted">This design names none of your decisions</p>
        ) : (
          <DesignText part={outline.decisions} heading={false} />
        )}
      </div>
      <div className="design-card-block" data-card="questions">
        <h3 className="design-card-label">Open questions, with the answers it assumes</h3>
        {outline.questions === null ? <p className="muted">It lists no open questions</p> : <DesignText part={outline.questions} heading={false} />}
      </div>
      {outline.parts.length > 0 && (
        <nav className="design-card-block design-contents" aria-label="Contents">
          <h3 className="design-card-label">Contents</h3>
          <ul>
            {outline.parts.map((p, n) => (
              <li key={n}>
                <button type="button" className="link" data-goto={n} onClick={() => onGoTo(n)}>
                  {p.heading !== null && <DesignHeading heading={p.heading} />}
                </button>
                <span className="muted"> {partLineCount(p)}</span>
              </li>
            ))}
          </ul>
        </nav>
      )}
    </section>
  );
}

/**
 * The design as the sub-tab draws it, under the bar's marks: its card, the rest folded, and the
 * Design sections it replaced. Drawn from the whole text; the digest is still the whole text's:
 * folding changes what is drawn, never what is approved. `body` is the scrolling body Contents
 * scrolls in.
 */
function DesignBody({
  design,
  operatorOnly,
  body,
}: {
  readonly design: GoverningDesign;
  readonly operatorOnly: WorkflowShown["operator_only"];
  readonly body: React.RefObject<HTMLDivElement | null>;
}): React.JSX.Element {
  const outline = useMemo(() => designOutline(design.text, design.decisions_text), [design]);
  const earlier = useMemo(() => design.earlier.map((e) => designOutline(e, null)), [design]);
  // The parts drawn as folds: all but the card's.
  const folds = useMemo(() => outline.parts.flatMap((p, n) => (p === outline.decisions || p === outline.questions ? [] : [n])), [outline]);
  const [openParts, setOpenParts] = useState<ReadonlySet<number>>(new Set());
  // A changed design is a new outline: its folds start closed again.
  const digest = design.digest;
  useEffect(() => setOpenParts(new Set()), [digest]);
  const [jump, setJump] = useState<{ readonly place: Place; readonly seq: number } | undefined>(undefined);
  useEffect(() => {
    if (jump === undefined) return;
    const p = jump.place;
    const sel = p.in === "fold" ? `[data-part="${p.n}"]` : `[data-card="${p.block}"]`;
    body.current?.querySelector(sel)?.scrollIntoView({ block: "start", behavior: "smooth" });
  }, [jump, body]);
  const goTo = (n: number): void => {
    const part = outline.parts[n];
    const place: Place =
      part === outline.decisions ? { in: "card", block: "decisions" } : part === outline.questions ? { in: "card", block: "questions" } : { in: "fold", n };
    if (place.in === "fold" && !openParts.has(n)) setOpenParts(new Set([...openParts, n]));
    setJump({ place, seq: (jump?.seq ?? 0) + 1 });
  };
  return (
    <>
      <DesignCard design={design} operatorOnly={operatorOnly} outline={outline} onGoTo={goTo} />
      <DesignFolds outline={outline} folds={folds} open={openParts} onOpen={setOpenParts} />
      {earlier.length > 0 && (
        <details className="approved-fold design-decision-earlier">
          <summary>Earlier Design sections</summary>
          {earlier.map((e, i) => (
            <div key={i} className="design-earlier">
              <DesignOutlineText outline={e} />
            </div>
          ))}
        </details>
      )}
    </>
  );
}

/**
 * A design waiting on the operator, in its own tab (the Sessions tab design, "A design waiting on you
 * opens as a sub-tab too"): the sub-tab's chrome — its title, its reading measure, its close, the
 * task's governing design as a card and folds, and the Design sections it replaced — around
 * `DecisionBar`, the one implementation of the decision (Approve and Reject, each taking a note,
 * naming the digest of the text on screen), which reads the design as jkb serves it
 * (`workflow.show`) again whenever `version` changes.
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
  const { measure, setMeasure } = useMeasure();
  const body = useRef<HTMLDivElement>(null);
  return (
    <div className="review-run design-decision" aria-label={`The design of ${title}`}>
      <header className="overlay-head">
        <strong className="design-decision-title" data-morph-land={uid}>
          {title}
        </strong>
        <span className="muted">· design</span>
        <span className="spacer" />
        <MeasurePicker measure={measure} onPick={setMeasure} />
        <button type="button" className="bar-button" onClick={onClose} aria-label="Close the design">
          ×
        </button>
      </header>
      <DecisionBar
        uid={uid}
        version={version}
        mode="always"
        body={{ ref: body, "data-measure": measure, style: { "--design-measure": measureLength(measure) } as React.CSSProperties }}
      >
        {(design, operatorOnly) => <DesignBody design={design} operatorOnly={operatorOnly} body={body} />}
      </DecisionBar>
    </div>
  );
}
