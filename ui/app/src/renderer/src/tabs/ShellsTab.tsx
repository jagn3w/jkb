import { useCallback, useEffect, useRef, useState } from "react";

import { ConfirmEnd } from "../ConfirmEnd";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { PreviewsPanel } from "../previews/PreviewsPanel";
import { closePlan, closeShellWords, shellEntries } from "../terminal/state";
import { RestartButton, StatusNote, TargetBadge } from "../terminal/TerminalChrome";
import { useTerminals } from "../terminal/TerminalProvider";
import { TerminalView } from "../terminal/TerminalView";

/**
 * The Shells tab (the integrated terminal design, "The drawer is gone: shells have their own tab, and
 * Container actions run headless"): the login shells, which the bottom drawer used to hold. *New
 * terminal*, *Shell here* and "+" open one here and select it.
 *
 * It is the Sessions pane's machinery: one pane, sized by the window alone (a fixed bar, and the body
 * fills the rest), watched once (`observe`), every shell taking the size measured from the visible
 * one once a resize settles; each shell's host element is put in its own slot once and never moved.
 * A row of shell tabs, each with its status and ×, then "+", "+ host" and the front shell's Restart.
 *
 * Above the shells, the Previews strip (`PreviewsPanel`, the Code Factory Preview design): the dev
 * servers listening in the container, each forwarded to this Mac's loopback on a click. Open, it has
 * a fixed height, so the shells' size still depends on the window (and the strip's toggle) alone.
 *
 * A shell's × closes it at once while it sits idle at its prompt, and asks first — naming the
 * program — while one runs in it (`closePlan`; the design's "Ending a working session is never one
 * click").
 */
export function ShellsTab(): React.JSX.Element {
  const terminals = useTerminals();
  const { state, observe } = terminals;
  const entries = shellEntries(state);
  const front = entries.find((e) => e.key === state.shell);
  const body = useRef<HTMLDivElement>(null);
  /** The shell whose × is asking, and what runs in it. */
  const [asking, setAsking] = useState<{ readonly key: number; readonly title: string; readonly program: string | undefined } | undefined>(undefined);

  useEffect(() => {
    const el = body.current;
    return el === null ? undefined : observe("shells", el);
  }, [observe]);

  const stateRef = useRef(state);
  stateRef.current = state;
  const { close, session } = terminals;
  const closeShell = useCallback(
    async (key: number): Promise<void> => {
      const entry = stateRef.current.entries.find((e) => e.key === key);
      if (entry === undefined) return;
      const foreground = entry.status.kind === "running" ? await session(key)?.foreground() : null;
      const plan = closePlan(entry, foreground);
      if (plan.kind === "close") void close(key);
      else setAsking({ key, title: entry.spec.title, program: plan.program });
    },
    [close, session],
  );

  return (
    <section className="shells-tab terminal-pane" aria-label="Shells">
      <PreviewsPanel />
      <header className="pane-terminal-bar shells-bar">
        <div className="terminal-tabs" role="tablist" aria-label="Shells">
          {entries.map((e) => (
            <div
              key={e.key}
              className="terminal-tab"
              role="tab"
              id={`terminal-tab-${e.key}`}
              aria-selected={e.key === state.shell}
              aria-controls={`terminal-panel-${e.key}`}
              tabIndex={e.key === state.shell ? 0 : -1}
              onClick={() => terminals.select(e.key)}
              onKeyDown={(k) => {
                // Only the tab's own keys: Enter on its close button must still press that button.
                if (k.target === k.currentTarget && (k.key === "Enter" || k.key === " ")) {
                  k.preventDefault();
                  terminals.select(e.key);
                }
              }}
            >
              <Explained text={EXPLAIN.full.name(e.spec.title)} focusable={false} className="terminal-title">
                {e.spec.title}
              </Explained>
              <TargetBadge target={e.spec.target} />
              <StatusNote entry={e} />
              <button
                type="button"
                className="terminal-close"
                aria-label={`Close ${e.spec.title}`}
                aria-description={EXPLAIN.terminals.closeShell}
                onClick={(ev) => {
                  ev.stopPropagation();
                  void closeShell(e.key);
                }}
              >
                ×
              </button>
            </div>
          ))}
        </div>
        <button
          type="button"
          className="terminal-action"
          aria-label="New terminal"
          aria-description={EXPLAIN.terminals.newShell(terminals.roots?.container)}
          disabled={terminals.roots === undefined}
          onClick={() => terminals.openShell()}
        >
          +
        </button>
        <button
          type="button"
          className="terminal-action"
          aria-label="New host terminal"
          aria-description={EXPLAIN.terminals.newHostShell}
          disabled={terminals.roots === undefined}
          onClick={() => terminals.openShell("host")}
        >
          + host
        </button>
        <span className="spacer" />
        {front !== undefined && <RestartButton entry={front} />}
      </header>
      <div ref={body} className="pane-terminal-body">
        {entries.length === 0 && <p className="drawer-empty muted">No shells open. + starts a login shell in the container.</p>}
        {entries.map((e) => (
          <div
            key={e.key}
            id={`terminal-panel-${e.key}`}
            className="terminal-panel"
            role="tabpanel"
            aria-labelledby={`terminal-tab-${e.key}`}
            hidden={e.key !== state.shell}
          >
            <TerminalView session={terminals.session(e.key)} />
          </div>
        ))}
      </div>
      {asking !== undefined && (
        <ConfirmEnd
          title={closeShellWords(asking.title, asking.program)}
          keepLabel="Keep it open"
          endLabel="Close and end it"
          onKeep={() => setAsking(undefined)}
          onEnd={() => {
            const { key } = asking;
            setAsking(undefined);
            void close(key);
          }}
        />
      )}
    </section>
  );
}
