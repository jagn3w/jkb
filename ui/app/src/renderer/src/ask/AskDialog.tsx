import type { SessionCard } from "@jkb/core";
import { useEffect, useMemo, useRef, useState } from "react";

import { EXPLAIN } from "../explain";
import { Explained } from "../Explained";
import { useNeedsInput } from "../sessions/NeedsInputProvider";
import { shortSpan } from "../sessions/workspace";
import { useTerminals } from "../terminal/TerminalProvider";
import { askMessage, askNewSpec, askRunning, askTargets, notifyBlocked, referenceWords, TYPED_WAITS, type AskReference, type AskTarget } from "./ask";
import { askChoices, loadAskFacts, pickOf, type AskChoice, type AskPick, type AskState, type SuggestedWhy } from "./choices";

/** What is asked about: where the selection is, the selected text, and where a new session starts. */
export interface Ask {
  readonly ref: AskReference;
  readonly selection: string;
  /** Where a new session starts, as the container spells it; `undefined` when it cannot start one. */
  readonly newCwd: string | undefined;
  /** That place in words, for the choice: the checkout, or the design's repository. */
  readonly newWhere: string;
  /** The repository the selection is in: its sessions are offered first. `undefined` when not known. */
  readonly repo: string | undefined;
}

/** How the dialog reads what the Sessions tab knows of the sessions it offers. */
export type AskLoad = (targets: readonly AskTarget[]) => Promise<ReadonlyMap<string, SessionCard>>;

const loadFromWindow: AskLoad = (targets) => loadAskFacts(targets, { op: (request) => window.jkb.op(request), place: (cwd) => window.jkb.sessions.place(cwd) });

/** A choice's state in words. */
export function stateWords(state: AskState): string {
  switch (state) {
    case "waiting":
      return "waiting for you";
    case "unknown":
      return "state unknown";
    default:
      return state;
  }
}

/**
 * What a choice's second line says, around its state (which is drawn with its explanation): its
 * repository, branch and that it runs here before it, when it last worked after it.
 */
export function choiceFacts(c: AskChoice, now: number): { readonly before: string; readonly state: string; readonly after: string } {
  return {
    before: [...(c.repo === null ? [] : [c.repo]), ...(c.branch === null ? [] : [c.branch]), "running here"].map((w) => `${w} · `).join(""),
    state: stateWords(c.state),
    after: c.lastWorkedMs === null ? "" : ` · last worked ${shortSpan(now - c.lastWorkedMs)} ago`,
  };
}

/** A choice's facts line: its state explained on hover. */
function Facts({ c, now }: { readonly c: AskChoice; readonly now: number }): React.JSX.Element {
  const f = choiceFacts(c, now);
  return (
    <>
      {f.before}
      <Explained text={EXPLAIN.ask.state(c.state)}>{f.state}</Explained>
      {f.after}
    </>
  );
}

/** One running session, as a radio with its two lines. */
function ChoiceRow({
  c,
  checked,
  reading,
  why,
  now,
  onPick,
}: {
  readonly c: AskChoice;
  readonly checked: boolean;
  readonly reading: boolean;
  readonly why: SuggestedWhy | undefined;
  readonly now: number;
  readonly onPick: (key: number) => void;
}): React.JSX.Element {
  return (
    <label className="ask-target" data-blocked={c.blocked === undefined ? undefined : "true"}>
      <input type="radio" name="ask-target" checked={checked} disabled={c.blocked !== undefined} onChange={() => onPick(c.key)} />
      <span className="ask-choice">
        <span className="ask-choice-name">
          <Explained text={EXPLAIN.ask.running}>{c.name}</Explained>
          {c.suggested && (
            <Explained className="ask-suggested" text={EXPLAIN.ask.suggested(why ?? "recent")}>
              suggested
            </Explained>
          )}
        </span>
        <span className="ask-choice-facts muted">{reading ? "reading…" : <Facts c={c} now={now} />}</span>
        {c.blocked !== undefined && <span className="ask-why muted">{c.blocked}</span>}
      </span>
    </label>
  );
}

/**
 * Who is asked, drawn: the running sessions, those of this repository first under their heading, the
 * others under theirs, then a new session, last. Each session shows its name, as the Sessions tab
 * names it, and a muted line of facts; until the facts arrive, its fallback name and "reading…".
 *
 * A session is put under "Other repositories" only when its repository is known to be another: until
 * the facts arrive, or after a failed read, a session's repository is unknown and it may be this one,
 * so no heading is drawn at all unless some session is known to be elsewhere, and a session whose
 * repository is unknown then goes under a heading that says so.
 */
