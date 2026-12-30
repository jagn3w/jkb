//! Find's DOM side (the shell design, "Find is one bar in the top bar, over what the tab shows"): the
//! text the operator can see in the active tab or the open modal, plus the text of closed folds; the
//! highlights; and bringing a match into view.
//
// It never edits the DOM React owns. Matches are `Range`s registered with `CSS.highlights`, never
// `<mark>` wrappers, which a re-render would drop or duplicate. Revealing a match sets `open` on the
// closed `<details>` around it, the one change it makes, and that is what a person clicking the fold
// does too (React's fold state syncs from the `toggle` event).
//
// Terminals and CodeMirror editors are left out: only their visible rows are in the DOM, so counting
// those would be wrong exactly where their text is longest. They search their own text (the terminal's
// find row, CodeMirror's panel), and the bar says so.

import type { FindFocus } from "./keys";
import type { At, Hit, Segment } from "./match";

/** What find never searches: its own bar, terminals, editors, and what is not text on screen. */
const SKIP = ".xterm, .cm-editor, [data-find-skip], script, style, input, textarea, select, noscript, template";

/** The highlight names: every match, and the current one drawn over it. */
export const HIGHLIGHT_ALL = "jkb-find";
export const HIGHLIGHT_CURRENT = "jkb-find-current";

/** Where find searches: the open modal dialog when there is one, else the active tab's pane. */
export function findRoot(doc: Document): HTMLElement | undefined {
  const modals = [...doc.querySelectorAll<HTMLElement>('[aria-modal="true"]')].filter((m) => m.isConnected && visible(m));
  const last = modals[modals.length - 1];
  if (last !== undefined) return last;
  return doc.querySelector<HTMLElement>("section.pane:not([hidden])") ?? undefined;
}

/** Where the keyboard's focus is, as find's keys see it (`keys.ts`). */
export function focusOf(el: Element | null): FindFocus {
  if (el === null) return "page";
  if (el.closest('[data-find-bar="page"]') !== null) return "bar";
  if (el.closest(".cm-editor") !== null) return "editor";
  if (el.closest(".terminal-frame") !== null) return "terminal";
  return "page";
}

/** What `collect` found: the segments, the text node behind each, and which are inside closed folds. */
export interface Collected {
  readonly segs: readonly Segment[];
  readonly nodes: readonly Text[];
  /** Per segment: its text is inside a closed `<details>`, counted and opened when reached. */
  readonly folded: readonly boolean[];
  /** The shown CodeMirror editors left out, which search their own text. */
  readonly editors: readonly Element[];
  /** How many shown terminals were left out. */
  readonly terminals: number;
}

const visible = (el: Element): boolean => el.checkVisibility({ visibilityProperty: true });

/** Whether an element's own display makes it part of its parent's line (so text runs on through it). */
const INLINE = new Set(["inline", "contents"]);

/**
 * The text of `root` find can search, in document order. Each text node is one of:
 * - shown: its element passes `checkVisibility()`;
 * - folded: it is inside closed `<details>` (not counting one whose own `<summary>` holds it), the
 *   outermost of them is shown, and nothing between the text and that fold hides it otherwise;
 * - hidden: anything else, which is skipped (a hidden pane or sub-tab page, a hover card's text).
 */
