import { useEffect, useRef, useState } from "react";

import type { Card, MoveOption } from "@jkb/core";

import { confirmKey } from "../confirm";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { PHASE_WORDS } from "../sessions/work";
import { readPhase } from "./board";

/** A stage in plain words. */
const words = (phase: string): string => PHASE_WORDS[phase] ?? phase.replaceAll("_", " ");

/**
 * A card's moves, as its ⋯ button or a right-click opens them: the alternative to dragging that needs
 * no pointer. A move the caller may make is a button; one it may not is listed with why, so the reason
 * is read before anything is sent. Escape closes it.
 */
export function MoveMenu({
  card,
  onPick,
  onClose,
}: {
  readonly card: Card;
  readonly onPick: (move: MoveOption) => void;
  readonly onClose: () => void;
}): React.JSX.Element {
  const first = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    first.current?.focus();
  }, []);
  useEffect(() => {
    const onKey = (e: KeyboardEvent): void => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      onClose();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);
  const moves = card.moves.filter((m) => m.to !== card.column);
  return (
    <div className="confirm-backdrop" onClick={onClose}>
      <div className="move-menu" role="menu" aria-label={`Moves for ${card.hold.title}`} onClick={(e) => e.stopPropagation()}>
        <p className="confirm-title">{card.hold.title}</p>
        {moves.length === 0 ? (
          <p className="muted">
            <Explained text={EXPLAIN.board.menu}>No moves from here.</Explained>
          </p>
        ) : (
          <ul className="move-menu-items">
            {moves.map((m, i) => (
              <li key={m.event}>
                <button
                  ref={i === 0 ? first : undefined}
                  type="button"
                  role="menuitem"
                  className="bar-button"
                  disabled={!m.allowed}
                  onClick={() => onPick(m)}
                  aria-description={EXPLAIN.board.event(m.event)}
                >
                  {m.event.replaceAll("_", " ")} → {words(m.to)}
                </button>
                {!m.allowed && (
                  <Explained text={EXPLAIN.board.refusedRole(m.refusal ?? "")} className="move-refused muted">
                    not yours
                  </Explained>
                )}
              </li>
            ))}
          </ul>
        )}
        <div className="confirm-buttons">
          <button type="button" className="bar-button" data-kind="keep" onClick={onClose} aria-description={EXPLAIN.board.keep}>
            Close
          </button>
        </div>
      </div>
    </div>
  );
}

/**
 * The confirm before a move: the task, the move (a choice when two land in one column), the stages it
 * goes from and to, what the move means, and a reason when the move needs one. Enter confirms, Escape
 * keeps. Confirming sends the one `workflow.fire`, naming the stage the card was read in.
 */
export function MoveConfirm({
  card,
  moves,
  onConfirm,
  onKeep,
}: {
  readonly card: Card;
  readonly moves: readonly MoveOption[];
  readonly onConfirm: (move: MoveOption, reason: string | undefined) => void;
  readonly onKeep: () => void;
}): React.JSX.Element {
  const [picked, setPicked] = useState<string>(moves[0]?.event ?? "");
  const [reason, setReason] = useState("");
  const confirmButton = useRef<HTMLButtonElement>(null);
  const reasonBox = useRef<HTMLTextAreaElement>(null);
  const move = moves.find((m) => m.event === picked) ?? moves[0];
  const ready = move !== undefined && (!move.needs_reason || reason.trim() !== "");
  useEffect(() => {
    if (move?.needs_reason === true) reasonBox.current?.focus();
    else confirmButton.current?.focus();
  }, [move?.needs_reason]);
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
  const confirm = (): void => {
    if (move !== undefined && ready) onConfirm(move, move.needs_reason ? reason.trim() : undefined);
  };
  return (
    <div className="confirm-backdrop">
      <form
        className="confirm-end move-confirm"
        role="alertdialog"
        aria-modal="true"
        aria-labelledby="move-confirm-title"
        onSubmit={(e) => {
          e.preventDefault();
          confirm();
        }}
      >
        <p id="move-confirm-title" className="confirm-title">
          {card.hold.title}
        </p>
        {moves.length > 1 && (
          <fieldset className="move-choices">
            <legend>
              <Explained text={EXPLAIN.board.choose}>Which move?</Explained>
            </legend>
            {moves.map((m) => (
              <label key={m.event}>
                <input type="radio" name="move" value={m.event} checked={picked === m.event} onChange={() => setPicked(m.event)} />
                {m.event.replaceAll("_", " ")}
              </label>
            ))}
          </fieldset>
        )}
        {move !== undefined && (
          <>
            <p className="confirm-detail">
              <Explained text={EXPLAIN.board.event(move.event)}>{move.event.replaceAll("_", " ")}</Explained>: {words(readPhase(card) ?? card.column)} → {words(move.to)}
            </p>
            {move.needs_reason && (
              <label className="move-reason">
                <Explained text={EXPLAIN.board.reason}>Why</Explained>
                <textarea
                  ref={reasonBox}
                  value={reason}
                  rows={3}
                  onChange={(e) => setReason(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && !e.shiftKey) {
                      e.preventDefault();
                      confirm();
                    }
                  }}
                />
              </label>
            )}
          </>
        )}
        <div className="confirm-buttons">
          <button ref={confirmButton} type="submit" className="bar-button" data-kind="end" disabled={!ready} aria-description={EXPLAIN.board.confirm}>
            Move
          </button>
          <button type="button" className="bar-button" data-kind="keep" onClick={onKeep} aria-description={EXPLAIN.board.keep}>
            Keep
          </button>
        </div>
      </form>
    </div>
  );
}
