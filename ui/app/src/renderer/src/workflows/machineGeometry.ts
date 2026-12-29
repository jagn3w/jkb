//! Where the Lifecycle pane draws a machine: every state, edge, edge label and marker placed by a
//! layered layout (`@dagrejs/dagre`, left to right), so no label sits on a node or another label.
//! Pure and synchronous: the same drawing and measure always give the same geometry.
//
// dagre places each edge label as a node of its own in the rank between the edge's ends, which is
// what keeps labels off nodes. The ranks come from the table, not dagre's own cycle breaking (below).

import { Graph, layout, type EdgeLabel, type GraphLabel, type NodeLabel } from "@dagrejs/dagre";
import { bundleSources, isSpineRow, moveWord, type Bundle, type GraphEdge, type GraphState, type MachineDrawing } from "@jkb/core";

/** A rectangle by its top-left corner. */
export interface Box {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface Point {
  x: number;
  y: number;
}

export interface MachineGeometry {
  width: number;
  height: number;
  /** One per state, in table order: the node's drawn box (a marker's reserved band excluded). */
  nodes: (Box & { id: string })[];
  /** One per drawn edge, in the drawing's order; `points` run from `row.from` to `row.to`. */
  edges: { key: string; row: GraphEdge; points: Point[]; label: Box; back: boolean }[];
  /** One per marker, in the drawing's order, sitting above its state. */
  markers: (Box & { to: string })[];
}

/** The text styles a measure is asked about: a node's name, its meta line, an edge or marker label. */
export type Font = "name" | "meta" | "label";
export type Measure = (text: string, font: Font) => number;

/** The node's drawn height, its least width, and the room around its text. */
const NODE_H = 46;
const NODE_MIN_W = 150;
const NODE_PAD_X = 16;
const MARKER_H = 18;
const MARKER_MIN_W = 86;
const MARKER_PAD_X = 10;
/** Between a marker and the node under it. */
const MARKER_GAP = 4;
const LABEL_H = 14;
const LABEL_PAD_X = 8;
const MARGIN = 16;
const NODESEP = 24;
const RANKSEP = 40;
const EDGESEP = 14;

/**
 * Text widths estimated from the styles in `workflows.css`: edge and marker labels are `--font-mono`
 * at 10px (6.1px a character); a node's name is the UI font at 12px, semibold, and its meta line at
 * 11px. Generous, so a real font narrower than the estimate leaves room rather than overlapping.
 */
export const estimate: Measure = (text, font) => text.length * (font === "label" ? 6.1 : font === "name" ? 7.4 : 6.4);

/** The spine layout's labels are the UI font at 10px: narrower than the fallback's mono, still generous. */
const spineEstimate = (text: string, font: Font): number => (font === "label" ? text.length * 5.6 : estimate(text, font));

/** A state's second line: who acts next, or `settled`; `undefined` for none. */
export function nodeMeta(s: GraphState): string | undefined {
  if (!s.next_role) return undefined;
  return s.settled ? "settled" : s.next_role;
}

/** A bundle's text in the fallback picture: its moves' words, `×N` for the distinct states they leave. */
export function markerText(m: Bundle): string {
  return `${m.groups.map((g) => moveWord(g.event)).join(" · ")} ×${bundleSources(m).length}`;
}

/** A drawn edge's key, as the table keys rows. */
export const edgeKey = (row: GraphEdge): string => `${row.from}|${row.event}`;

/**
 * Lay out what `machineDrawing` says to draw. `label` is each edge's text (its event, by default);
 * the pane passes one with the task's count on it, so the box fits what is printed.
 *
 * Ranks: states are ordered by breadth-first distance from the initial state (the first, if none
 * is initial) over every transition, collapsed rows included, with every settled state after every
 * live one, and a state nothing reaches after the rest. (Distance alone puts `landed` one step from
 * the initial state, through its collapsed rows, which would make `reopen` a forward edge and draw
 * the settled states mid-graph.) An edge whose target is not later than its source is a back edge
 * (`reopen`, `reject_design`, `rework`, …): dagre is given it reversed, so it never breaks a cycle
 * by its own heuristic, and its points are turned back round. Each collapsed marker row is an
 * invisible edge of weight 0, so `landed` ranks after the states that reach it without pulling
 * them about.
 */
export function machineGeometry(d: MachineDrawing, measure: Measure = estimate, label: (row: GraphEdge) => string = (r) => r.event): MachineGeometry {
  if (d.states.length === 0) return { width: 2 * MARGIN, height: 2 * MARGIN, nodes: [], edges: [], markers: [] };
  const depth = ranks(d);
  const isBack = (from: string, to: string): boolean => (depth.get(to) ?? 0) <= (depth.get(from) ?? 0);
  const known = new Set(d.states.map((s) => s.name));

  const g = new Graph<GraphLabel, NodeLabel, EdgeLabel>({ multigraph: true });
  g.setGraph({ rankdir: "LR", ranker: "network-simplex", nodesep: NODESEP, ranksep: RANKSEP, edgesep: EDGESEP, marginx: MARGIN, marginy: MARGIN });

  const markerOf = new Map(d.bundles.map((m) => [m.to, m]));
  const markerW = (m: Bundle): number => Math.max(MARKER_MIN_W, measure(markerText(m), "label") + 2 * MARKER_PAD_X);
  const reserve = (id: string): number => (markerOf.has(id) ? MARKER_H + MARKER_GAP : 0);
  for (const s of d.states) {
    const meta = nodeMeta(s);
    const text = Math.max(measure(s.name, "name"), meta === undefined ? 0 : measure(meta, "meta"));
    const m = markerOf.get(s.name);
    const w = Math.max(NODE_MIN_W, Math.ceil(text) + 2 * NODE_PAD_X, m === undefined ? 0 : markerW(m));
    g.setNode(s.name, { width: w, height: NODE_H + reserve(s.name) });
  }

  const drawn = d.edges.filter((r): r is GraphEdge & { readonly to: string } => r.to !== null && known.has(r.from) && known.has(r.to));
  for (const r of drawn) {
    const w = Math.ceil(measure(label(r), "label")) + 2 * LABEL_PAD_X;
    const [v, u] = isBack(r.from, r.to) ? [r.to, r.from] : [r.from, r.to];
    g.setEdge(v, u, { width: w, height: LABEL_H, labelpos: "c" }, edgeKey(r));
  }
  for (const m of d.bundles) {
    for (const r of m.groups.flatMap((x) => x.rows)) {
      if (r.to === null || !known.has(r.from) || !known.has(r.to)) continue;
      const [v, u] = isBack(r.from, r.to) ? [r.to, r.from] : [r.from, r.to];
      g.setEdge(v, u, { width: 0, height: 0, weight: 0 }, `marker:${edgeKey(r)}`);
    }
  }

  layout(g);

  const boxes = new Map<string, Box>();
  const nodes = d.states.map((s) => {
    const n = g.node(s.name);
    const top = (n.y ?? 0) - n.height / 2 + reserve(s.name);
    const box = { x: (n.x ?? 0) - n.width / 2, y: top, w: n.width, h: NODE_H };
    boxes.set(s.name, box);
    return { id: s.name, ...box };
  });

  const edges = drawn.map((r) => {
    const back = isBack(r.from, r.to);
    const e = back ? g.edge(r.to, r.from, edgeKey(r)) : g.edge(r.from, r.to, edgeKey(r));
    const points = (e.points ?? []).map((p) => ({ x: p.x, y: p.y }));
    if (back) points.reverse();
    // dagre ends an edge on the box it laid out, which for a state with a marker includes the band
    // reserved above it: end it on the state's drawn box instead.
    const from = boxes.get(r.from);
    const to = boxes.get(r.to);
    if (points.length >= 2 && from !== undefined && to !== undefined) {
      points[0] = clip(from, points[1] as Point);
      points[points.length - 1] = clip(to, points[points.length - 2] as Point);
    }
    const w = e.width ?? 0;
    const h = e.height ?? 0;
    return { key: edgeKey(r), row: r, points, label: { x: (e.x ?? 0) - w / 2, y: (e.y ?? 0) - h / 2, w, h }, back };
  });

  const markers = d.bundles.flatMap((m) => {
    const n = boxes.get(m.to);
    if (n === undefined) return [];
    const w = markerW(m);
    return [{ to: m.to, x: n.x + (n.w - w) / 2, y: n.y - MARKER_GAP - MARKER_H, w, h: MARKER_H }];
  });

  // dagre's own extent covers nodes and labels but not the bends of a long edge, which can route
  // outside it: frame everything drawn, with the margin all round.
  const all = [...nodes, ...markers, ...edges.map((e) => e.label), ...edges.flatMap((e) => e.points.map((p) => ({ ...p, w: 0, h: 0 })))];
  const minX = Math.min(...all.map((b) => b.x));
  const minY = Math.min(...all.map((b) => b.y));
  const dx = MARGIN - minX;
  const dy = MARGIN - minY;
  const shift = <T extends Point>(b: T): T => ({ ...b, x: b.x + dx, y: b.y + dy });
  return {
    width: Math.max(...all.map((b) => b.x + b.w)) - minX + 2 * MARGIN,
    height: Math.max(...all.map((b) => b.y + b.h)) - minY + 2 * MARGIN,
    nodes: nodes.map(shift),
    edges: edges.map((e) => ({ ...e, points: e.points.map(shift), label: shift(e.label) })),
    markers: markers.map(shift),
  };
}

/**
 * Each state's place in the order dagre is handed: breadth-first distance from the initial state
 * (or the first) along every drawn edge and collapsed row; a state nothing reaches starts a layer
 * after the rest; then every settled state one past the last live one.
 */
function ranks(d: MachineDrawing): Map<string, number> {
  const ids = d.states.map((s) => s.name);
  const known = new Set(ids);
  const rows = [...d.edges, ...d.bundles.flatMap((m) => m.groups.flatMap((g) => g.rows))].filter(
    (r): r is GraphEdge & { readonly to: string } => r.to !== null && known.has(r.from) && known.has(r.to),
  );
  const depth = new Map<string, number>();
  const queue: string[] = [];
  const walk = (): void => {
    while (queue.length > 0) {
      const at = queue.shift() as string;
      const next = (depth.get(at) as number) + 1;
      for (const r of rows) {
        if (r.from === at && !depth.has(r.to)) {
          depth.set(r.to, next);
          queue.push(r.to);
        }
      }
    }
  };
  const root = d.states.find((s) => s.initial)?.name ?? (ids[0] as string);
  depth.set(root, 0);
  queue.push(root);
  walk();
  for (const id of ids) {
    if (!depth.has(id)) {
      depth.set(id, Math.max(...depth.values()) + 1);
      queue.push(id);
      walk();
    }
  }
  const live = d.states.filter((s) => !s.settled).map((s) => depth.get(s.name) as number);
  const last = live.length === 0 ? -1 : Math.max(...live);
  for (const s of d.states) if (s.settled) depth.set(s.name, last + 1);
  return depth;
}

/** Where the line from `p` to `box`'s centre crosses `box`'s border. */
function clip(box: Box, p: Point): Point {
  const cx = box.x + box.w / 2;
  const cy = box.y + box.h / 2;
  const dx = p.x - cx;
  const dy = p.y - cy;
  if (dx === 0 && dy === 0) return { x: cx, y: cy };
  const hw = box.w / 2;
  const hh = box.h / 2;
  const s = Math.abs(dy) * hw > Math.abs(dx) * hh ? hh / Math.abs(dy) : hw / Math.abs(dx);
  return { x: cx + dx * s, y: cy + dy * s };
}

// ---- the spine layout ----------------------------------------------------------------------------

/** A label's box and the lines it prints, top to bottom. */
export interface LabelBox extends Box {
  readonly lines: readonly string[];
}

/** Which row of the picture a state sits in. */
export type Lane = "spine" | "upper" | "lower";

/** A state as the spine layout draws it. */
export interface SpineNode extends Box {
  readonly id: string;
  readonly lane: Lane;
  /** `success`: the spine's last state; `side`: every other settled state; absent for a live one. */
  readonly ending?: "success" | "side";
  readonly nameLines: readonly string[];
  readonly metaLines: readonly string[];
}

/** What an edge is in the spine layout: a step of the main path, a loop over it, or a link off it. */
export type EdgeKind = "spine" | "loop" | "link";

/** One drawn edge: `points` run from `row.from` to `row.to`, a polyline. */
export interface SpineEdge {
  readonly key: string;
  readonly row: GraphEdge;
  readonly kind: EdgeKind;
  readonly points: readonly Point[];
  readonly label: LabelBox;
  /** It runs to an earlier state of the main path. */
  readonly back: boolean;
}

/**
 * A bundle, or a single move into or out of a side ending, drawn as a faint bus under the spine:
 * a short tick from each source down (or up) to the bus, the bus, and a connector into the target.
 */
export interface Bus {
  /** `bundle` for a `Bundle` (selected by its target), `edge` for one row. */
  readonly kind: "bundle" | "edge";
  readonly to: string;
  /** Its rows, in table order. */
  readonly rows: readonly GraphEdge[];
  readonly y: number;
  readonly x1: number;
  readonly x2: number;
  readonly ticks: readonly { readonly from: string; readonly points: readonly Point[] }[];
  readonly connector: readonly Point[];
  readonly label: LabelBox;
}

/** The mark a task enters by: a filled dot, and the arrow from it into the initial state. */
export interface StartMark {
  readonly cx: number;
  readonly cy: number;
  readonly r: number;
  readonly to: string;
  readonly points: readonly Point[];
}

export interface SpineGeometry {
  readonly width: number;
  readonly height: number;
  /** One per state drawn, in table order (an off-spine live state is not drawn without side moves). */
  readonly nodes: readonly SpineNode[];
  readonly start: StartMark | undefined;
  readonly edges: readonly SpineEdge[];
  readonly buses: readonly Bus[];
}

/** The texts the layout sizes: a state's name and second line, and a move's label. */
export interface SpineText {
  readonly name: (s: GraphState) => string;
  readonly meta: (s: GraphState) => string | undefined;
  readonly label: (row: GraphEdge) => string;
  /** A bundle's label, from its rows. */
  readonly bundle: (rows: readonly GraphEdge[]) => string;
}

const S_NODE_W = 112;
const S_PAD_X = 8;
const S_PAD_Y = 7;
const NAME_LH = 14;
const META_LH = 13;
const LINE_H = 12;
const LABEL_MAX = 76;
const S_LABEL_PAD = 4;
const GAP_MIN = 64;
/** The room kept at the left of a gap an upper state's bus ticks pass down through. */
const TICK_ROOM = 24;
const TICK_STEP = 7;
const START_R = 6;
const START_W = 34;
const ARC_BASE = 18;
const ARC_STEP = 22;
const UPPER_GAP = 30;
const BUS_FIRST = 26;
const BUS_STEP = 24;
const LOWER_GAP = 22;
const ENDING_GAP = 24;
/** Between the last bus and the first bus label's row, and each label row's height. */
const BUS_LABEL_GAP = 6;
const BUS_LABEL_ROW = LINE_H + 8;

/** `text` broken at spaces into lines no wider than `max` (a word wider than that is a line alone). */
export function wrap(text: string, max: number, font: Font, measure: Measure): string[] {
  const words = text.split(/\s+/).filter((w) => w !== "");
  const lines: string[] = [];
  let line = "";
  for (const w of words) {
    const next = line === "" ? w : `${line} ${w}`;
    if (line !== "" && measure(next, font) > max) {
      lines.push(line);
      line = w;
    } else {
      line = next;
    }
  }
  if (line !== "") lines.push(line);
  return lines;
}

function labelBox(lines: readonly string[], measure: Measure, cx: number, bottom: number): LabelBox {
  const w = Math.ceil(Math.max(0, ...lines.map((l) => measure(l, "label")))) + 2 * S_LABEL_PAD;
  const h = lines.length * LINE_H + 2;
  return { x: cx - w / 2, y: bottom - h, w, h, lines };
}

/** Whether two boxes share area; touching edges do not. */
function meets(a: Box, b: Box): boolean {
  const e = 0.01;
  return a.x + e < b.x + b.w && b.x + e < a.x + a.w && a.y + e < b.y + b.h && b.y + e < a.y + a.h;
}

/** The first candidate box that meets none of `placed`; the first candidate when every one does. */
function firstFree(candidates: readonly LabelBox[], placed: readonly Box[]): LabelBox {
  return candidates.find((c) => !placed.some((p) => meets(c, p))) ?? (candidates[0] as LabelBox);
}

/** Whether the segment `a`–`b` passes through the inside of box `r` (Liang–Barsky); along an edge does not. */
function passes(a: Point, b: Point, r: Box): boolean {
  let t0 = 0;
  let t1 = 1;
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  for (const [p, q] of [
    [-dx, a.x - r.x],
    [dx, r.x + r.w - a.x],
    [-dy, a.y - r.y],
    [dy, r.y + r.h - a.y],
  ] as const) {
    if (p === 0) {
      if (q <= 0) return false;
    } else {
      const t = q / p;
      if (p < 0) t0 = Math.max(t0, t);
      else t1 = Math.min(t1, t);
    }
  }
  return t1 - t0 > 1e-6;
}

/** A drawn line, and whose label may sit on it. */
interface Owned {
  readonly owner: string;
  readonly points: readonly Point[];
}

/**
 * The first candidate that meets no placed box and that no line but its owner's passes through: so
 * no two labels meet and no line crosses a label but its own. `undefined` when none is clear.
 */
function firstClear(candidates: readonly LabelBox[], placed: readonly Box[], lines: readonly Owned[], owner: string): LabelBox | undefined {
  return candidates.find(
    (c) => !placed.some((p) => meets(c, p)) && !lines.some((l) => l.owner !== owner && l.points.some((p, i) => i > 0 && passes(l.points[i - 1] as Point, p, c))),
  );
}

/** An attachment of a line to a node's top or bottom edge, ordered so lines do not cross there. */
interface Slot {
  readonly id: string;
  /** Ordering key: lower first, left to right. */
  readonly order: number;
}

/**
 * Lay out a machine along its main path (the design's "three lanes"): the spine states in one row,
 * left to right in `spine` order, with a start mark before the first and the success ending last;
 * every other settled state (a side ending) in the lower lane under the success ending; live states
 * off the spine in the upper lane, each above the gap nearest the spine states it connects to.
 *
 * Steps of the main path are straight arrows between neighbouring spine states, labelled above the
 * line. Every other move between spine states is a loop: an orthogonal arc above the spine whose
 * height grows with its span, so a loop nested in another is drawn under it and two never cross.
 * Moves to and from the upper lane are straight links. Bundles, and single moves into or out of a
 * side ending, are buses under the spine: a tick from each source, the bus, a connector into the
 * target. With `sideMoves` off only the start, the spine and the endings are drawn.
 *
 * Pure and synchronous, as `machineGeometry` is: the same drawing and measure give the same picture.
 */
export function spineGeometry(d: MachineDrawing, measure: Measure = spineEstimate, text: SpineText, sideMoves = true): SpineGeometry {
  const byName = new Map(d.states.map((s) => [s.name, s]));
  const spine = d.spine.filter((id) => byName.has(id));
  const col = new Map(spine.map((id, i) => [id, i]));
  const success = spine.at(-1);
  const lower = d.states.filter((s) => s.settled && !col.has(s.name)).map((s) => s.name);
  const upper = sideMoves ? d.states.filter((s) => !s.settled && !col.has(s.name)).map((s) => s.name) : [];
  const lane = (id: string): Lane | undefined => (col.has(id) ? "spine" : lower.includes(id) ? "lower" : upper.includes(id) ? "upper" : undefined);

  // ---- node sizes
  const sized = new Map<string, { w: number; nameLines: string[]; metaLines: string[] }>();
  for (const s of d.states) {
    if (lane(s.name) === undefined) continue;
    const name = text.name(s);
    const meta = text.meta(s);
    const widest = Math.max(...name.split(/\s+/).map((w) => measure(w, "name")), ...(meta === undefined ? [0] : meta.split(/\s+/).map((w) => measure(w, "meta"))));
    const w = Math.max(S_NODE_W, Math.ceil(widest) + 2 * S_PAD_X);
    sized.set(s.name, {
      w,
      nameLines: wrap(name, w - 2 * S_PAD_X, "name", measure),
      metaLines: meta === undefined || meta === "" ? [] : wrap(meta, w - 2 * S_PAD_X, "meta", measure),
    });
  }
  const heightOf = (id: string): number => {
    const z = sized.get(id);
    return z === undefined ? 0 : 2 * S_PAD_Y + z.nameLines.length * NAME_LH + z.metaLines.length * META_LH;
  };
  const colW = Math.max(S_NODE_W, ...spine.map((id) => sized.get(id)?.w ?? 0));
  const spineH = Math.max(0, ...spine.map(heightOf));

  // ---- classify the drawn rows
  const known = (id: string | null): id is string => id !== null && lane(id) !== undefined;
  const rows = d.edges.filter((r): r is GraphEdge & { readonly to: string } => known(r.from) && known(r.to));
  const spineRows = rows.filter((r) => isSpineRow(spine, r));
  const loops = sideMoves ? rows.filter((r) => !isSpineRow(spine, r) && lane(r.from) === "spine" && lane(r.to) === "spine") : [];
  const onLower = sideMoves ? rows.filter((r) => !isSpineRow(spine, r) && (lane(r.from) === "lower" || lane(r.to) === "lower")) : [];
  const links = sideMoves
    ? rows.filter((r) => !isSpineRow(spine, r) && lane(r.from) !== "lower" && lane(r.to) !== "lower" && (lane(r.from) === "upper" || lane(r.to) === "upper"))
    : [];
  const bundles = sideMoves ? d.bundles.filter((b) => known(b.to)) : [];

  // ---- the gaps: upper states first, so a gap that ticks pass through is widened for them
  const gaps = Math.max(0, spine.length - 1);
  const gapOf = new Map<string, number>();
  const taken = new Set<number>();
  for (const u of upper) {
    const touched = [...rows.filter((r) => r.from === u).map((r) => r.to), ...rows.filter((r) => r.to === u).map((r) => r.from)]
      .map((id) => col.get(id))
      .filter((c): c is number => c !== undefined);
    if (gaps === 0) continue;
    const mean = touched.length === 0 ? 0 : touched.reduce((a, b) => a + b, 0) / touched.length;
    const want = Math.min(gaps - 1, Math.max(0, Math.round(mean - 0.5)));
    let g = want;
    for (let k = 0; k < gaps; k++) {
      const c = [want + k, want - k].find((x) => x >= 0 && x < gaps && !taken.has(x));
      if (c !== undefined) {
        g = c;
        break;
      }
    }
    taken.add(g);
    gapOf.set(u, g);
  }
  const labelText = new Map<string, string[]>();
  const lines = (r: GraphEdge, max: number): string[] => {
    const k = `${edgeKey(r)}\u0000${max}`;
    let l = labelText.get(k);
    if (l === undefined) {
      l = wrap(text.label(r), max, "label", measure);
      labelText.set(k, l);
    }
    return l;
  };
  const gapW: number[] = [];
  for (let i = 0; i < gaps; i++) {
    const inGap = spineRows.filter((r) => col.get(r.from) === i);
    const widest = Math.max(0, ...inGap.map((r) => Math.max(...lines(r, LABEL_MAX).map((l) => measure(l, "label")))));
    gapW.push(Math.max(GAP_MIN, Math.ceil(widest) + 2 * S_LABEL_PAD + 8) + (taken.has(i) ? TICK_ROOM : 0));
  }
  const colX: number[] = [];
  let x = MARGIN + START_W;
  for (let i = 0; i < spine.length; i++) {
    colX.push(x);
    x += colW + (gapW[i] ?? 0);
  }
  const gapLeft = (i: number): number => (colX[i] as number) + colW;

  // ---- loops: levels by span, nested ones lower
  const span = (r: GraphEdge & { readonly to: string }): [number, number] => {
    const a = col.get(r.from) as number;
    const b = col.get(r.to) as number;
    return [Math.min(a, b), Math.max(a, b)];
  };
  const order = [...loops].sort((p, q) => {
    const [a0, a1] = span(p);
    const [b0, b1] = span(q);
    return a1 - a0 - (b1 - b0) || a0 - b0 || edgeKey(p).localeCompare(edgeKey(q));
  });
  const level = new Map<string, number>();
  for (const r of order) {
    const [lo, hi] = span(r);
    let lv = 1;
    for (const q of order) {
      const l = level.get(edgeKey(q));
      if (l === undefined) continue;
      const [qlo, qhi] = span(q);
      if (qlo >= lo && qhi <= hi) lv = Math.max(lv, l + 1);
    }
    level.set(edgeKey(r), lv);
  }
  const maxLevel = Math.max(0, ...level.values());

  // ---- vertical bands
  const spineLabelH = Math.max(
    0,
    ...Array.from({ length: gaps }, (_, i) =>
      spineRows.filter((r) => col.get(r.from) === i).reduce((h, r) => h + lines(r, LABEL_MAX).length * LINE_H + 2, 0),
    ),
  );
  const band = Math.max(0, spineLabelH + 3 - spineH / 2);
  const upperH = upper.length === 0 ? 0 : Math.max(...upper.map(heightOf));
  const linkRoom = links.length === 0 ? 0 : 3 * LINE_H;
  const upperTop = MARGIN;
  const arcsTop = upperTop + (upper.length === 0 ? 0 : upperH + UPPER_GAP + linkRoom);
  const arcsH = maxLevel === 0 ? 0 : (maxLevel - 1) * ARC_STEP + LINE_H + 6;
  const spineTop = arcsTop + arcsH + (maxLevel === 0 ? 0 : ARC_BASE) + band;
  const mid = spineTop + spineH / 2;
  const spineBottom = spineTop + spineH;
  const arcY = (lv: number): number => spineTop - band - ARC_BASE - (lv - 1) * ARC_STEP;

  // ---- nodes
  const boxes = new Map<string, Box>();
  for (const id of spine) {
    const i = col.get(id) as number;
    const w = sized.get(id)?.w ?? colW;
    boxes.set(id, { x: (colX[i] as number) + (colW - w) / 2, y: spineTop, w, h: spineH });
  }
  const specs: { to: string; rows: GraphEdge[]; kind: "bundle" | "edge" }[] = [
    ...bundles.map((b) => ({ to: b.to, rows: b.groups.flatMap((g) => g.rows), kind: "bundle" as const })),
    ...onLower.map((r) => ({ to: r.to, rows: [r as GraphEdge], kind: "edge" as const })),
  ];
  const busTop = spineBottom + BUS_FIRST;
  const busCount = specs.length;
  // Each bus's label has a row of its own below the last bus, so the ticks dropping to later buses
  // never pass through it; the lower lane goes below those rows.
  const lastBus = busCount === 0 ? spineBottom : busTop + (busCount - 1) * BUS_STEP;
  const busLabelRow = (i: number): number => lastBus + BUS_LABEL_GAP + (i + 1) * BUS_LABEL_ROW;
  const lowerTop = (busCount === 0 ? spineBottom : busLabelRow(busCount - 1)) + LOWER_GAP;
  const lastX = success === undefined ? x : (colX[col.get(success) as number] as number);
  let lx = lastX + colW;
  for (const id of lower) {
    const w = sized.get(id)?.w ?? S_NODE_W;
    lx -= w;
    boxes.set(id, { x: lx, y: lowerTop, w, h: heightOf(id) });
    lx -= ENDING_GAP;
  }
  for (const u of upper) {
    const w = sized.get(u)?.w ?? S_NODE_W;
    const g = gapOf.get(u);
    const cx = g === undefined ? MARGIN + START_W + w / 2 : gapLeft(g) + TICK_ROOM / 2;
    boxes.set(u, { x: cx - w / 2, y: upperTop + (upperH - heightOf(u)), w, h: heightOf(u) });
  }
  // Two upper states over one gap side by side would meet: push each right of the one before.
  const uppers = [...upper].sort((a, b) => (boxes.get(a) as Box).x - (boxes.get(b) as Box).x);
  for (let i = 1; i < uppers.length; i++) {
    const prev = boxes.get(uppers[i - 1] as string) as Box;
    const cur = boxes.get(uppers[i] as string) as Box;
    if (cur.x < prev.x + prev.w + ENDING_GAP) boxes.set(uppers[i] as string, { ...cur, x: prev.x + prev.w + ENDING_GAP });
  }

  // ---- attachments on node tops (loops, links) and bottoms (buses)
  const tops = new Map<string, Slot[]>();
  const bottoms = new Map<string, Slot[]>();
  const attach = (where: Map<string, Slot[]>, node: string, slot: Slot): void => {
    const list = where.get(node) ?? [];
    list.push(slot);
    where.set(node, list);
  };
  for (const r of loops) {
    const k = edgeKey(r);
    const lv = level.get(k) as number;
    const a = col.get(r.from) as number;
    const b = col.get(r.to) as number;
    // At each end: lines running left first, the outer ones right of the inner; then links; then
    // lines running right, the outer ones left of the inner. So no line crosses another at a node.
    attach(tops, r.from, { id: `loop:${k}`, order: b < a ? lv : 2000 - lv });
    attach(tops, r.to, { id: `loop:${k}`, order: a < b ? lv : 2000 - lv });
  }
  for (const r of links) {
    const k = edgeKey(r);
    for (const end of [r.from, r.to]) {
      if (lane(end) === "spine") attach(tops, end, { id: `link:${k}`, order: 1000 });
      else attach(bottoms, end, { id: `link:${k}`, order: 1000 });
    }
  }
  const ordered = [...specs].sort((p, q) => {
    const rank = (s: (typeof specs)[number]): number => (lane(s.to) === "lower" ? 1000 : (col.get(s.to) ?? 500));
    return rank(p) - rank(q);
  });
  ordered.forEach((spec, i) => {
    const sources = [...new Set(spec.rows.map((r) => r.from))];
    for (const src of sources) {
      if (lane(src) === "lower") attach(tops, src, { id: `bus:${i}:${src}`, order: i });
      else attach(bottoms, src, { id: `bus:${i}:${src}`, order: i });
    }
    if (lane(spec.to) === "lower") attach(tops, spec.to, { id: `bus:${i}:to`, order: i });
    else attach(bottoms, spec.to, { id: `bus:${i}:to`, order: i });
  });
  const slotX = new Map<string, number>();
  const place = (where: Map<string, Slot[]>, edge: "top" | "bottom"): void => {
    for (const [node, list] of where) {
      const b = boxes.get(node);
      if (b === undefined) continue;
      const sorted = [...list].sort((p, q) => p.order - q.order || p.id.localeCompare(q.id));
      // An upper state's bus ticks drop through the room kept at the left of its gap.
      const g = edge === "bottom" && lane(node) === "upper" ? gapOf.get(node) : undefined;
      const ticks = g === undefined ? [] : sorted.filter((s) => s.id.startsWith("bus:"));
      ticks.forEach((s, j) => slotX.set(`${edge}:${node}:${s.id}`, gapLeft(g as number) + 6 + j * TICK_STEP));
      const rest = sorted.filter((s) => !ticks.includes(s));
      rest.forEach((s, j) => slotX.set(`${edge}:${node}:${s.id}`, b.x + (b.w * (j + 1)) / (rest.length + 1)));
    }
  };
  place(tops, "top");
  place(bottoms, "bottom");
  const at = (edge: "top" | "bottom", node: string, id: string): Point => {
    const b = boxes.get(node) as Box;
    return { x: slotX.get(`${edge}:${node}:${id}`) ?? b.x + b.w / 2, y: edge === "top" ? b.y : b.y + b.h };
  };

  const placed: Box[] = [...boxes.values()];
  const edges: SpineEdge[] = [];

  // ---- every line first, then the labels: a label is placed where no line but its own passes
  // through it and no other label or node is (operator screenshot 2026-12-20: the bottom bundles'
  // labels ran into each other and into the lines).
  const lineList: Owned[] = [];
  const spineLines: { r: GraphEdge; points: Point[]; cx: number; owner: string }[] = [];
  for (let i = 0; i < gaps; i++) {
    const from = spine[i] as string;
    const to = spine[i + 1] as string;
    const a = boxes.get(from) as Box;
    const b = boxes.get(to) as Box;
    const points = [
      { x: a.x + a.w, y: mid },
      { x: b.x, y: mid },
    ];
    const cx = gapLeft(i) + (taken.has(i) ? TICK_ROOM : 0) + ((gapW[i] as number) - (taken.has(i) ? TICK_ROOM : 0)) / 2;
    for (const r of spineRows.filter((x) => x.from === from && x.to === to)) {
      const owner = `edge:${edgeKey(r)}`;
      spineLines.push({ r, points, cx, owner });
      lineList.push({ owner, points });
    }
  }
  const loopLines = order.map((r) => {
    const k = edgeKey(r);
    const y = arcY(level.get(k) as number);
    const p0 = at("top", r.from, `loop:${k}`);
    const p1 = at("top", r.to, `loop:${k}`);
    const points = [p0, { x: p0.x, y }, { x: p1.x, y }, p1];
    lineList.push({ owner: `edge:${k}`, points });
    return { r, k, y, points, p0, p1 };
  });
  const linkLines = links.map((r) => {
    const k = edgeKey(r);
    const end = (id: string): Point => (lane(id) === "spine" ? at("top", id, `link:${k}`) : at("bottom", id, `link:${k}`));
    const both = lane(r.from) === "upper" && lane(r.to) === "upper";
    const points = both ? [clip(boxes.get(r.from) as Box, centre(boxes.get(r.to) as Box)), clip(boxes.get(r.to) as Box, centre(boxes.get(r.from) as Box))] : [end(r.from), end(r.to)];
    lineList.push({ owner: `edge:${k}`, points });
    return { r, k, points };
  });
  const busLines = ordered.map((spec, i) => {
    const y = busTop + i * BUS_STEP;
    const sources = [...new Set(spec.rows.map((r) => r.from))];
    const ticks = sources.map((src) => {
      const edge = lane(src) === "lower" ? "top" : "bottom";
      const p = at(edge, src, `bus:${i}:${src}`);
      return { from: src, points: [p, { x: p.x, y }] };
    });
    const tEdge = lane(spec.to) === "lower" ? "top" : "bottom";
    const q = at(tEdge, spec.to, `bus:${i}:to`);
    const connector = [{ x: q.x, y }, q];
    const xs = [...ticks.map((t) => (t.points[0] as Point).x), q.x];
    const x1 = Math.min(...xs);
    const x2 = Math.max(...xs);
    const owner = `bus:${i}`;
    lineList.push({ owner, points: [{ x: x1, y }, { x: x2, y }] }, ...ticks.map((t) => ({ owner, points: t.points })), { owner, points: connector });
    return { spec, i, y, ticks, connector, x1, x2, owner };
  });
  // Right of every node and line: where a label is clear of all of them, in its own row.
  const clearRight = Math.max(x, ...[...boxes.values()].map((b) => b.x + b.w), ...lineList.flatMap((l) => l.points.map((p) => p.x))) + 6;

  // ---- the spine's steps: stacked above their line, else below it
  const stacks = new Map<string, { above: number; below: number }>();
  for (const { r, points, cx, owner } of spineLines) {
    const key = `${r.from}|${r.to}`;
    const st = stacks.get(key) ?? { above: mid - 3, below: mid + 3 };
    const l = lines(r, LABEL_MAX);
    const above = labelBox(l, measure, cx, st.above);
    const belowBox = labelBox(l, measure, cx, 0);
    const below = { ...belowBox, y: st.below };
    const label = firstClear([above, below], placed, lineList, owner) ?? above;
    if (label === below) st.below = below.y + below.h;
    else st.above = label.y;
    stacks.set(key, st);
    placed.push(label);
    edges.push({ key: edgeKey(r), row: r, kind: "spine", points, label, back: false });
  }

  // ---- loops: on their arc, wherever along it is clear
  for (const { r, k, y, points, p0, p1 } of loopLines) {
    const lo = Math.min(p0.x, p1.x);
    const hi = Math.max(p0.x, p1.x);
    const l = lines(r, Math.max(LABEL_MAX, hi - lo - 8));
    // Above the arc from its middle out, then under it: the ticks an upper state drops to its buses
    // pass down through the arcs, and a label is moved off them.
    const fractions = [0.5, 0.3, 0.7, 0.15, 0.85, 0.05, 0.95, 0.4, 0.6, 0.2, 0.8, 0.1, 0.9];
    // Last, a word to a line: narrow enough to sit between the ticks.
    const narrow = lines(r, 1);
    const tries = [
      ...fractions.map((f) => labelBox(l, measure, lo + (hi - lo) * f, y - 2)),
      ...fractions.map((f) => {
        const box = labelBox(l, measure, lo + (hi - lo) * f, 0);
        return { ...box, y: y + 2 };
      }),
      ...fractions.map((f) => labelBox(narrow, measure, lo + (hi - lo) * f, y - 2)),
    ];
    const label = firstClear(tries, placed, lineList, `edge:${k}`) ?? firstFree(tries, placed);
    placed.push(label);
    edges.push({ key: k, row: r, kind: "loop", points, label, back: (col.get(r.to) as number) < (col.get(r.from) as number) });
  }

  // ---- links to and from the upper lane: on the line, else beside it
  for (const { r, k, points } of linkLines) {
    const [p0, p1] = points as [Point, Point];
    const l = lines(r, LABEL_MAX);
    // Along the line from its middle out, on it and then beside it, so a label leaves a crossing
    // of two links rather than sitting in it.
    const fractions = [0.5, 0.4, 0.6, 0.3, 0.7, 0.2, 0.8, 0.15, 0.85, 0.1, 0.9];
    const tries = [0, 0.5, -0.5, 1, -1].flatMap((side) =>
      fractions.map((f) => {
        const box = labelBox(l, measure, p0.x + (p1.x - p0.x) * f, 0);
        return { ...box, x: box.x + side * (box.w + 8), y: p0.y + (p1.y - p0.y) * f - box.h / 2 };
      }),
    );
    const label = firstClear(tries, placed, lineList, `edge:${k}`) ?? firstFree(tries, placed);
    placed.push(label);
    edges.push({ key: k, row: r, kind: "link", points, label, back: false });
  }

  // ---- buses: each label on its own row below the buses (`busLabelRow`), ending at its bus's right
  // end but left of the lower lane, whose ticks and connectors are the only lines crossing those rows
  const lowerLeft = Math.min(Number.POSITIVE_INFINITY, ...lower.map((id) => (boxes.get(id) as Box).x)) - 6;
  const buses: Bus[] = busLines.map(({ spec, i, y, ticks, connector, x1, x2, owner }) => {
    const l = [text.bundle(spec.rows)];
    const row = busLabelRow(i);
    const box = labelBox(l, measure, 0, row);
    const tries = [Math.min(x2, lowerLeft) - box.w, x1, Math.min(x1, lowerLeft - box.w)].map((lx) => ({ ...box, x: lx }));
    const label = firstClear(tries, placed, lineList, owner) ?? { ...box, x: clearRight };
    placed.push(label);
    return { kind: spec.kind, to: spec.to, rows: spec.rows, y, x1, x2, ticks, connector, label };
  });

  // ---- the start mark
  const first = spine[0];
  const firstBox = first === undefined ? undefined : boxes.get(first);
  const start: StartMark | undefined =
    first === undefined || firstBox === undefined
      ? undefined
      : {
          cx: MARGIN + START_R,
          cy: mid,
          r: START_R,
          to: first,
          points: [
            { x: MARGIN + 2 * START_R, y: mid },
            { x: firstBox.x, y: mid },
          ],
        };

  // ---- frame everything drawn, the margin all round
  const nodes: SpineNode[] = d.states.flatMap((s) => {
    const b = boxes.get(s.name);
    const z = sized.get(s.name);
    const ln = lane(s.name);
    if (b === undefined || z === undefined || ln === undefined) return [];
    const ending = s.name === success ? "success" : ln === "lower" ? "side" : undefined;
    return [{ id: s.name, lane: ln, ...(ending === undefined ? {} : { ending }), ...b, nameLines: z.nameLines, metaLines: z.metaLines }];
  });
  const all: Box[] = [
    ...nodes,
    ...edges.map((e) => e.label),
    ...buses.map((b) => b.label),
    ...edges.flatMap((e) => e.points.map((p) => ({ ...p, w: 0, h: 0 }))),
    ...buses.flatMap((b) => [
      { x: b.x1, y: b.y, w: b.x2 - b.x1, h: 0 },
      ...b.ticks.flatMap((t) => t.points.map((p) => ({ ...p, w: 0, h: 0 }))),
    ]),
    ...(start === undefined ? [] : [{ x: start.cx - start.r, y: start.cy - start.r, w: 2 * start.r, h: 2 * start.r }]),
  ];
  if (all.length === 0) return { width: 2 * MARGIN, height: 2 * MARGIN, nodes: [], start: undefined, edges: [], buses: [] };
  const minX = Math.min(...all.map((b) => b.x));
  const minY = Math.min(...all.map((b) => b.y));
  const dx = MARGIN - minX;
  const dy = MARGIN - minY;
  const sh = <T extends Point>(b: T): T => ({ ...b, x: b.x + dx, y: b.y + dy });
  return {
    width: Math.max(...all.map((b) => b.x + b.w)) - minX + 2 * MARGIN,
    height: Math.max(...all.map((b) => b.y + b.h)) - minY + 2 * MARGIN,
    nodes: nodes.map(sh),
    start: start === undefined ? undefined : { ...start, cx: start.cx + dx, cy: start.cy + dy, points: start.points.map(sh) },
    edges: edges.map((e) => ({ ...e, points: e.points.map(sh), label: sh(e.label) })),
    buses: buses.map((b) => ({
      ...b,
      y: b.y + dy,
      x1: b.x1 + dx,
      x2: b.x2 + dx,
      ticks: b.ticks.map((t) => ({ ...t, points: t.points.map(sh) })),
      connector: b.connector.map(sh),
      label: sh(b.label),
    })),
  };
}

function centre(b: Box): Point {
  return { x: b.x + b.w / 2, y: b.y + b.h / 2 };
}

// ---- fitting the picture to its pane ---------------------------------------------------------------

/** The least scale the picture is drawn at before the pane scrolls instead: labels stay legible. */
export const MIN_SCALE = 0.7;

/**
 * The scale a picture `width` wide is drawn at in a pane `pane` wide: the whole picture when it fits
 * at 1:1 or at any scale down to `MIN_SCALE`, never above 1:1; below that, `MIN_SCALE`, and the pane
 * scrolls (`scrolls`).
 */
export function fitScale(width: number, pane: number): { readonly scale: number; readonly scrolls: boolean } {
  if (width <= 0 || pane <= 0) return { scale: 1, scrolls: false };
  if (width <= pane) return { scale: 1, scrolls: false };
  const s = pane / width;
  return s >= MIN_SCALE ? { scale: s, scrolls: false } : { scale: MIN_SCALE, scrolls: true };
}