export function collect(root: HTMLElement): Collected {
  const segs: Segment[] = [];
  const nodes: Text[] = [];
  const folded: boolean[] = [];
  const editors: Element[] = [];
  let terminals = 0;
  const styles = new Map<Element, CSSStyleDeclaration>();
  const style = (el: Element): CSSStyleDeclaration => {
    let s = styles.get(el);
    if (s === undefined) {
      s = getComputedStyle(el);
      styles.set(el, s);
    }
    return s;
  };
  const blocks = new Map<Element, Element>();
  /** The nearest ancestor that starts its own line: text in two of them never matches as one. */
  const blockOf = (el: Element): Element => {
    const known = blocks.get(el);
    if (known !== undefined) return known;
    const parent = el.parentElement;
    const b = el === root || parent === null || !INLINE.has(style(el).display) ? el : blockOf(parent);
    blocks.set(el, b);
    return b;
  };
  const kinds = new Map<Element, "shown" | "folded" | "hidden">();
  const kindOf = (el: Element): "shown" | "folded" | "hidden" => {
    const known = kinds.get(el);
    if (known !== undefined) return known;
    let kind: "shown" | "folded" | "hidden" = "hidden";
    if (visible(el)) kind = "shown";
    else {
      // Walk up to the root, keeping the path: the outermost closed fold, then whatever lies between
      // the text and it, which may hide the text on its own.
      const path: Element[] = [];
      let outermost = -1;
      for (let at: Element | null = el; at !== null; at = at === root ? null : at.parentElement) {
        const child = path[path.length - 1];
        if (at instanceof HTMLDetailsElement && !at.open && (child === undefined || at.querySelector(":scope > summary") !== child)) outermost = path.length;
        path.push(at);
      }
      const blocked = path.slice(0, Math.max(0, outermost)).some((at) => {
        if (at instanceof HTMLDetailsElement && !at.open) return false;
        const s = style(at);
        return (at instanceof HTMLElement && at.hidden) || s.display === "none" || s.visibility === "hidden";
      });
      const fold = outermost === -1 ? undefined : path[outermost];
      if (fold !== undefined && !blocked && visible(fold)) kind = "folded";
    }
    kinds.set(el, kind);
    return kind;
  };

  const walker = root.ownerDocument.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, {
    acceptNode: (node) => {
      if (node instanceof Element) {
        if (node.matches(SKIP)) {
          if (node.matches(".cm-editor") && visible(node)) editors.push(node);
          else if (node.matches(".xterm") && visible(node)) terminals++;
          return NodeFilter.FILTER_REJECT;
        }
        return node.tagName === "BR" ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_SKIP;
      }
      return NodeFilter.FILTER_ACCEPT;
    },
  });
  let lastBlock: Element | undefined;
  let lineBreak = false;
  for (let n = walker.nextNode(); n !== null; n = walker.nextNode()) {
    if (n instanceof Element) {
      lineBreak = true; // A <br>: the text after it starts a new line.
      continue;
    }
    const text = n as Text;
    const parent = text.parentElement;
    if (parent === null || text.data.length === 0) continue;
    const kind = kindOf(parent);
    if (kind === "hidden") continue;
    const block = blockOf(parent);
    segs.push({ text: text.data, breakBefore: lineBreak || (lastBlock !== undefined && block !== lastBlock) });
    nodes.push(text);
    folded.push(kind === "folded");
    lastBlock = block;
    lineBreak = false;
  }
  return { segs, nodes, folded, editors, terminals };
}

/** The `Range` a hit covers in the nodes it was found in. */
export function rangeOf(hit: Hit, nodes: readonly Text[]): Range | undefined {
  const start = nodes[hit.start.seg];
  const end = nodes[hit.end.seg];
  if (start === undefined || end === undefined || !start.isConnected || !end.isConnected) return undefined;
  try {
    const r = start.ownerDocument.createRange();
    r.setStart(start, Math.min(hit.start.off, start.length));
    r.setEnd(end, Math.min(hit.end.off, end.length));
    return r;
  } catch {
    return undefined; // The text changed under it; the next collect redraws.
  }
}

/** Draw every hit, and the current one over them; nothing at all with no hits. */
export function paint(hits: readonly Hit[], current: number, nodes: readonly Text[]): void {
  if (typeof CSS === "undefined" || !("highlights" in CSS)) return;
  const all = hits.map((h) => rangeOf(h, nodes)).filter((r): r is Range => r !== undefined);
  CSS.highlights.set(HIGHLIGHT_ALL, new Highlight(...all));
  const hit = hits[current];
  const now = hit === undefined ? undefined : rangeOf(hit, nodes);
  CSS.highlights.set(HIGHLIGHT_CURRENT, now === undefined ? new Highlight() : new Highlight(now));
}

/** Take both highlights away. */
export function unpaint(): void {
  if (typeof CSS === "undefined" || !("highlights" in CSS)) return;
  CSS.highlights.delete(HIGHLIGHT_ALL);
  CSS.highlights.delete(HIGHLIGHT_CURRENT);
}

