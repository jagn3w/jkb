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
 * Where the card stands, on the viewport: under what it explains, or above it when there is no room
 * below and more above; its left edge with the element's, moved in to stay inside the window.
 */
export function placeCard(
  anchor: Box,
  card: { readonly width: number; readonly height: number },
  view: { readonly width: number; readonly height: number },
): { readonly left: number; readonly top: number } {
  const below = anchor.bottom + CARD_GAP;
  const above = anchor.top - CARD_GAP - card.height;
  const fitsBelow = below + card.height <= view.height - CARD_MARGIN;
  const top = fitsBelow || above < CARD_MARGIN ? Math.min(below, Math.max(CARD_MARGIN, view.height - CARD_MARGIN - card.height)) : above;
  const left = Math.max(CARD_MARGIN, Math.min(anchor.left, view.width - CARD_MARGIN - card.width));
  return { left, top };
}
