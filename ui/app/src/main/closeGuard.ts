//! What closing a window or quitting asks while Claude sessions run in the app's terminals (the
//! integrated terminal design, "Ending a working session is never one click").
//
// Plain data (no Electron), so the question is tested without a window: main turns it into one
// message box, asked once — a quit's, or a window's own close.

import type { TerminalSpec } from "../shared/terminal";

/** One message box: the question, its buttons, and which button keeps the sessions running. */
export interface CloseQuestion {
  readonly message: string;
  readonly detail: string;
  readonly buttons: readonly string[];
  /** The default button, and the answer to Escape: keep them running. */
  readonly keep: number;
  /** The button that ends them. */
  readonly end: number;
}

/** How many named sessions the question lists before "and N more". */
export const LISTED_MAX = 8;

/**
 * The question for closing a window (`window`) or quitting (`quit`) while `sessions` run in the app's
 * terminals, or `undefined` when none do and nothing needs asking. Each session is listed by its
 * terminal's title; the default, and Escape, keep them running.
 */
export function closeQuestion(sessions: readonly Pick<TerminalSpec, "title">[], kind: "window" | "quit"): CloseQuestion | undefined {
  if (sessions.length === 0) return undefined;
  const one = sessions.length === 1;
  const listed = sessions.slice(0, LISTED_MAX).map((s) => `• ${s.title}`);
  if (sessions.length > LISTED_MAX) listed.push(`… and ${sessions.length - LISTED_MAX} more`);
  const doing = kind === "quit" ? "Quitting" : "Closing this window";
  return {
    message: one ? `1 Claude session is running in this app.` : `${sessions.length} Claude sessions are running in this app.`,
    detail: `${listed.join("\n")}\n\n${doing} ends ${one ? "it" : "them"}. ${one ? "It" : "Each"} can be resumed later from the Sessions tab.`,
    buttons: [one ? "Keep It Running" : "Keep Them Running", kind === "quit" ? (one ? "End It and Quit" : "End Them and Quit") : one ? "End It and Close" : "End Them and Close"],
    keep: 0,
    end: 1,
  };
}