/** Whether `el` scrolls its content on the axis (it can, and has more than it shows). */
function scrolls(el: Element, axis: "y" | "x"): boolean {
  const s = getComputedStyle(el);
  const overflow = axis === "y" ? s.overflowY : s.overflowX;
  if (overflow !== "auto" && overflow !== "scroll" && overflow !== "overlay") return false;
  return axis === "y" ? el.scrollHeight > el.clientHeight : el.scrollWidth > el.clientWidth;
}

/**
 * Bring `hit` into view: open each closed `<details>` around it, outermost first, then scroll each
 * region that holds it, innermost first, so the match sits in the middle of the one it was outside.
 * Only the regions inside `root` scroll: never the frame around the panes (the fixed-frame rule),
 * which `scrollIntoView` would move too.
 */
export function reveal(hit: Hit, nodes: readonly Text[], root: HTMLElement): void {
  const node = nodes[hit.start.seg];
  if (node === undefined || !node.isConnected) return;
  const folds: HTMLDetailsElement[] = [];
  let child: Element | undefined;
  for (let at = node.parentElement; at !== null; at = at === root ? null : at.parentElement) {
    if (at instanceof HTMLDetailsElement && !at.open && (child === undefined || at.querySelector(":scope > summary") !== child)) folds.push(at);
    child = at;
  }
  for (const d of folds.reverse()) d.open = true;
  const range = rangeOf(hit, nodes);
  if (range === undefined) return;
  for (let at = node.parentElement; at !== null; at = at === root ? null : at.parentElement) {
    const r = range.getBoundingClientRect();
    const box = at.getBoundingClientRect();
    if (scrolls(at, "y") && (r.top < box.top || r.bottom > box.bottom)) at.scrollTop += r.top + r.height / 2 - (box.top + box.height / 2);
    if (scrolls(at, "x") && (r.left < box.left || r.right > box.right)) at.scrollLeft += r.left + r.width / 2 - (box.left + box.width / 2);
  }
}

/**
 * The previous current hit, said in the new segments: the same text nodes at their new places, so a
 * re-render that adds text above it keeps the bar on the same match. As it was when its nodes are gone.
 */
export function carry(hit: Hit | undefined, before: readonly Text[], after: readonly Text[]): Hit | undefined {
  if (hit === undefined) return undefined;
  const move = (at: At): At | undefined => {
    const node = before[at.seg];
    const seg = node === undefined ? -1 : after.indexOf(node);
    return seg === -1 ? undefined : { seg, off: at.off };
  };
  const start = move(hit.start);
  const end = move(hit.end);
  return start === undefined || end === undefined ? hit : { start, end };
}

/** Whether a mutation is one find must search again for: in the root, or a modal coming or going. */
function matters(record: MutationRecord, root: () => HTMLElement | undefined): boolean {
  const target = record.target instanceof Element ? record.target : record.target.parentElement;
  if (target === null) return false;
  if (target.closest(SKIP) !== null) return false;
  if (record.type === "attributes" && record.attributeName === "aria-modal") return true;
  const modal = (n: Node): boolean => n instanceof Element && (n.matches('[aria-modal="true"]') || n.querySelector('[aria-modal="true"]') !== null);
  if (record.type === "childList" && ([...record.addedNodes].some(modal) || [...record.removedNodes].some(modal))) return true;
  const r = root();
  return r !== undefined && (r === target || r.contains(target) || target.contains(r));
}

/** How long find waits for the page to settle before it searches again. */
export const RERUN_MS = 150;

/**
 * Call `rerun` once the page has settled after a change find cares about: text in the root, a fold
 * opened or closed, a modal coming or going, a pane shown or hidden. Painting registers ranges, which
 * mutates nothing, so this cannot loop. Returns what stops watching.
 */
export function watch(doc: Document, root: () => HTMLElement | undefined, rerun: () => void): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const observer = new MutationObserver((records) => {
    if (!records.some((r) => matters(r, root))) return;
    if (timer !== undefined) clearTimeout(timer);
    timer = setTimeout(() => {
      timer = undefined;
      rerun();
    }, RERUN_MS);
  });
  observer.observe(doc.body, { childList: true, characterData: true, subtree: true, attributes: true, attributeFilter: ["hidden", "open", "aria-modal"] });
  return () => {
    observer.disconnect();
    if (timer !== undefined) clearTimeout(timer);
  };
}
