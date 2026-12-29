//! The link morph's decisions, with no DOM (the Code Factory design, "Link jumps morph the shared
//! element"): which keys a source names, which landing a jump arrives at, the ghost's box, the
//! flight's keyframes, and what the Motion setting comes to. `engine.ts` measures the page and draws;
//! everything it decides is here, so app/test/morph.test.mjs can hold it without a window.
//
// A pair is named by IDENTITY, never by matching text: a source (`data-morph="<keys>"`) and a landing
// (`data-morph-land="<key>"`) share a key, an id the app already holds (`task:…`, `design:…`,
// `span:…`, `session:<uuid>`). The text only rides along.

/** A box on the viewport, in CSS pixels. */
export interface Rect {
  readonly left: number;
  readonly top: number;
  readonly width: number;
  readonly height: number;
}

/**
 * A landing on the page: its key, the element it is (`ref`, compared by identity only), its box,
 * and the boxes of the ancestors that clip it (an overflow other than visible), innermost first.
 */
export interface Landing<T> {
  readonly key: string;
  readonly ref: T;
  readonly rect: Rect;
  readonly clips: readonly Rect[];
}

/** The Motion setting, as the Appearance dialog offers it. */
export type MotionSetting = "system" | "on" | "reduced" | "off";
/** What it comes to on this screen now: `<html data-motion>`. */
export type Motion = "on" | "reduced" | "off";

/** The keys a source's `data-morph` names, most specific first; blanks and repeats dropped. */
export function parseKeys(attr: string | null | undefined): readonly string[] {
  if (attr === null || attr === undefined) return [];
  const out: string[] = [];
  for (const k of attr.split(/\s+/)) if (k !== "" && !out.includes(k)) out.push(k);
  return out;
}

/** The `data-morph` value for `keys`, in order, skipping the absent ones. */
export function morphKeys(...keys: readonly (string | null | undefined)[]): string {
  return parseKeys(keys.filter((k): k is string => typeof k === "string").join(" ")).join(" ");
}

/** The overlap of two boxes, or `undefined` when they do not overlap. */
function overlap(a: Rect, b: Rect): Rect | undefined {
  const left = Math.max(a.left, b.left);
  const top = Math.max(a.top, b.top);
  const right = Math.min(a.left + a.width, b.left + b.width);
  const bottom = Math.min(a.top + a.height, b.top + b.height);
  return right > left && bottom > top ? { left, top, width: right - left, height: bottom - top } : undefined;
}

/**
 * Whether a landing can be seen: a box with an area, some of which is inside the viewport and every
 * ancestor that clips it. A landing on a hidden tab has no box; one scrolled out of its list is
 * clipped away.
 */
export function isVisible(rect: Rect, clips: readonly Rect[], viewport: Rect): boolean {
  if (!(rect.width > 0 && rect.height > 0)) return false;
  let seen = overlap(rect, viewport);
  for (const c of clips) {
    if (seen === undefined) return false;
    seen = overlap(seen, c);
  }
  return seen !== undefined;
}

/** How far (px) a landing must move before it counts as moved: subpixel layout noise does not. */
const MOVED_PX = 1;

const moved = (a: Rect, b: Rect): boolean =>
  Math.abs(a.left - b.left) > MOVED_PX || Math.abs(a.top - b.top) > MOVED_PX || Math.abs(a.width - b.width) > MOVED_PX || Math.abs(a.height - b.height) > MOVED_PX;

/**
 * The landing a jump arrives at, or `undefined` while there is none yet.
 *
 * `before` is what was visible for the keys at the click; `now` is every landing on the page now. A
 * landing counts only if it can be seen and is new since the click or has moved since: a click that
 * did not navigate does not fly. The first key with such a landing wins, so `span:x design:y` lands
 * on the span's mark and falls back to the design title. A later key is taken only once `fallback`
 * is set (the engine sets it halfway through its wait): the first key's landing often draws a frame
 * or two after a later one (a span's mark once the editor has its text, after the title).
 */
export function pickLanding<T>(
  keys: readonly string[],
  before: readonly Landing<T>[],
  now: readonly Landing<T>[],
  viewport: Rect,
  fallback = true,
): Landing<T> | undefined {
  for (const [i, key] of keys.entries()) {
    if (i > 0 && !fallback) return undefined;
    for (const l of now) {
      if (l.key !== key || !isVisible(l.rect, l.clips, viewport)) continue;
      const was = before.find((b) => b.ref === l.ref && b.key === key);
      if (was === undefined || moved(was.rect, l.rect)) return l;
    }
  }
  return undefined;
}

/** The ghost's box around a text's box: 6px either side, 4px above and below. */
export function ghostRect(r: Rect): Rect {
  return { left: r.left - 6, top: r.top - 4, width: r.width + 12, height: r.height + 8 };
}

