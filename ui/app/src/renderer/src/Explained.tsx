//! The one look that opens a hover card (the shell design, "A link and an explanation look different,
//! and nothing else reacts to the pointer"): text with an explanation from `explain.ts` gets a dotted
//! underline in the muted ink and the help cursor. Clicking it does nothing of its own.
//!
//! An explained element carries only the look and its text; it draws no card. The app has ONE card
//! (`ExplainCard`, rendered once at the app's root and positioned on the viewport), which shows the
//! text of whichever explained element is hovered — after the delay — or has the keyboard's focus.
//! So no scrolling or clipping container can cut a card off, and two cards never overlap. The text is
//! a `hidden` description node, which has no box at all (nothing to scroll, nothing to copy) and is
//! left out of the accessible name of whatever contains it; the element is `aria-describedby` it, and
//! a screen reader reads a directly referenced hidden node as the description.

import { useId } from "react";

import { EXPLAIN_TEXT_CLASS } from "./hoverCard";

/**
 * Text with an explanation: the dotted underline, and the app's one card on hover or keyboard focus.
 *
 * - `text` is always an `EXPLAIN.…` entry (or jkb's own sentence about a thing it defines): the UI
 *   never writes an explanation inline.
 * - `mark` is for a glyph or badge with no text to underline (●, ○, a dot, a bar): it carries a dotted
 *   ring instead, so it is marked like text.
 * - Inside a control that takes the focus itself (a sub-tab, a chip, a row's button),
 *   `focusable={false}` keeps it out of the tab order: hovering it still opens its card, and the
 *   control's own keyboard focus opens one card with all of its explained parts.
 * - `className`, `style`, `data` (its `data-*` attributes) and `as` make the explained element BE the
 *   thing styled (a chip's name, a title cut short with an ellipsis, a lane's mark, a command in
 *   `code`), never a wrapper around it: an ellipsis needs the flex item to be the element that cuts.
 */
export function Explained({
  text,
  children,
  focusable = true,
  mark = false,
  className,
  style,
  data,
  as: Tag = "span",
}: {
  readonly text: string;
  readonly children?: React.ReactNode;
  readonly focusable?: boolean;
  readonly mark?: boolean;
  readonly className?: string;
  readonly style?: React.CSSProperties;
  readonly data?: Readonly<Record<`data-${string}`, string | undefined>>;
  readonly as?: "span" | "code";
}): React.JSX.Element {
  const id = useId();
  const classes = ["explained", ...(mark ? ["explained-mark"] : []), ...(className === undefined ? [] : [className])].join(" ");
  return (
    <Tag className={classes} style={style} {...data} tabIndex={focusable ? 0 : undefined} aria-describedby={id}>
      {children}
      <span id={id} className={EXPLAIN_TEXT_CLASS} hidden>
        {text}
      </span>
    </Tag>
  );
}
