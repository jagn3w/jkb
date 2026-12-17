import { useEffect, useMemo, useRef, useState } from "react";

import { useNeedsInput } from "../sessions/NeedsInputProvider";
import { useTerminals } from "../terminal/TerminalProvider";
import { askMessage, askNewSpec, askRunning, askTargets, notifyBlocked, referenceWords, TYPED_WAITS, type AskReference } from "./ask";

/** What is asked about: where the selection is, the selected text, and where a new session starts. */
export interface Ask {
  readonly ref: AskReference;
  readonly selection: string;
  /** Where a new session starts, as the container spells it; `undefined` when it cannot start one. */
  readonly newCwd: string | undefined;
  /** That place in words, for the choice: the checkout, or the design's repository. */
  readonly newWhere: string;
}

/** The choice: a running session's terminal, or a new session. */
type Pick = { readonly kind: "new" } | { readonly kind: "session"; readonly key: number };

/** The selection as the dialog shows it: its first lines, so a long one does not fill the window. */
const PREVIEW_LINES = 12;

function preview(text: string): string {
  const lines = text.replace(/\n+$/, "").split("\n");
  return lines.length <= PREVIEW_LINES ? lines.join("\n") : `${lines.slice(0, PREVIEW_LINES).join("\n")}\n… ${lines.length - PREVIEW_LINES} more lines`;
}

/**
 * *Ask a session…* (the Code tab design, "Ask a session about a selection"): the question, and who
 * is asked — one of the sessions this app is running, or a new one. The message goes in as the
 * operator typing: pasted into that session's input, its terminal brought forward, and sent by the
 * operator's own Enter there (the app never presses it); or as a new session's first prompt, started
 * in the Sessions tab. The dialog says so before it is pressed, and that a session in the middle of a
 * turn reads it when the turn ends. Escape closes it, sending nothing.
 */
export function AskDialog({ ask, onClose }: { readonly ask: Ask; readonly onClose: () => void }): React.JSX.Element {
  const terminals = useTerminals();
  const needs = useNeedsInput();
  /** The latest notifications, for the check made at the paste. */
  const needsNow = useRef(needs);
  needsNow.current = needs;
  const targets = useMemo(() => askTargets(terminals.state.entries), [terminals.state.entries]);
  const [question, setQuestion] = useState("");
  const [pick, setPick] = useState<Pick>({ kind: "new" });
  const [problem, setProblem] = useState<string | undefined>(undefined);
  const box = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    box.current?.focus();
  }, []);
  // Escape from anywhere in the window closes, ahead of anything else that would take the key.
  useEffect(() => {
    const onKey = (e: KeyboardEvent): void => {
      if (e.key !== "Escape" && e.key !== "Esc") return;
      e.preventDefault();
      e.stopPropagation();
      onClose();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);

  // A session picked that has since ended, or left the pane, is no longer offered: back to a new one.
  const picked = pick.kind === "session" ? targets.find((t) => t.key === pick.key) : undefined;
  const choice: Pick = pick.kind === "session" && picked === undefined ? { kind: "new" } : pick;
  const blocked = picked === undefined ? undefined : notifyBlocked(picked.session, needs.records);
  const canSend = question.trim() !== "" && blocked === undefined && (choice.kind === "session" || ask.newCwd !== undefined);

  const send = (): void => {
    setProblem(undefined);
    const built = askMessage(ask.ref, ask.selection, question);
    if (!built.ok) {
      setProblem(built.why);
      return;
    }
    if (choice.kind === "new") {
      if (ask.newCwd === undefined) {
        setProblem(`A new session cannot start: ${ask.newWhere} is not under the repos folder the container sees.`);
        return;
      }
      const roots = terminals.roots;
      if (roots === undefined) {
        setProblem("The terminal is not ready yet.");
        return;
      }
      terminals.open(askNewSpec(ask.ref, ask.newCwd, built.message, crypto.randomUUID()), "pane");
      onClose();
      return;
    }
    const target = targets.find((t) => t.key === choice.key);
    const session = target === undefined ? undefined : terminals.session(target.key);
    if (target === undefined || session === undefined) {
      setProblem("That session is no longer running here.");
      return;
    }
    // The notifications as they stand at the paste, not as they stood when the dialog drew.
    const asked = target.session;
    const done = askRunning(
      target,
      session.keyboard(),
      built.message,
      () => notifyBlocked(asked, needsNow.current.records),
      (key) => terminals.select(key),
    );
    if (!done.ok) {
      setProblem(done.why);
      return;
    }
    onClose();
  };

  return (
    <div className="confirm-backdrop">
      <div className="ask-dialog" role="dialog" aria-modal="true" aria-labelledby="ask-title">
        <p id="ask-title" className="confirm-title">
          Ask a session
        </p>
        <p className="confirm-detail muted">{referenceWords(ask.ref)}:</p>
        <pre className="ask-selection">{preview(ask.selection)}</pre>
          <label className="ask-question">
            Your question
            <textarea
              ref={box}
              rows={4}
              value={question}
              onChange={(e) => setQuestion(e.target.value)}
              onKeyDown={(e) => {
                // ⌘/Ctrl-Enter asks; a plain Enter is a new line of the question.
                if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
                  e.preventDefault();
                  if (canSend) send();
                }
              }}
            />
          </label>
          <fieldset className="ask-targets">
            <legend>Ask</legend>
            {targets.map((t) => {
              const why = notifyBlocked(t.session, needs.records);
              return (
                <label key={t.key} className="ask-target" data-blocked={why === undefined ? undefined : "true"}>
                  <input
                    type="radio"
                    name="ask-target"
                    checked={choice.kind === "session" && choice.key === t.key}
                    disabled={why !== undefined}
                    onChange={() => setPick({ kind: "session", key: t.key })}
                  />
                  <span>
                    {t.title}
                    {why !== undefined && <span className="ask-why muted"> — {why}</span>}
                  </span>
                </label>
              );
            })}
            <label className="ask-target" data-blocked={ask.newCwd === undefined ? "true" : undefined}>
              <input type="radio" name="ask-target" checked={choice.kind === "new"} disabled={ask.newCwd === undefined} onChange={() => setPick({ kind: "new" })} />
              <span>
                A new session, in {ask.newWhere}
                {ask.newCwd === undefined && <span className="ask-why muted"> — not under the repos folder the container sees</span>}
              </span>
            </label>
            {targets.length === 0 && <p className="ask-why muted">No session is running in this app, so a new one is started.</p>}
          </fieldset>
          {problem !== undefined && (
            <p className="ask-problem" role="alert">
              {problem}
            </p>
          )}
        {choice.kind === "session" && <p className="confirm-detail muted">{TYPED_WAITS}</p>}
        <div className="confirm-buttons">
          <button type="button" className="bar-button" onClick={onClose}>
            Cancel
          </button>
          <button type="button" className="bar-button" data-kind="keep" disabled={!canSend} onClick={send}>
            {choice.kind === "new" ? "Start the session" : "Type it into the session"}
          </button>
        </div>
      </div>
    </div>
  );
}