const px = (r: Rect): { left: string; top: string; width: string; height: string } => ({
  left: `${r.left}px`,
  top: `${r.top}px`,
  width: `${r.width}px`,
  height: `${r.height}px`,
});

/** One keyframe: CSS properties, and where in the flight it falls. */
export type Frame = Readonly<Record<string, string | number>>;

/** The flight's four animations: the box, its afterimage, the source's text and the landing's. */
export interface Flight {
  readonly ghost: readonly Frame[];
  readonly echo: readonly Frame[];
  readonly from: readonly Frame[];
  readonly to: readonly Frame[];
}

/** The easing every part of the flight shares: spread out, so a mid-flight frame shows the move. */
export const FLIGHT_EASING = "cubic-bezier(0.3, 0, 0.1, 1)";
/** How far the afterimage trails the box. */
export const ECHO_DELAY_MS = 28;

/**
 * The flight from text box `a` to text box `b` (each padded by `ghostRect`). `sameText`: the source
 * and the landing carry the same words, so that one text flies, scaling from the source's size to
 * the landing's; otherwise the source's fades out over 0-50% while the landing's fades in over
 * 30-80%, so some text shows at every frame. `k` is the landing's font size over the source's.
 */
export function flightFrames(a: Rect, b: Rect, sameText: boolean, k: number): Flight {
  const ga = ghostRect(a);
  const gb = ghostRect(b);
  const scale = Number.isFinite(k) && k > 0 ? k : 1;
  return {
    ghost: [
      { ...px(ga), boxShadow: "2px 2px 0 0 var(--shadow-ink)" },
      { offset: 0.35, boxShadow: "6px 6px 0 0 var(--shadow-ink)" },
      { ...px(gb), boxShadow: "0 0 0 0 var(--shadow-ink)" },
    ],
    echo: [{ ...px(ga), opacity: 0.45 }, { offset: 0.7, opacity: 0.3 }, { ...px(gb), opacity: 0 }],
    // The two fades cross at 40%, each at 0.6 there: the source's holds most of its ink until then and
    // drops out by half way; the landing's comes in fast from 30%. Linear fades over the same ranges
    // would cross at 0.2, a frame with no readable text.
    from: sameText
      ? [{ opacity: 0, transform: "scale(1)" }, { opacity: 0, transform: `scale(${scale})` }]
      : [{ opacity: 1, transform: "scale(1)" }, { offset: 0.4, opacity: 0.6 }, { offset: 0.5, opacity: 0 }, { opacity: 0, transform: `scale(${scale})` }],
    to: sameText
      ? [{ opacity: 1, transform: `scale(${1 / scale})` }, { opacity: 1, transform: "scale(1)" }]
      : [{ opacity: 0, transform: `scale(${1 / scale})` }, { offset: 0.3, opacity: 0 }, { offset: 0.4, opacity: 0.6 }, { offset: 0.8, opacity: 1 }, { opacity: 1, transform: "scale(1)" }],
  };
}

/**
 * A property's value at `t` (0-1, along the keyframes' own offsets, linearly between them): what
 * the tests sample, the easing aside. Keyframes without an offset are spaced evenly, as WAAPI does.
 */
export function sampleAt(frames: readonly Frame[], prop: string, t: number): number | undefined {
  const n = frames.length;
  const offsets = frames.map((f, i) => (typeof f.offset === "number" ? f.offset : n === 1 ? 0 : i / (n - 1)));
  const points = frames.flatMap((f, i) => (typeof f[prop] === "number" ? [{ at: offsets[i] as number, v: f[prop] as number }] : []));
  if (points.length === 0) return undefined;
  const first = points[0] as { at: number; v: number };
  const last = points[points.length - 1] as { at: number; v: number };
  if (t <= first.at) return first.v;
  if (t >= last.at) return last.v;
  for (let i = 1; i < points.length; i++) {
    const p = points[i - 1] as { at: number; v: number };
    const q = points[i] as { at: number; v: number };
    if (t <= q.at) return q.at === p.at ? q.v : p.v + ((q.v - p.v) * (t - p.at)) / (q.at - p.at);
  }
  return last.v;
}

/** What the Motion setting comes to: System follows the OS's reduce-motion setting. */
export function resolveMotion(setting: MotionSetting, osReduce: boolean): Motion {
  if (setting === "system") return osReduce ? "reduced" : "on";
  return setting;
}

/** A duration token's value (`220ms`, `0.2s`) in ms, or `fallback` when it is not one. */
export function durationMs(value: string | null | undefined, fallback: number): number {
  const m = /^\s*(\d*\.?\d+)\s*(ms|s)\s*$/.exec(value ?? "");
  if (m === null) return fallback;
  const n = Number(m[1]);
  return m[2] === "s" ? n * 1000 : n;
}