export function AskChoices({
  choices,
  suggestedWhy,
  pick,
  reading,
  grouped,
  now,
  newCwd,
  newWhere,
  onPick,
}: {
  readonly choices: readonly AskChoice[];
  readonly suggestedWhy: SuggestedWhy | undefined;
  readonly pick: AskPick;
  readonly reading: boolean;
  /** Whether the asked-about repository is known, so the choices can be told apart by it. */
  readonly grouped: boolean;
  readonly now: number;
  readonly newCwd: string | undefined;
  readonly newWhere: string;
  readonly onPick: (pick: AskPick) => void;
}): React.JSX.Element {
  const mine = choices.filter((c) => c.mine);
  const unknown = choices.filter((c) => !c.mine && c.repo === null);
  const others = choices.filter((c) => !c.mine && c.repo !== null);
  const headed = grouped && !reading && others.length > 0;
  const row = (c: AskChoice): React.JSX.Element => (
    <ChoiceRow
      key={c.key}
      c={c}
      checked={pick.kind === "session" && pick.key === c.key}
      reading={reading}
      why={suggestedWhy}
      now={now}
      onPick={(key) => onPick({ kind: "session", key })}
    />
  );
  return (
    <fieldset className="ask-targets">
      <legend>Ask</legend>
      {headed && mine.length > 0 && (
        <p className="ask-group">
          <Explained text={EXPLAIN.ask.thisRepo}>This repository</Explained>
        </p>
      )}
      {(headed ? mine : choices).map(row)}
      {headed && unknown.length > 0 && (
        <>
          <p className="ask-group">
            <Explained text={EXPLAIN.ask.unknownRepo}>Repository not known</Explained>
          </p>
          {unknown.map(row)}
        </>
      )}
      {headed && (
        <>
          <p className="ask-group">
            <Explained text={EXPLAIN.ask.otherRepos}>Other repositories</Explained>
          </p>
          {others.map(row)}
        </>
      )}
      <label className="ask-target" data-blocked={newCwd === undefined ? "true" : undefined}>
        <input type="radio" name="ask-target" checked={pick.kind === "new"} disabled={newCwd === undefined} onChange={() => onPick({ kind: "new" })} />
        <span>
          A new session, in {newWhere}
          {newCwd === undefined && <span className="ask-why muted"> — not under the repos folder the container sees</span>}
        </span>
      </label>
      {choices.length === 0 && <p className="ask-why muted">No session is running in this app, so a new one is started.</p>}
    </fieldset>
  );
}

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
export function AskDialog({
  ask,
  onClose,
  load = loadFromWindow,
}: {
  readonly ask: Ask;
  readonly onClose: () => void;
  /** How the sessions' facts are read when the dialog opens; tests pass a stand-in. */
  readonly load?: AskLoad;
}): React.JSX.Element {
  const terminals = useTerminals();
  const needs = useNeedsInput();
  /** The latest notifications, for the check made at the paste. */
  const needsNow = useRef(needs);
  needsNow.current = needs;
  const targets = useMemo(() => askTargets(terminals.state.entries), [terminals.state.entries]);
  const [question, setQuestion] = useState("");
  /** The operator's own pick; until they make one, the dialog's pick is the suggestion. */
  const [picked, setPicked] = useState<AskPick | undefined>(undefined);
  /** What the Sessions tab knows of the sessions offered, read once when the dialog opens. */
  const [cards, setCards] = useState<ReadonlyMap<string, SessionCard> | undefined>(undefined);
  const [problem, setProblem] = useState<string | undefined>(undefined);
  const box = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    box.current?.focus();
  }, []);
  // One read when the dialog opens, never again: the targets as they stand then.
  const opening = useRef(targets);
  useEffect(() => {
    let live = true;
    load(opening.current).then(
      (read) => {
        if (live) setCards(read);
      },
      () => {
        if (live) setCards(new Map());
      },
    );
    return () => {
      live = false;
    };
  }, [load]);
  const now = Date.now();
  const offered = askChoices({
    targets,
    cards: cards ?? new Map(),
    records: needs.records,
    repo: ask.repo,
    design: ask.ref.kind === "design" ? ask.ref.uid : undefined,
    now,
  });
  const pick = pickOf(offered.suggestedKey, picked);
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
  const pickedTarget = pick.kind === "session" ? targets.find((t) => t.key === pick.key) : undefined;
  const choice: AskPick = pick.kind === "session" && pickedTarget === undefined ? { kind: "new" } : pick;
  const blocked = pickedTarget === undefined ? undefined : notifyBlocked(pickedTarget.session, needs.records);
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
          <AskChoices
            choices={offered.choices}
            suggestedWhy={offered.suggestedWhy}
            pick={choice}
            reading={cards === undefined}
            grouped={ask.repo !== undefined}
            now={now}
            newCwd={ask.newCwd}
            newWhere={ask.newWhere}
            onPick={setPicked}
          />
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
