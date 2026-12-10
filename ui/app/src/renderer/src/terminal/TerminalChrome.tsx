//! The small pieces the Shells tab and the Sessions pane share: where a terminal runs (fixed when it
//! opens, D53.10), how it stands, and its Restart.

import { targetLabel, type TerminalTarget } from "../../../shared/terminal";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { statusLabel, type TerminalEntry } from "./state";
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
