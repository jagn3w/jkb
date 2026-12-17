//! *Review changes* (D53.5, "The operator reviews changes, not spans"): each proposed change in a
//! design as a small diff in its sentence — added words, struck-through words, or both — read from
//! the changes `design.cat` answers on each span. Nothing here derives a change: the engine does
//! (`Crdt::pieces` against the attestation). This only lays out what it answered, and the text no
//! approval covers yet as `design.cat` answers it too (`unapproved`), each said by jkb to be new or
//! edited since approved — never decided here, so each act the screen offers is the one jkb does. Pure,
//! so the app and its tests read the same answers.

import type { Change, PushTarget, Span, Unapproved } from "./design.js";

/** The other half of a moved change, in its own sentence. */
export interface MovedHalf {
  readonly before: string;
  /** The words moved. */
  readonly words: string;
  readonly after: string;
  /** Whether the other half is where the words were removed (else where they were added). */
  readonly removal: boolean;
}

/** One entry of *Review changes*: a change to approved text, or text no approval covers yet. */
export interface ReviewItem {
  /** Stable across re-reads while the item lasts: a change's handle, or where new text starts. */
  readonly key: string;
  /**
   * `change`: an edit to approved words. `new`: text written and never approved, which an undo
   * removes. `edited`: a passage edited since its approval, reviewed whole: approved or asked about,
   * never undone, since nothing rewinds a passage.
   */
  readonly kind: "change" | "new" | "edited";
  /** The change, for a `change`: what approving, requesting changes on or undoing it names. */
  readonly change?: Change;
  /** For an `edited` passage: the span approving it whole names. Never shown. */
  readonly span?: string;
  /** The range of the document the item is at, to show it in the editor. */
  readonly from: number;
  readonly to: number;
  /** The sentence around it, before and after the change. */
  readonly before: string;
  /** Approved words the change removes: drawn struck through. */
  readonly removed: string;
  /** Words it adds: drawn as added. */
  readonly added: string;
  readonly after: string;
  /** Whether the change is in text a plan step is building: approving it reaches the plan. */
  readonly staged: boolean;
  /** For a move: the other half, which is settled with it. */
  readonly moved?: MovedHalf;
}

/** How much of the sentence is shown on either side of a change, at most, in UTF-16 units. */
export const CONTEXT_MAX = 120;

const TERMINAL = /[.!?]/;
const SPACE = /\s/;

/**
 * The sentence holding `from`..`to` in `text`: back to the end of the previous sentence or the
 * start of the line, and on to the end of its own sentence or of the line. A change that ends a
 * sentence ends its context too.
 */
export function sentenceAround(text: string, from: number, to: number): { start: number; end: number } {
  let start = Math.max(0, Math.min(from, text.length));
  while (start > 0) {
    const c = text.charAt(start - 1);
    if (c === "\n") break;
    if (SPACE.test(c) && start >= 2 && TERMINAL.test(text.charAt(start - 2))) break;
    start -= 1;
  }
  while (start < from && SPACE.test(text.charAt(start))) start += 1;
  let end = Math.max(start, Math.min(to, text.length));
  const ended = end > from && TERMINAL.test(text.charAt(end - 1)) && (end === text.length || SPACE.test(text.charAt(end)));
  if (!ended) {
    while (end < text.length) {
      const c = text.charAt(end);
      if (c === "\n") break;
      end += 1;
      if (TERMINAL.test(c) && (end === text.length || SPACE.test(text.charAt(end)))) break;
    }
  }
  return { start, end };
}

/** `s` cut to its last `max` units at a word boundary, marked as cut. */
function tail(s: string, max: number): string {
  if (s.length <= max) return s;
  const cut = s.slice(s.length - max);
  const space = cut.search(SPACE);
  return `…${space === -1 ? cut : cut.slice(space + 1)}`;
}

/** `s` cut to its first `max` units at a word boundary, marked as cut. */
function head(s: string, max: number): string {
  if (s.length <= max) return s;
  const cut = s.slice(0, max);
  const space = cut.search(/\s\S*$/);
  return `${space <= 0 ? cut : cut.slice(0, space)}…`;
}

/** The sentence around `from`..`to`, either side cut to [`CONTEXT_MAX`]. */
function context(text: string, from: number, to: number): { before: string; after: string } {
  const { start, end } = sentenceAround(text, from, to);
  return { before: tail(text.slice(start, from), CONTEXT_MAX), after: head(text.slice(to, end), CONTEXT_MAX) };
}

/**
 * Every proposed change in a design whose text is `text`, in text order, from `design.cat`'s answer
 * (its offsets are into `text`, so pass only an answer whose text is the one on screen):
 *
 * - each pending change of an approved span (`spans[].changes`), as its removed and added words in
 *   their sentence. A move is listed once, with its other half: settling either settles both;
 * - each passage no approval covers (`unapproved`), new or edited since approved as jkb says, as
 *   added words in their sentence.
 */
export function reviewItems(text: string, spans: readonly Span[], unapproved: readonly Unapproved[] = []): ReviewItem[] {
  const items: ReviewItem[] = [];
  const listed: Change[] = [];
  for (const span of spans) {
    for (const c of span.changes ?? []) {
      // The second half of a move whose first half is listed: settled with it.
      if (listed.some((l) => l.moved?.span === c.span && l.moved.word === c.word)) continue;
      listed.push(c);
      const { before, after } = context(text, c.start, c.end);
      let moved: MovedHalf | undefined;
      if (c.moved !== undefined) {
        const m = c.moved;
        const removal = m.end <= m.start;
        const words = removal ? c.added : text.slice(m.start, m.end);
        const around = context(text, m.start, m.end);
        moved = { before: around.before, words, after: around.after, removal };
      }
      items.push({
        key: c.handle,
        kind: "change",
        change: c,
        from: c.start,
        to: c.end,
        before,
        removed: c.removed,
        added: c.added,
        after,
        staged: span.steps.length > 0,
        ...(moved === undefined ? {} : { moved }),
      });
    }
  }
  for (const u of unapproved) {
    const { before, after } = context(text, u.start, u.end);
    items.push({
      key: `${u.edited ? "edited" : "new"}:${u.start}`,
      kind: u.edited ? "edited" : "new",
      from: u.start,
      to: u.end,
      before,
      removed: "",
      added: text.slice(u.start, u.end),
      after,
      staged: false,
      ...(u.edited && u.span !== undefined ? { span: u.span } : {}),
    });
  }
  return items.sort((a, b) => a.from - b.from || a.to - b.to);
}

/**
 * What pushing back on `item` names: a change to approved text by its handle, new text by its range
 * in the version the list was read in.
 */
export function pushTarget(item: ReviewItem): PushTarget {
  return item.change === undefined ? { start: item.from, end: item.to } : { change: item.change.handle };
}
