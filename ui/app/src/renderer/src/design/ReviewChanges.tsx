import { useState } from "react";

import type { ReviewItem, SelfApproved } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";

/** Which push-back is being written: on one row, or on every change. */
type Drafting = { readonly key: string; readonly act: "request" | "undo" } | { readonly key: undefined; readonly act: "request" };

/**
 * *Review changes* (D53.5, "The operator reviews changes, not spans", and "Pushing back on a change
 * is a comment, not a revert"): every proposed change in the open design as a small diff in its
 * sentence — added words, struck-through words, or both. Each, new text included, is approved,
 * has changes requested (the text left as written, a comment thread holding an optional note), or
 * is undone (back to its approved words, or new text removed, the note a thread beside it). The
 * whole list is approved, or has changes requested, at once. Nothing here names a span: a change is
 * shown by its words. A change in text a plan step builds says so, since approving it reaches the
 * plan.
 */
export function ReviewChanges({
  items,
  busy,
  onShow,
  onApprove,
  onRequestChanges,
  onUndo,
  onApproveAll,
  onRequestChangesAll,
  onClose,
  marks = [],
  onConfirm,
}: {
  /** The changes, from the answer whose text is on screen; `undefined` while there is none. */
  readonly items: readonly ReviewItem[] | undefined;
  /** Changes approved by their own author, waiting for someone else's approval. */
  readonly marks?: readonly SelfApproved[];
  /** Approve a self-approved change too, which confirms it. */
  readonly onConfirm?: (mark: SelfApproved) => void;
  /** An action on this design is still being sent: every button waits. */
  readonly busy: boolean;
  /** Select the item's words in the document, and scroll to them. */
  readonly onShow: (item: ReviewItem) => void;
  readonly onApprove: (item: ReviewItem) => void;
  /** Each resolves `true` once done, so the note being written is put away only then. */
  readonly onRequestChanges: (item: ReviewItem, note: string) => Promise<boolean>;
  readonly onUndo: (item: ReviewItem, note: string) => Promise<boolean>;
  readonly onApproveAll: () => void;
  readonly onRequestChangesAll: (note: string) => Promise<boolean>;
  readonly onClose: () => void;
}): React.JSX.Element {
  const [drafting, setDrafting] = useState<Drafting | undefined>(undefined);
  const [note, setNote] = useState("");
  const count = items?.length;
  const open = (d: Drafting): void => {
    setDrafting(d);
    setNote("");
  };
  const send = (done: Promise<boolean>): void => {
    void done.then((ok) => {
      if (ok) setDrafting(undefined);
    });
  };
  const noteBox = (act: "request" | "undo", onSend: () => void): React.JSX.Element => (
    <form
      className="review-note"
      aria-label={act === "request" ? "Request changes" : "Undo"}
      onSubmit={(e) => {
        e.preventDefault();
        if (!busy) onSend();
      }}
      onKeyDown={(e) => {
        if (e.key === "Escape") {
          e.preventDefault();
          setDrafting(undefined);
        }
      }}
    >
      <textarea
        className="review-note-text"
        value={note}
        onChange={(e) => setNote(e.target.value)}
        placeholder="A note for the writer (optional)"
        rows={2}
        autoFocus
        aria-description={EXPLAIN.design.review.note}
      />
      <div className="review-change-actions">
        <button type="submit" className="bar-button" disabled={busy}>
          {act === "request" ? "Request changes" : "Undo"}
        </button>
        <button type="button" className="bar-button" onClick={() => setDrafting(undefined)}>
          Cancel
        </button>
      </div>
    </form>
  );
  return (
    <section className="review-changes" aria-label="Review changes" aria-busy={busy}>
      <header className="review-changes-head">
        {count === undefined ? (
          <span className="muted">Reading the changes…</span>
        ) : (
          <Explained text={EXPLAIN.design.review.count}>
            <span className="review-count" data-clean={count === 0}>
              {count === 0 ? "No changes to review" : count === 1 ? "1 change to review" : `${count} changes to review`}
            </span>
          </Explained>
        )}
        <span className="spacer" />
        <button type="button" className="bar-button" disabled={busy || !count} onClick={onApproveAll} aria-description={EXPLAIN.design.review.approveAll}>
          Approve all
        </button>
        <button
          type="button"
          className="bar-button"
          disabled={busy || !count}
          aria-expanded={drafting !== undefined && drafting.key === undefined}
          onClick={() => open({ key: undefined, act: "request" })}
          aria-description={EXPLAIN.design.review.requestAll}
        >
          Request changes on all
        </button>
        <button type="button" className="bar-button" onClick={onClose} aria-description={EXPLAIN.design.review.close}>
          Close
        </button>
      </header>
      {drafting !== undefined && drafting.key === undefined && count !== undefined && count > 0 && (
        <div className="review-change">{noteBox("request", () => send(onRequestChangesAll(note)))}</div>
      )}
      {marks.length > 0 && (
        <section className="review-self-approved" aria-label="Approved by their own author">
          <Explained text={EXPLAIN.design.review.selfApproved}>
            <span className="review-change-label" data-self-approved="true">
              {marks.length === 1 ? "1 change approved by its own author" : `${marks.length} changes approved by their own author`}
            </span>
          </Explained>
          <ol className="review-change-list">
            {marks.map((m) => (
              <li key={`${m.handle}:${m.at}`} className="review-change" data-kind="self-approved">
                <p className="review-change-diff">
                  <Diff before="" removed={m.removed} added={m.added} after="" />
                </p>
                <p className="muted">
                  approved by {m.approved_by}, who wrote it{m.authors.length > 1 ? ` with ${m.authors.filter((a) => a !== m.approved_by).join(", ")}` : ""}
                </p>
                {onConfirm !== undefined && (
                  <div className="review-change-actions">
                    <button
                      type="button"
                      className="bar-button"
                      disabled={busy}
                      onClick={() => onConfirm(m)}
                      aria-description={EXPLAIN.design.review.confirmSelfApproved}
                    >
                      Approve too
                    </button>
                  </div>
                )}
              </li>
            ))}
          </ol>
        </section>
      )}
      {count !== undefined && count > 0 && (
        <ol className="review-change-list">
          {items?.map((item) => {
            const here = drafting !== undefined && drafting.key === item.key ? drafting.act : undefined;
            return (
              <li key={item.key} className="review-change" data-kind={item.kind}>
                <div className="review-change-labels">
                  {item.kind === "new" && (
                    <Explained text={EXPLAIN.design.review.newText} className="review-change-label">
                      New text
                    </Explained>
                  )}
                  {item.kind === "edited" && (
                    <Explained text={EXPLAIN.design.review.edited} className="review-change-label">
                      Edited since approval
                    </Explained>
                  )}
                  {item.moved !== undefined && (
                    <Explained text={EXPLAIN.design.review.moved} className="review-change-label">
                      Moved
                    </Explained>
                  )}
                  {item.staged && (
                    <Explained text={EXPLAIN.design.review.staged} className="review-change-label" data={{ "data-staged": "true" }}>
                      In staged text
                    </Explained>
                  )}
                </div>
                <button type="button" className="review-change-diff" onClick={() => onShow(item)} aria-description={EXPLAIN.design.review.show}>
                  <Diff before={item.before} removed={item.removed} added={item.added} after={item.after} />
                </button>
                {item.moved !== undefined && (
                  <p className="review-change-moved">
                    {item.moved.removal ? "From: " : "To: "}
                    <Diff
                      before={item.moved.before}
                      removed={item.moved.removal ? item.moved.words : ""}
                      added={item.moved.removal ? "" : item.moved.words}
                      after={item.moved.after}
                    />
                  </p>
                )}
                {here === undefined ? (
                  <div className="review-change-actions">
                    <button
                      type="button"
                      className="bar-button"
                      disabled={busy}
                      onClick={() => onApprove(item)}
                      aria-description={
                        item.kind === "new" ? EXPLAIN.design.review.approveNew : item.kind === "edited" ? EXPLAIN.design.review.approveEdited : EXPLAIN.design.review.approve
                      }
                    >
                      Approve
                    </button>
                    <button
                      type="button"
                      className="bar-button"
                      disabled={busy}
                      onClick={() => open({ key: item.key, act: "request" })}
                      aria-description={EXPLAIN.design.review.request}
                    >
                      Request changes
                    </button>
                    {/* Undo inverts one change, or removes new text; nothing rewinds a passage edited since approval. */}
                    {item.kind !== "edited" && (
                      <button
                        type="button"
                        className="bar-button"
                        disabled={busy}
                        onClick={() => open({ key: item.key, act: "undo" })}
                        aria-description={item.kind === "new" ? EXPLAIN.design.review.undoNew : EXPLAIN.design.review.undo}
                      >
                        Undo
                      </button>
                    )}
                  </div>
                ) : (
                  noteBox(here, () => send(here === "request" ? onRequestChanges(item, note) : onUndo(item, note)))
                )}
              </li>
            );
          })}
        </ol>
      )}
    </section>
  );
}

/** A change in its sentence: removed words struck through, added words marked as added. */
function Diff({ before, removed, added, after }: { before: string; removed: string; added: string; after: string }): React.JSX.Element {
  return (
    <span className="review-diff">
      {before}
      {removed !== "" && <del className="review-removed">{removed}</del>}
      {added !== "" && <ins className="review-added">{added}</ins>}
      {after}
    </span>
  );
}
