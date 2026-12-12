import { useEffect, useRef } from "react";

import { paneEntries } from "./state";
import { useTerminals } from "./TerminalProvider";
import { TerminalView } from "./TerminalView";

/**
 * The Sessions tab's terminal pane: every session the app launches (*Play*, *Discuss*, *Resume*,
 * *New prompt*, *Contribute*, re-attach) runs here, the selected one on screen and the rest hidden
 * (the integrated terminal design, "Claude sessions live in the Sessions pane").
 *
 * Its geometry is the design's "The pane's size depends on the window alone": the body fills the
 * pane, so the body's size never depends on which session shows.
 * The body is watched once (`observe`), and every session in it takes the size measured from the
 * visible one once a resize settles. Each session's host element is put in its own slot here once
 * and never moved, so this component must stay mounted while the tab is: a state that shows
 * something else in the terminal area covers it rather than unmounting it.
 *
 * It has no bar (the integrated terminal design, "The pane has no bar"): the session header names the
 * session and carries the terminal's status, badge, Restart and × (`TerminalFacts`).
 */
export function TerminalPane(): React.JSX.Element {
  const terminals = useTerminals();
  const { state, observe } = terminals;
  const body = useRef<HTMLDivElement>(null);
  const entries = paneEntries(state);

  useEffect(() => {
    const el = body.current;
    return el === null ? undefined : observe("pane", el);
  }, [observe]);

  return (
    <section className="terminal-pane session-terminal" aria-label="Session terminal">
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
