import { useEffect, useRef } from "react";

import { confirmKey } from "./confirm";

/**
 * A confirm before ending something that may be working: a Claude session (*End session…*) or a shell
 * with a program running (its ×). Modal over the window. *Keep* is the default and takes the focus;
 * Escape keeps (`confirmKey`); only a press of the end button ends.
 */
export function ConfirmEnd({
  title,
  detail,
  keepLabel,
  endLabel,
  onKeep,
  onEnd,
}: {
  readonly title: string;
  readonly detail?: string;
  readonly keepLabel: string;
  readonly endLabel: string;
  readonly onKeep: () => void;
  readonly onEnd: () => void;
}): React.JSX.Element {
  const keep = useRef<HTMLButtonElement>(null);
  // *Keep* is the default: it takes the focus, so Enter keeps too.
  useEffect(() => {
    keep.current?.focus();
  }, []);
  // Escape from anywhere in the window keeps, ahead of anything else that would take the key.
  useEffect(() => {
    const onKey = (e: KeyboardEvent): void => {
      if (confirmKey(e.key) !== "keep") return;
      e.preventDefault();
      e.stopPropagation();
      onKeep();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onKeep]);
  return (
    <div className="confirm-backdrop">
      <div className="confirm-end" role="alertdialog" aria-modal="true" aria-labelledby="confirm-end-title" aria-describedby="confirm-end-detail">
        <p id="confirm-end-title" className="confirm-title">
          {title}
        </p>
        {detail !== undefined && (
          <p id="confirm-end-detail" className="confirm-detail muted">
            {detail}
          </p>
        )}
        <div className="confirm-buttons">
          <button type="button" className="bar-button" data-kind="end" onClick={onEnd}>
            {endLabel}
          </button>
          <button ref={keep} type="button" className="bar-button" data-kind="keep" onClick={onKeep}>
            {keepLabel}
          </button>
        </div>
      </div>
    </div>
  );
}
