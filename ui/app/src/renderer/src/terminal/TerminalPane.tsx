import { useEffect, useRef } from "react";

import { paneEntries } from "./state";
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
            {/* One tab per terminal here, so one with no registry row (Contribute) can be selected again. */}
            <div className="terminal-tabs" role="tablist" aria-label="Session terminals">
              {entries.map((e) => (
                <button
                  key={e.key}
                  type="button"
                  className="terminal-tab"
                  role="tab"
                  aria-selected={e.key === state.pane}
                  title={e.spec.title}
                  onClick={() => terminals.select(e.key)}
                >
                  <span className="terminal-title">{e.spec.title}</span>
                  <StatusNote entry={e} />
                </button>
              ))}
            </div>
            <TargetBadge target={selected.spec.target} />
            <span className="spacer" />
            <RestartButton entry={selected} />
            <button
              type="button"
              className="terminal-close"
              aria-label={`Close ${selected.spec.title}`}
              title="Close (signals its program to end; in the container, from inside it)"
              onClick={() => terminals.close(selected.key)}
            >
              ×
            </button>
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
