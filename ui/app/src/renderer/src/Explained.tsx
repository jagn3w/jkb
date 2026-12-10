//! The one element that opens a hover card (the shell design, "A link and an explanation look
//! different, and nothing else reacts to the pointer"): text with an explanation from `explain.ts`
//! gets a dotted underline in the muted ink and the help cursor, and its card opens after 400 ms on
//! hover and also on keyboard focus. Clicking it does nothing. The look is `looks.css`'s `.explained`.

/**
 * Text with an explanation: the dotted underline, and the card on hover or focus.
 *
 * - `text` is always an `EXPLAIN.…` entry (or jkb's own description of a role, an op or a strategy):
 *   the UI never writes an explanation inline.
 * - `mark` is for a glyph or badge with no text to underline (●, ○, a dot, a bar): it carries a dotted
 *   ring instead, so it is marked like text.
 * - Inside a control that takes the focus itself (a sub-tab, a chip), `focusable={false}` keeps it out
 *   of the tab order: the card still opens on hover, and the control's own focus shows it.
 */
export function Explained({
  text,
  children,
  focusable = true,
  mark = false,
}: {
  readonly text: string;
  readonly children: React.ReactNode;
  readonly focusable?: boolean;
  readonly mark?: boolean;
}): React.JSX.Element {
  return (
    <span className={mark ? "explained explained-mark" : "explained"} tabIndex={focusable ? 0 : undefined}>
      {children}
      <span className="explain-card" role="tooltip">
        {text}
      </span>
    </span>
  );
}
