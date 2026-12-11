//! `Explained` for DOM the editor builds itself (a CodeMirror widget or gutter marker, never React):
//! the same element and classes, so it has the same look, `ExplainCard` serves it the same card, and a
//! screen reader reads the same `aria-describedby` text.

import { EXPLAIN_TEXT_CLASS } from "./hoverCard";

let next = 0;

/**
 * Wrap `child` in an explained element: the dotted underline (or, with `mark`, a glyph's dotted ring)
 * and its `hidden` text, which `aria-describedby` names. Not in the tab order: inside the
 * editor the caret, not Tab, moves through the text.
 */
export function explainedDom(child: Node, text: string, mark = false): HTMLElement {
  const el = document.createElement("span");
  el.className = mark ? "explained explained-mark" : "explained";
  el.appendChild(child);
  const said = document.createElement("span");
  said.id = `explained-dom-${++next}`;
  said.className = EXPLAIN_TEXT_CLASS;
  said.textContent = text;
  said.hidden = true;
  el.appendChild(said);
  el.setAttribute("aria-describedby", said.id);
  return el;
}
