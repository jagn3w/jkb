//! The small pieces the Shells tab and the Sessions pane share: where a terminal runs (fixed when it
//! opens, D53.10), how it stands, its Restart, and its find row.

import { useCallback, useEffect, useRef, useState } from "react";

import { targetLabel, type TerminalTarget } from "../../../shared/terminal";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { FindBar } from "../find/FindBar";
import { TERMINAL_FIND_EVENT } from "../find/FindProvider";
import type { TerminalSession } from "./session";
import { mayBeLive, statusLabel, type TerminalEntry } from "./state";
import { useTerminals } from "./TerminalProvider";

/**
 * Where the terminal's commands run, on its tab, so it is never ambiguous (D53.10). Inside a tab, which
 * takes the focus itself (`focusable` false), the card opens on hover and the tab's own focus shows it.
 */
export function TargetBadge({ target, focusable = false }: { readonly target: TerminalTarget; readonly focusable?: boolean }): React.JSX.Element {
  return (
    <Explained text={EXPLAIN.terminals.target(target)} focusable={focusable}>
      <span className="target-badge" data-target={target}>
        {targetLabel(target)}
      </span>
    </Explained>
  );
}

/** How the terminal's program stands; inside a tab (`focusable` false) the tab's own focus shows its card. */
export function StatusNote({ entry, focusable = false }: { readonly entry: TerminalEntry; readonly focusable?: boolean }): React.JSX.Element | null {
  const label = statusLabel(entry.status);
  if (label === "") return null;
  const failed = entry.status.kind === "failed" || (entry.status.kind === "exited" && entry.status.exitCode !== 0);
  return (
    <Explained text={EXPLAIN.terminals.status(label, entry.status.kind === "failed" ? entry.status.error : undefined)} focusable={focusable}>
      <span className="terminal-status" data-failed={failed || undefined}>
        {label}
      </span>
    </Explained>
  );
}

/** Restart, shown once the program has ended. */
export function RestartButton({ entry }: { readonly entry: TerminalEntry }): React.JSX.Element | null {
  const { restart } = useTerminals();
  if (entry.status.kind !== "exited" && entry.status.kind !== "failed") return null;
  return (
    <button type="button" className="terminal-action" onClick={() => restart(entry.key)}>
      Restart
    </button>
  );
}

/**
 * What a session's own terminal adds to its header: how its program stands, where it runs, Restart
 * once it has ended, and the × that takes an ended terminal away. The Sessions pane has no bar of its
 * own (the integrated terminal design, "The pane has no bar"): the header names the session, and this
 * is the rest of what the bar held.
 *
 * No × while the program may run: a Claude session ends only through *End session…* in the header's
 * `⋯` menu, behind a confirm ("Ending a working session is never one click"). Once it has ended, ×
 * only takes the terminal away.
 */
export function TerminalFacts({ entry }: { readonly entry: TerminalEntry }): React.JSX.Element {
  const { close } = useTerminals();
  return (
    <span className="terminal-facts">
      <StatusNote entry={entry} focusable />
      <TargetBadge target={entry.spec.target} focusable />
      <RestartButton entry={entry} />
      {!mayBeLive(entry.status) && (
        <button
          type="button"
          className="terminal-close"
          aria-label={`Close ${entry.spec.title}`}
          aria-description={EXPLAIN.terminals.closeEnded}
          onClick={() => void close(entry.key)}
        >
          ×
        </button>
      )}
    </span>
  );
}

/**
 * A terminal's find row (the shell design, "Find is one bar in the top bar, over what the tab shows"):
 * the find bar in its terminal mode, searching the terminal's output and scrollback. Opened by the
 * find key while the terminal has the focus (⌘F on macOS, Ctrl+Shift+F elsewhere, so Ctrl+F stays the
 * shell's), which the window's find sends here as an event. Drawn over the terminal's top right, never
 * as a row that would resize it: a resize resizes the program's terminal and reflows its screen.
 */
export function TerminalFind({ session, frame }: { readonly session: TerminalSession; readonly frame: React.RefObject<HTMLDivElement | null> }): React.JSX.Element | null {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [matchCase, setMatchCase] = useState(false);
  const [found, setFound] = useState<boolean | undefined>(undefined);
  const field = useRef<HTMLInputElement>(null);
  /** How many times the row was opened: each one focuses its field, once the row has rendered. */
  const [opened, setOpened] = useState(0);

  useEffect(() => {
    if (opened === 0) return;
    field.current?.focus();
    field.current?.select();
  }, [opened]);

  useEffect(() => {
    const el = frame.current;
    if (el === null) return undefined;
    const onFind = (): void => {
      setOpen(true);
      setOpened((n) => n + 1);
    };
    el.addEventListener(TERMINAL_FIND_EVENT, onFind);
    return () => el.removeEventListener(TERMINAL_FIND_EVENT, onFind);
  }, [frame]);

  const find = useCallback(
    (dir: 1 | -1): void => {
      setFound(query === "" ? undefined : session.find(query, { caseSensitive: matchCase, dir }));
    },
    [session, query, matchCase],
  );

  // Typing finds as it goes, growing the match in place; Enter and the buttons move on.
  useEffect(() => {
    if (open) setFound(query === "" ? undefined : session.find(query, { caseSensitive: matchCase, dir: 1, incremental: true }));
  }, [open, query, matchCase, session]);

  const close = (): void => {
    setOpen(false);
    setFound(undefined);
    session.endFind();
    session.focus();
  };

  if (!open) return null;
  return (
    <div className="terminal-find">
      <FindBar
        result={{ mode: "terminal", found }}
        query={query}
        onQuery={setQuery}
        matchCase={matchCase}
        onMatchCase={setMatchCase}
        onPrev={() => find(-1)}
        onNext={() => find(1)}
        onClose={close}
        fieldRef={field}
        onFieldKey={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            find(e.shiftKey ? -1 : 1);
          } else if (e.key === "Escape") {
            e.preventDefault();
            close();
          }
        }}
      />
    </div>
  );
}
