//! What find matches, with no DOM (the shell design, "Find is one bar in the top bar, over what the
//! tab shows"): the page's text as segments, one per text node, and the hits of a literal query in it.
//
// The query is literal: every regex syntax character is escaped here (node 22, which runs the tests,
// has no `RegExp.escape`). A run of whitespace in it matches any run of whitespace, so a query copied
// from wrapped text still finds it. The `u` flag gives Unicode simple case folding, which matches in
// the original string, so offsets never shift the way a `toLowerCase()` copy's can (`İ` lowers to two
// code units). Segments are searched block by block: a match never spans a break, so "end. Next"
// never matches across two paragraphs.

/** One text node's text; `breakBefore` when its block ancestor differs from the previous segment's. */
export interface Segment {
  readonly text: string;
  readonly breakBefore: boolean;
}

export interface FindOptions {
  readonly matchCase: boolean;
}

/** A place in the segments: segment `seg`, UTF-16 offset `off` into its text. */
export interface At {
  readonly seg: number;
  readonly off: number;
}

/** One match: from `start` to `end`, end exclusive. */
export interface Hit {
  readonly start: At;
  readonly end: At;
}

/** The most matches a search counts before it stops (the bar then says "10000+"). */
export const FIND_CAP = 10_000;

/**
 * `s` with every regex syntax character escaped, so it matches itself. Only those: under the `u` flag
 * an escaped character that is not one (`\-`) is a syntax error.
 */
export function escapeRegExp(s: string): string {
  return s.replace(/[\\^$.*+?()[\]{}|/]/g, "\\$&");
}

/** The pattern a query searches with, or `undefined` for an empty or all-space query. */
export function queryPattern(query: string, o: FindOptions): RegExp | undefined {
  if (query.trim() === "") return undefined;
  const source = query
    .split(/\s+/u)
    .map(escapeRegExp)
    .join("\\s+");
  return new RegExp(source, o.matchCase ? "gu" : "giu");
}

/** Where `pos` of a block falls, as a start (the segment it begins) or an end (the one it closes). */
function locate(starts: readonly number[], lengths: readonly number[], first: number, pos: number, asEnd: boolean): At {
  // Linear over a block's segments: a block is one paragraph's text nodes, a handful.
  for (let i = 0; i < starts.length; i++) {
    const s = starts[i] as number;
    const len = lengths[i] as number;
    if (len === 0) continue;
    if (asEnd ? pos > s && pos <= s + len : pos >= s && pos < s + len) return { seg: first + i, off: pos - s };
  }
  // Unreachable for a non-empty match inside the block; kept total for the type.
  return { seg: first, off: 0 };
}

/**
 * Every non-overlapping match of `query` in `segs`, in document order, at most `cap` of them;
 * `capped` when there were more.
 */
export function findMatches(segs: readonly Segment[], query: string, o: FindOptions, cap: number = FIND_CAP): { hits: Hit[]; capped: boolean } {
  const pattern = queryPattern(query, o);
  const hits: Hit[] = [];
  if (pattern === undefined || cap <= 0) return { hits, capped: false };
  let i = 0;
  while (i < segs.length) {
    // One block: segment i and the ones after it up to the next break.
    let j = i + 1;
    while (j < segs.length && !(segs[j] as Segment).breakBefore) j++;
    const starts: number[] = [];
    const lengths: number[] = [];
    let text = "";
    for (let k = i; k < j; k++) {
      const t = (segs[k] as Segment).text;
      starts.push(text.length);
      lengths.push(t.length);
      text += t;
    }
    pattern.lastIndex = 0;
    for (let m = pattern.exec(text); m !== null; m = pattern.exec(text)) {
      if (m[0].length === 0) {
        pattern.lastIndex++;
        continue;
      }
      if (hits.length === cap) return { hits, capped: true };
      hits.push({ start: locate(starts, lengths, i, m.index, false), end: locate(starts, lengths, i, m.index + m[0].length, true) });
    }
    i = j;
  }
  return { hits, capped: false };
}

/** The match after (`dir` 1) or before (-1) `current`, wrapping around; -1 when there is none. */
export function step(current: number, total: number, dir: 1 | -1): number {
  if (total <= 0) return -1;
  if (current < 0 || current >= total) return dir === 1 ? 0 : total - 1;
  return (((current + dir) % total) + total) % total;
}

const before = (a: At, b: At): boolean => a.seg < b.seg || (a.seg === b.seg && a.off < b.off);
const same = (a: At, b: At): boolean => a.seg === b.seg && a.off === b.off;

/**
 * Where the bar's place is once the page has re-rendered: the same hit when it still exists, else
 * the first one after it, else the last one; 0 with no place yet, -1 with no hits.
 */
export function keepPlace(prev: Hit | undefined, hits: readonly Hit[]): number {
  if (hits.length === 0) return -1;
  if (prev === undefined) return 0;
  for (let i = 0; i < hits.length; i++) {
    const h = hits[i] as Hit;
    if (same(h.start, prev.start) && same(h.end, prev.end)) return i;
  }
  for (let i = 0; i < hits.length; i++) if (before(prev.start, (hits[i] as Hit).start)) return i;
  return hits.length - 1;
}
