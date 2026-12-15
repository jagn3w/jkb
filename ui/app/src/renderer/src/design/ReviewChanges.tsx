import type { ReviewItem } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";

/**
 * *Review changes* (D53.5, "The operator reviews changes, not spans"): every proposed change in the
 * open design as a small diff in its sentence — added words, struck-through words, or both — each
 * approved or sent back on its own, or all approved at once. Nothing here names a span: a change is
 * shown by its words, and the handle the approval sends comes from jkb's answer. A change in text a
 * plan step builds says so, since approving it reaches the plan.
 */
export function ReviewChanges({
  items,
  busy,
  onShow,
  onApprove,
  onSendBack,
  onApproveAll,
  onClose,
}: {
  /** The changes, from the answer whose text is on screen; `undefined` while there is none. */
  readonly items: readonly ReviewItem[] | undefined;
  /** An action on this design is still being sent: every button waits. */
  readonly busy: boolean;
  /** Select the item's words in the document, and scroll to them. */
  readonly onShow: (item: ReviewItem) => void;
  readonly onApprove: (item: ReviewItem) => void;
  readonly onSendBack: (item: ReviewItem) => void;
  readonly onApproveAll: () => void;
  readonly onClose: () => void;
}): React.JSX.Element {
  const count = items?.length;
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
        <button
          type="button"
          className="bar-button"
          disabled={busy || !count}
          onClick={onApproveAll}
          aria-description={EXPLAIN.design.review.approveAll}
        >
          Approve all
        </button>
        <button type="button" className="bar-button" onClick={onClose} aria-description={EXPLAIN.design.review.close}>
          Close
        </button>
      </header>
      {count !== undefined && count > 0 && (
        <ol className="review-change-list">
          {items?.map((item) => (
            <li key={item.key} className="review-change" data-kind={item.kind}>
              <div className="review-change-labels">
                {item.kind === "new" && (
                  <Explained text={EXPLAIN.design.review.newText} className="review-change-label">
                    New text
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
              {item.change !== undefined ? (
                <div className="review-change-actions">
                  <button
                    type="button"
                    className="bar-button"
                    disabled={busy}
                    onClick={() => onApprove(item)}
                    aria-description={EXPLAIN.design.review.approve}
                  >
                    Approve
                  </button>
                  <button
                    type="button"
                    className="bar-button"
                    disabled={busy}
                    onClick={() => onSendBack(item)}
                    aria-description={EXPLAIN.design.review.sendBack}
                  >
                    Send back
                  </button>
                </div>
              ) : (
                <p className="review-change-actions muted">Approved with Approve all, or select it and choose Approve.</p>
              )}
            </li>
          ))}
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
