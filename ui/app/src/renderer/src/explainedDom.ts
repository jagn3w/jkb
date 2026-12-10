//! `Explained` for DOM the editor builds itself (a CodeMirror widget or gutter marker, never React):
//! the same element, the same classes, so it has the same look and the same card (looks.css).

/**
 * Wrap `child` in an explained element: the dotted underline (or, with `mark`, a glyph's dotted
 * ring) and its card. Not in the tab order: inside the editor the caret, not Tab, moves through the
 * text, and a card on every marker would make Tab useless there.
 */
export function explainedDom(child: Node, text: string, mark = false): HTMLElement {
  const el = document.createElement("span");
  el.className = mark ? "explained explained-mark" : "explained";
  el.appendChild(child);
  const card = document.createElement("span");
  card.className = "explain-card";
  card.setAttribute("role", "tooltip");
  card.textContent = text;
  el.appendChild(card);
  return el;
}
