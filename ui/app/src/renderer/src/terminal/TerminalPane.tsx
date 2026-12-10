import { useEffect, useRef } from "react";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { mayBeLive, paneEntries } from "./state";
import { RestartButton, StatusNote, TargetBadge } from "./TerminalChrome";
import { useTerminals } from "./TerminalProvider";
import { TerminalView } from "./TerminalView";

/**
 * The Sessions tab's terminal pane: every session the app launches (*Play*, *Discuss*, *Resume*,
 * *New prompt*, *Contribute*, re-attach) runs here, the selected one on screen and the rest hidden
 * (the integrated terminal design, "Claude sessions live in the Sessions pane").
 *
 * Its geometry is the design's "The pane's size depends on the window alone": the bar is a fixed
 * height and the body fills what is left, so the body's size never depends on which session shows.
 * The body is watched once (`observe`), and every session in it takes the size measured from the
 * visible one once a resize settles. Each session's host element is put in its own slot here once
 * and never moved, so this component must stay mounted while the tab is: a state that shows
 * something else in the terminal area covers it rather than unmounting it.
 *
 * Its bar has no × while the program may run: ending a working session is never one click.
 */
export function TerminalPane(): React.JSX.Element {
  const terminals = useTerminals();
  const { state, observe } = terminals;
  const body = useRef<HTMLDivElement>(null);
  const entries = paneEntries(state);
  const selected = entries.find((e) => e.key === state.pane);

  useEffect(() => {
    const el = body.current;
    return el === null ? undefined : observe("pane", el);
  }, [observe]);

  return (
    <section className="terminal-pane" aria-label="Session terminal">
      <header className="pane-terminal-bar">
        {selected === undefined ? (
          <span className="muted">No session terminal</span>
        ) : (
          <>
            {/* The Sessions tab's chip strip selects what shows here (a Contribute terminal, which no
                registry row names, has a chip of its own): the bar names it and nothing more. */}
            <Explained text={EXPLAIN.full.name(selected.spec.title)}>
              <span className="terminal-title">{selected.spec.title}</span>
            </Explained>
            <StatusNote entry={selected} focusable />
            <TargetBadge target={selected.spec.target} focusable />
            <span className="spacer" />
            <RestartButton entry={selected} />
            {/* No × while its program may run: a Claude session ends only through *End session…* in
                the header's ⋯ menu, behind a confirm (the integrated terminal design, "Ending a
                working session is never one click"). Once it has ended, × only takes the tab away. */}
            {!mayBeLive(selected.status) && (
              <button
                type="button"
                className="terminal-close"
                aria-label={`Close ${selected.spec.title}`}
                aria-description={EXPLAIN.terminals.closeEnded}
                onClick={() => void terminals.close(selected.key)}
              >
                ×
              </button>
            )}
          </>
        )}
      </header>
      <div ref={body} className="pane-terminal-body">
        {entries.length === 0 && (
          <p className="drawer-empty muted">Play, Discuss, Resume and New prompt open their Claude session here.</p>
        )}
        {entries.map((e) => (
          <div key={e.key} className="terminal-panel" data-key={e.key} hidden={e.key !== state.pane}>
            <TerminalView session={terminals.session(e.key)} />
          </div>
        ))}
      </div>
    </section>
  );
}
