//! The rule every "end something that is working" confirm follows (the integrated terminal design,
//! "Ending a working session is never one click"): the default is to keep it, and Escape keeps it.
//
// Pure (no React, no DOM), so the rule is tested directly; `ConfirmEnd.tsx` draws it and calls this
// for every key.

/** What a key press in the confirm answers: keep, or nothing (the focused button's own keys act). */
export type ConfirmKey = "keep" | undefined;

/**
 * Escape keeps. Every other key is left to the buttons, so Enter or Space presses the focused one —
 * and the focus starts on *Keep*, so an Enter that arrives with the confirm keeps too. Nothing but a
 * deliberate press of the end button ends it.
 */
export function confirmKey(key: string): ConfirmKey {
  return key === "Escape" || key === "Esc" ? "keep" : undefined;
}
