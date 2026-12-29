//! What the app's one hover card says, and where it stands (the shell design, "A link and an
//! explanation look different, and nothing else reacts to the pointer"). No React: `ExplainCard.tsx`
//! listens and draws; this decides, so it is tested without a window.

/** The class of the `hidden` node holding an explained element's text (`aria-describedby`'s target). */
export const EXPLAIN_TEXT_CLASS = "explain-text";

/** How long the pointer rests on an explained element before its card opens (`--look-explain-delay`). */
export const EXPLAIN_DELAY_MS = 400;

/** The gap between the card and what it explains, and the least it keeps from the window's edge. */
export const CARD_GAP = 4;
export const CARD_MARGIN = 8;

/** The selector of an explained element (`Explained`, or `explainedDom` in the editor). */
export const EXPLAINED = ".explained";

/** An explained element's own text: its `hidden` description node, the one `aria-describedby` names. */
export function textOf(el: Element): string {
  for (const child of Array.from(el.children)) {
    if (child.classList.contains(EXPLAIN_TEXT_CLASS)) return (child.textContent ?? "").trim();
  }
  return "";
}

/** The explained element the pointer is over: the innermost one around `target`, if any. */
export function explainedAt(target: Element | null): Element | undefined {
  return target?.closest(EXPLAINED) ?? undefined;
}

/**
 * What the card says when `target` takes the keyboard's focus: its own text when it is explained,
 * else — a control holding explained parts, such as a sub-tab with its count or a chip with its dot —
 * ONE card with each part's text, in order. `undefined` when there is nothing to explain.
 */
export function focusText(target: Element): string | undefined {
  if (target.matches(EXPLAINED)) return textOf(target) || undefined;
  const parts = Array.from(target.querySelectorAll(EXPLAINED))
    .map(textOf)
    .filter((t) => t !== "");
  return parts.length === 0 ? undefined : parts.join(" ");
}

/** Whether a pointer moving out of `relatedTarget`'s way left the window: nothing it moved onto. */
export function leftWindow(e: { readonly relatedTarget: unknown }): boolean {
  return e.relatedTarget === null;
}

/** A box on the viewport. */
export interface Box {
  readonly left: number;
  readonly top: number;
  readonly right: number;
  readonly bottom: number;
}

/**
 * The line of a multi-line explained element the card stands by: the line box (`getClientRects`)
 * under the pointer, the nearest one when the pointer is between lines; on focus (no pointer), the
 * first line. With no line boxes, the element's own box.
 */
export function lineUnder(anchor: Box, lines: readonly Box[], pointer?: { readonly x: number; readonly y: number }): Box {
  const [first] = lines;
  if (first === undefined) return anchor;
  if (pointer === undefined) return first;
  const distance = (b: Box): number => (pointer.y < b.top ? b.top - pointer.y : pointer.y > b.bottom ? pointer.y - b.bottom : 0);
  return lines.reduce((best, b) => (distance(b) < distance(best) ? b : best), first);
}

/**
 * Where the card stands, on the viewport: beside what it explains and **never over it** (the Tasks
 * tab pass, point 5: a card over the word it explains hid what was being read). A one-line element
 * gets it under, else above, else to its right, else to its left; its left edge with the element's,
 * moved in to stay inside the window.
 *
 * A multi-line inline element (a wrapped paragraph) gets it to the right of the paragraph (else its
 * left), level with the LINE under the pointer (`lineUnder` over its `lines`), and only when neither
 * side has room, under or above the whole paragraph. Under the hovered line it covered the
 * paragraph's own later lines, and under the whole paragraph the heading after it (operator
 * screenshot, 2026-12-18). Only a window with no room on any side lets the card touch the element,
 * and it still stays inside the window.
 */
export function placeCard(
  anchor: Box,
  card: { readonly width: number; readonly height: number },
  view: { readonly width: number; readonly height: number },
  at: { readonly lines: readonly Box[]; readonly pointer?: { readonly x: number; readonly y: number } } = { lines: [] },
): { readonly left: number; readonly top: number } {
  const multi = at.lines.length > 1;
  const line = multi ? lineUnder(anchor, at.lines, at.pointer) : anchor;
  const clampLeft = (l: number): number => Math.max(CARD_MARGIN, Math.min(l, view.width - CARD_MARGIN - card.width));
  const clampTop = (t: number): number => Math.max(CARD_MARGIN, Math.min(t, view.height - CARD_MARGIN - card.height));
  const below = anchor.bottom + CARD_GAP;
  const above = anchor.top - CARD_GAP - card.height;
  const right = anchor.right + CARD_GAP;
  const left = anchor.left - CARD_GAP - card.width;
  const vertical = (): { left: number; top: number } | undefined =>
    below + card.height <= view.height - CARD_MARGIN
      ? { left: clampLeft(line.left), top: below }
      : above >= CARD_MARGIN
        ? { left: clampLeft(line.left), top: above }
        : undefined;
  const beside = (): { left: number; top: number } | undefined =>
    right + card.width <= view.width - CARD_MARGIN
      ? { left: right, top: clampTop(line.top) }
      : left >= CARD_MARGIN
        ? { left, top: clampTop(line.top) }
        : undefined;
  return (multi ? (beside() ?? vertical()) : (vertical() ?? beside())) ?? { left: clampLeft(line.left), top: clampTop(below) };
}
