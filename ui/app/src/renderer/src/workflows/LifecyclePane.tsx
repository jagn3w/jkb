import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";

import {
  actorsLine,
  machineDrawing,
  moveWord,
  rowKey,
  sameSelection,
  STATED,
  stateWord,
  strategyLabel,
  takenByRow,
  whoOr,
  type Bundle,
  type GraphEdge,
  type GraphState,
  type MachineName,
  type MachineSelection,
  type VisitedEdge,
  type WorkflowGraph,
} from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { EXPLAIN_TEXT_CLASS } from "../hoverCard";
import {
  estimate,
  fitScale,
  machineGeometry,
  markerText,
  nodeMeta,
  spineGeometry,
  type Font,
  type Measure,
  type Point,
  type SpineGeometry,
  type SpineText,
} from "./machineGeometry";

/**
 * A smooth path through `points` (Catmull-Rom, as cubic Béziers): it passes through every point
 * the layout gave, the label's centre among them, so the label sits on its own edge.
 */
export function pathThrough(points: readonly Point[]): string {
  const [first] = points;
  if (first === undefined) return "";
  let d = `M${first.x},${first.y}`;
  for (let i = 0; i + 1 < points.length; i++) {
    const p0 = points[i - 1] ?? (points[i] as Point);
    const p1 = points[i] as Point;
    const p2 = points[i + 1] as Point;
    const p3 = points[i + 2] ?? p2;
    const c1 = { x: p1.x + (p2.x - p0.x) / 6, y: p1.y + (p2.y - p0.y) / 6 };
    const c2 = { x: p2.x - (p3.x - p1.x) / 6, y: p2.y - (p3.y - p1.y) / 6 };
    d += ` C${c1.x},${c1.y} ${c2.x},${c2.y} ${p2.x},${p2.y}`;
  }
  return d;
}

/** A polyline through `points` with its corners rounded by up to `r`: a loop's arc, a bus's tick. */
export function pathAlong(points: readonly Point[], r = 6): string {
  const [first] = points;
  if (first === undefined) return "";
  let d = `M${first.x},${first.y}`;
  for (let i = 1; i < points.length; i++) {
    const p = points[i] as Point;
    const prev = points[i - 1] as Point;
    const next = points[i + 1];
    if (next === undefined) {
      d += ` L${p.x},${p.y}`;
      continue;
    }
    const inLen = Math.hypot(p.x - prev.x, p.y - prev.y);
    const outLen = Math.hypot(next.x - p.x, next.y - p.y);
    const k = Math.min(r, inLen / 2, outLen / 2);
    if (k <= 0) {
      d += ` L${p.x},${p.y}`;
      continue;
    }
    const a = { x: p.x - ((p.x - prev.x) / inLen) * k, y: p.y - ((p.y - prev.y) / inLen) * k };
    const b = { x: p.x + ((next.x - p.x) / outLen) * k, y: p.y + ((next.y - p.y) / outLen) * k };
    d += ` L${a.x},${a.y} Q${p.x},${p.y} ${b.x},${b.y}`;
  }
  return d;
}

/** The CSS each measured style uses (`workflows.css`), with the font stack read from the page. */
const FONTS: Record<Font, (ui: string, mono: string) => string> = {
  name: (ui) => `600 12px ${ui}`,
  meta: (ui) => `11px ${ui}`,
  label: (ui) => `10px ${ui}`,
};

/**
 * Text measured in the page's own fonts, never narrower than the estimate: a font still loading
 * measures as its fallback, and a box too small for the text is the overlap this layout prevents.
 */
function pageMeasure(): Measure {
  const ctx = typeof document === "undefined" ? null : document.createElement("canvas").getContext("2d");
  if (ctx === null) return estimate;
  const css = getComputedStyle(document.documentElement);
  const ui = css.getPropertyValue("--font-ui").trim() || "sans-serif";
  const mono = css.getPropertyValue("--font-mono").trim() || "monospace";
  const seen = new Map<string, number>();
  return (text, font) => {
    const k = `${font}\u0000${text}`;
    let w = seen.get(k);
    if (w === undefined) {
      ctx.font = FONTS[font](ui, mono);
      w = Math.max(estimate(text, font), ctx.measureText(text).width);
      seen.set(k, w);
    }
    return w;
  };
}

/** The edges a task's history took, per machine: `timeline.task`'s `visited` and `visited_status`. */
export interface VisitedOverlay {
  readonly workflow: readonly VisitedEdge[];
  readonly lifecycle: readonly VisitedEdge[];
}

/** The moves of `visited` on machine `which`; none without an overlay. */
export function movesOn(visited: VisitedOverlay | undefined, which: MachineName): readonly VisitedEdge[] {
  return visited === undefined ? [] : which === "workflow" ? visited.workflow : visited.lifecycle;
}

/** Enter or Space on a focused part of the picture picks it, as a click does. */
function pressed(e: React.KeyboardEvent, pick: () => void): void {
  if (e.key === "Enter" || e.key === " ") {
    e.preventDefault();
    pick();
  }
}

/** A part's `data-part`, by which the pane finds its button again. */
const partKey = (sel: MachineSelection): string =>
  sel.kind === "state" ? `state:${sel.name}` : sel.kind === "edge" ? `edge:${sel.from}|${sel.event}` : `bundle:${sel.to}`;

/** An edge as its button is announced, in words: "design approved: awaiting design approval to implementing". */
export function edgeLabel(t: GraphEdge, which: MachineName = "workflow"): string {
  return `${moveWord(t.event)}: ${stateWord(which, t.from)} to ${t.to === null ? STATED : stateWord(which, t.to)}`;
}

/** A bundle's words: each event's, joined, as its label and its panel's title print it. */
export function bundleWords(rows: readonly GraphEdge[]): string {
  const events = [...new Set(rows.map((r) => r.event))].map(moveWord);
  const sources = new Set(rows.map((r) => r.from)).size;
  return `${events.join(" · ")}${sources >= 2 ? `, from any of ${sources} steps` : ""}`;
}

/** The texts a machine's picture prints: states and moves in words, who acts at each step. */
export function spineText(which: MachineName, label: (row: GraphEdge) => string): SpineText {
  return {
    name: (s: GraphState) => stateWord(which, s.name),
    meta: (s: GraphState) => (which === "workflow" ? actorsLine(s.actors ?? []) || undefined : undefined),
    label,
    bundle: bundleWords,
  };
}

/** A step whose actors this strategy changes from the default's: both lists known, and different. */
export function changedStep(s: Partial<Pick<GraphState, "actors" | "default_actors">>): boolean {
  const now = s.actors ?? [];
  const was = s.default_actors ?? [];
  // An unknown default (an older jkb, or none answered) marks nothing; nor does a step with no
  // main-path move under this strategy (off its path, such as an unreachable step), which says
  // nothing about who acts there.
  if (was.length === 0 || now.length === 0) return false;
  return now.length !== was.length || now.some((r) => !was.includes(r));
}

/** Where the side-moves switch is remembered, per window. */
const SIDE_MOVES_KEY = "jkb.app.workflows.sideMoves";

function rememberedSideMoves(): boolean {
  try {
    return window.localStorage.getItem(SIDE_MOVES_KEY) !== "off";
  } catch {
    return true;
  }
}

/** Explained text inside the picture: the hover card reads the hidden text node, as `Explained` does. */
function SvgHint({ text }: { readonly text: string }): React.JSX.Element {
  return (
    <text className={EXPLAIN_TEXT_CLASS} display="none">
      {text}
    </text>
  );
}

/** A label's lines, top to bottom, centred in its box. */
function Lines({ box, className }: { readonly box: { x: number; y: number; w: number; h: number; lines: readonly string[] }; readonly className: string }): React.JSX.Element {
  return (
    <text x={box.x + box.w / 2} y={box.y + 1} textAnchor="middle" className={className}>
      {box.lines.map((l, i) => (
        <tspan key={i} x={box.x + box.w / 2} dy={i === 0 ? 10 : 12}>
          {l}
        </tspan>
      ))}
    </text>
  );
}

/**
 * The Lifecycle pane (D53.7): the task's state machines drawn from the compiled `jkb-fsm` tables
 * (`workflow.graph`) — never redrawn by hand. Each machine is drawn along its main path, which jkb
 * names (`spine`): a start mark where a task enters, the spine's steps left to right, its success
 * ending last and every other ending under it (`spineGeometry`). Loops back are thin arcs above the
 * spine; one move from many steps (cancel, a landing jkb notices, reopen) is one faint bus under it
 * (`machineDrawing`'s bundles). Each step says who acts there under the strategy, marked where the
 * strategy changes it from the default. A side-moves switch hides everything but the start, the
 * spine and the endings. The picture is scaled to the pane's width, down to `MIN_SCALE`, so its
 * ending is never cut off. An older jkb that names no spine is drawn by the layered fallback
 * (`machineGeometry`).
 *
 * Every state, edge and bundle is a button: clicking one, or Enter or Space on it, selects it
 * (`onSelect`), and its host shows it in a `MachinePanel`; Escape clears it. `which` and the
 * selection are the host's, because a selection names its machine.
 *
 * `role` highlights the states where that role acts next — the selected agent's place in the
 * strategy. `visited`, from the Executions tab, draws one task's path over the same table: each
 * row it took is inked and counted, and each state it stood in is marked. A move whose row this
 * table does not hold (a row of another graph the task ran before its strategy changed) is listed
 * under it.
 */
export function LifecyclePane({
  graph,
  role,
  visited,
  which,
  onWhich,
  selected,
  onSelect,
}: {
  readonly graph: WorkflowGraph;
  readonly role: string | undefined;
  readonly visited?: VisitedOverlay;
  readonly which: MachineName;
  readonly onWhich: (which: MachineName) => void;
  readonly selected: MachineSelection | undefined;
  readonly onSelect: (sel: MachineSelection | undefined) => void;
}): React.JSX.Element {
  const machine = which === "workflow" ? graph.workflow : graph.lifecycle;
  const moves = useMemo(() => movesOn(visited, which), [visited, which]);
  const taken = useMemo(() => takenByRow(moves), [moves]);
  const stood = useMemo(() => new Set(moves.flatMap((v) => [v.from, v.to])), [moves]);
  const offTable = useMemo(
    () => moves.filter((v) => !machine.transitions.some((t) => t.from === v.from && t.event === v.event)),
    [moves, machine],
  );
  const [sideMoves, setSideMoves] = useState(rememberedSideMoves);
  const toggleSideMoves = (): void => {
    const next = !sideMoves;
    setSideMoves(next);
    try {
      window.localStorage.setItem(SIDE_MOVES_KEY, next ? "on" : "off");
    } catch {
      // Storage unavailable: the switch holds for this view only.
    }
  };
  const drawing = useMemo(() => machineDrawing(machine), [machine]);
  const measure = useMemo(pageMeasure, []);
  // A move's label is its words and, on a task's path, how often it was taken.
  const labelOf = useMemo(() => {
    return (t: GraphEdge): string => {
      const went = taken.get(rowKey(t.from, t.event));
      return went === undefined ? moveWord(t.event) : `${moveWord(t.event)} ×${went}`;
    };
  }, [taken]);
  const states = useMemo(() => new Map(machine.states.map((s) => [s.name, s])), [machine]);
  const spine = useMemo(() => drawing.spine.filter((id) => states.has(id)), [drawing, states]);
  const useSpine = spine.length >= 2;
  const spineGeo = useMemo(
    () => (useSpine ? spineGeometry(drawing, measure, spineText(which, labelOf), sideMoves) : undefined),
    [useSpine, drawing, measure, which, labelOf, sideMoves],
  );
  const fallbackGeo = useMemo(() => (useSpine ? undefined : machineGeometry(drawing, measure, labelOf)), [useSpine, drawing, measure, labelOf]);
  const width = spineGeo?.width ?? fallbackGeo?.width ?? 0;
  const height = spineGeo?.height ?? fallbackGeo?.height ?? 0;

  // The picture is fitted to the pane's width: measured, and again whenever the pane resizes.
  const box = useRef<HTMLDivElement>(null);
  const [paneWidth, setPaneWidth] = useState(0);
  useLayoutEffect(() => {
    const el = box.current;
    if (el === null) return undefined;
    const read = (): void => setPaneWidth(el.clientWidth);
    read();
    if (typeof ResizeObserver === "undefined") return undefined;
    const ro = new ResizeObserver(read);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  const fit = fitScale(width, paneWidth);

  // Closing the panel from inside it (its ×, or Escape there) removes what had focus: give focus
  // back to the part that was selected, so the keyboard carries on from the picture.
  const pane = useRef<HTMLElement>(null);
  const before = useRef<MachineSelection | undefined>(selected);
  useEffect(() => {
    const was = before.current;
    before.current = selected;
    if (was === undefined || selected !== undefined) return;
    const at = document.activeElement;
    if (at !== null && at !== document.body) return;
    const key = partKey(was);
    const part = [...(pane.current?.querySelectorAll<SVGGElement>("[data-part]") ?? [])].find((el) => el.getAttribute("data-part") === key);
    part?.focus();
  }, [selected]);

  const nodeProps = (id: string): { current: boolean; acts: boolean; part: MachineSelection } => {
    const s = states.get(id);
    return {
      current: which === "workflow" ? graph.phase === id : graph.status === id,
      acts: role !== undefined && (s?.next_role === role || (s?.actors ?? []).includes(role)),
      part: { kind: "state", machine: which, name: id },
    };
  };

  return (
    <section
      ref={pane}
      className="lifecycle-pane"
      aria-label="Lifecycle"
      onKeyDown={(e) => {
        if (e.key === "Escape" && selected !== undefined) onSelect(undefined);
      }}
    >
      <header className="pane-bar">
        <h2>Lifecycle</h2>
        <div className="segmented" role="radiogroup" aria-label="Machine">
          {(["workflow", "lifecycle"] as const).map((w) => (
            <button
              key={w}
              type="button"
              role="radio"
              aria-checked={which === w}
              className="bar-button"
              data-active={which === w ? "true" : undefined}
              onClick={() => onWhich(w)}
            >
              <Explained text={EXPLAIN.workflows.machine[w]} focusable={false}>
                {w === "workflow" ? "Steps" : "Task status"}
              </Explained>
            </button>
          ))}
        </div>
        {useSpine && (
          <label className="side-moves">
            <input type="checkbox" checked={sideMoves} onChange={toggleSideMoves} />
            <Explained text={EXPLAIN.workflows.sideMoves}>Side moves</Explained>
          </label>
        )}
        <span className="spacer" />
        <span className="muted lifecycle-note" data-describes="graph">
          {graph.path === null ? graph.describe : <Explained text={EXPLAIN.workflows.graphPath(graph.path)}>{graph.describe}</Explained>}
        </span>
        <span className="muted lifecycle-note">{strategyLabel(graph.strategy)}</span>
      </header>
      <div className="pane-body">
        <div className="machine-graph" ref={box} data-scrolls={fit.scrolls ? "true" : undefined}>
          <svg
            width={width * fit.scale}
            height={height * fit.scale}
            viewBox={`0 0 ${width} ${height}`}
            role="group"
            aria-label={`The ${which} state machine`}
            data-scale={fit.scale.toFixed(3)}
          >
            <defs>
              <marker id="machine-arrow" viewBox="0 0 8 8" refX="7" refY="4" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
                <path d="M0,0 L8,4 L0,8 z" className="graph-arrowhead" />
              </marker>
            </defs>
            {spineGeo !== undefined ? (
              <SpinePicture
                g={spineGeo}
                which={which}
                drawing={drawing}
                states={states}
                taken={taken}
                stood={stood}
                labelOf={labelOf}
                selected={selected}
                onSelect={onSelect}
                nodeProps={nodeProps}
              />
            ) : (
              fallbackGeo !== undefined && (
                <FallbackPicture
                  g={fallbackGeo}
                  which={which}
                  drawing={drawing}
                  states={states}
                  taken={taken}
                  stood={stood}
                  labelOf={labelOf}
                  selected={selected}
                  onSelect={onSelect}
                  nodeProps={nodeProps}
                />
              )
            )}
          </svg>
          {fit.scrolls && <div className="machine-graph-fade" aria-hidden="true" />}
        </div>
        {useSpine && (
          <ul className="machine-key" aria-label="Key">
            <li data-key="spine">
              <svg width="26" height="8" aria-hidden="true">
                <line x1="1" y1="4" x2="25" y2="4" className="key-spine" />
              </svg>
              <Explained text={EXPLAIN.workflows.key.spine}>main path</Explained>
            </li>
            <li data-key="loop">
              <svg width="26" height="8" aria-hidden="true">
                <line x1="1" y1="4" x2="25" y2="4" className="key-loop" />
              </svg>
              <Explained text={EXPLAIN.workflows.key.loop}>loop back</Explained>
            </li>
            <li data-key="side">
              <svg width="26" height="8" aria-hidden="true">
                <line x1="1" y1="4" x2="25" y2="4" className="key-side" />
              </svg>
              <Explained text={EXPLAIN.workflows.key.side}>side exit</Explained>
            </li>
            <li data-key="jkb">
              <svg width="26" height="8" aria-hidden="true">
                <line x1="1" y1="4" x2="25" y2="4" className="key-jkb" />
              </svg>
              <Explained text={EXPLAIN.workflows.key.jkb}>made by jkb on its own</Explained>
            </li>
            {which === "workflow" && (
              <li data-key="changed">
                <span className="key-changed" aria-hidden="true" />
                <Explained text={EXPLAIN.workflows.key.changed}>changed by this strategy</Explained>
              </li>
            )}
          </ul>
        )}
        {offTable.length > 0 && (
          <ul className="visited-off-table" aria-label="Moves this table has no row for">
            {offTable.map((v) => (
              <li key={`${rowKey(v.from, v.event)}\u0000${v.to}`}>
                {moveWord(v.event)}: {stateWord(which, v.from)} to {stateWord(which, v.to)} ×{v.count} <span className="muted">(a move of another graph)</span>
              </li>
            ))}
          </ul>
        )}
      </div>
    </section>
  );
}

/** What both pictures are given to draw with. */
interface PictureProps {
  readonly which: MachineName;
  readonly drawing: ReturnType<typeof machineDrawing>;
  readonly states: ReadonlyMap<string, GraphState>;
  readonly taken: ReadonlyMap<string, number>;
  readonly stood: ReadonlySet<string>;
  readonly labelOf: (t: GraphEdge) => string;
  readonly selected: MachineSelection | undefined;
  readonly onSelect: (sel: MachineSelection | undefined) => void;
  readonly nodeProps: (id: string) => { current: boolean; acts: boolean; part: MachineSelection };
}

/** How often a task took any of `rows`: a step folded into a bundle is inked on the bundle. */
function takenOf(taken: ReadonlyMap<string, number>, rows: readonly GraphEdge[]): number {
  return rows.reduce((sum, r) => sum + (taken.get(rowKey(r.from, r.event)) ?? 0), 0);
}

/** The words a step's hover says: where it sits, and who acts there now and under the default. */
function stepHint(which: MachineName, s: GraphState | undefined, ending: "success" | "side" | undefined, changed: boolean): string {
  if (s === undefined) return EXPLAIN.workflows.stepUnknown;
  const where = s.initial ? EXPLAIN.workflows.startsHere : ending === "success" ? EXPLAIN.workflows.endsHere : ending === "side" ? EXPLAIN.workflows.sideEnding : "";
  const who = which === "workflow" && s.actors.length > 0 ? EXPLAIN.workflows.actsHere(whoOr(s.actors)) : "";
  const was = changed ? EXPLAIN.workflows.changedFrom(whoOr(s.default_actors)) : "";
  return [where, who, was].filter((x) => x !== "").join(" ") || EXPLAIN.workflows.stepPlain;
}

function SpinePicture({ g, which, states, taken, stood, labelOf, selected, onSelect, nodeProps }: PictureProps & { readonly g: SpineGeometry }): React.JSX.Element {
  return (
    <>
      {/* A thin line is a hard target: a wide transparent stroke along each takes its clicks, in a
          layer under every line, so no line's stroke covers another's label. */}
      <g className="machine-edge-hits" aria-hidden="true">
        {g.edges.map((e) => (
          <path
            key={e.key}
            d={pathAlong(e.points)}
            className="machine-edge-hit"
            data-edge={e.key}
            onClick={() => onSelect({ kind: "edge", machine: which, from: e.row.from, event: e.row.event })}
          />
        ))}
      </g>
      {g.start !== undefined && (
        <g className="machine-start explained" data-start={g.start.to}>
          <path d={pathAlong(g.start.points)} className="graph-edge machine-start-arrow" markerEnd="url(#machine-arrow)" />
          <circle cx={g.start.cx} cy={g.start.cy} r={g.start.r} className="machine-start-dot" />
          <SvgHint text={which === "workflow" ? EXPLAIN.workflows.start : EXPLAIN.workflows.startStatus} />
        </g>
      )}
      {g.buses.map((b, i) => {
        const part: MachineSelection =
          b.kind === "bundle" ? { kind: "bundle", machine: which, to: b.to } : { kind: "edge", machine: which, from: (b.rows[0] as GraphEdge).from, event: (b.rows[0] as GraphEdge).event };
        const pick = (): void => onSelect(part);
        const went = takenOf(taken, b.rows);
        const all = b.rows.every((r) => r.reconciled);
        const words = b.kind === "bundle" ? bundleWords(b.rows) : edgeLabel(b.rows[0] as GraphEdge, which);
        return (
          <g
            key={`bus-${b.to}-${i}`}
            className={b.kind === "bundle" ? "machine-bus machine-bundle" : "machine-bus machine-edge"}
            data-bus={b.kind === "bundle" ? b.to : `${(b.rows[0] as GraphEdge).from}|${(b.rows[0] as GraphEdge).event}`}
            data-reconciled={all ? "true" : undefined}
            data-visited={went > 0 ? "true" : undefined}
            data-selected={sameSelection(selected, part) ? "true" : undefined}
            data-part={partKey(part)}
            role="button"
            tabIndex={0}
            aria-label={b.kind === "bundle" ? `${words}, into ${stateWord(which, b.to)}` : words}
            onClick={pick}
            onKeyDown={(k) => pressed(k, pick)}
          >
            <path d={`M${b.x1},${b.y} L${b.x2},${b.y}`} className="machine-bus-hit" />
            {b.ticks.map((t) => (
              <path key={t.from} d={pathAlong(t.points)} className="graph-edge machine-bus-line" />
            ))}
            <path d={`M${b.x1},${b.y} L${b.x2},${b.y}`} className="graph-edge machine-bus-line" />
            <path d={pathAlong(b.connector)} className="graph-edge machine-bus-line" markerEnd="url(#machine-arrow)" />
            <Lines box={b.label} className="graph-edge-label machine-bus-label" />
          </g>
        );
      })}
      {g.edges.map((e) => {
        const t = e.row;
        const went = taken.get(rowKey(t.from, t.event));
        const part: MachineSelection = { kind: "edge", machine: which, from: t.from, event: t.event };
        const pick = (): void => onSelect(part);
        return (
          <g
            key={e.key}
            className="machine-edge"
            data-kind={e.kind}
            data-reconciled={t.reconciled ? "true" : undefined}
            data-visited={went !== undefined ? "true" : undefined}
            data-back={e.back ? "true" : undefined}
            data-selected={sameSelection(selected, part) ? "true" : undefined}
            data-part={partKey(part)}
            role="button"
            tabIndex={0}
            aria-label={edgeLabel(t, which)}
            onClick={pick}
            onKeyDown={(k) => pressed(k, pick)}
          >
            <path d={pathAlong(e.points)} className="graph-edge" markerEnd="url(#machine-arrow)" />
            <Lines box={e.label} className="graph-edge-label" />
          </g>
        );
      })}
      {g.nodes.map((n) => {
        const s = states.get(n.id);
        const { current, acts, part } = nodeProps(n.id);
        const pick = (): void => onSelect(part);
        const changed = which === "workflow" && s !== undefined && changedStep(s);
        const lineY = n.y + 7;
        return (
          <g
            key={n.id}
            className="machine-state"
            data-state={n.id}
            data-lane={n.lane}
            data-ending={n.ending}
            data-settled={s?.settled ? "true" : undefined}
            data-initial={s?.initial ? "true" : undefined}
            data-acts={acts ? "true" : undefined}
            data-changed={changed ? "true" : undefined}
            data-current={current ? "true" : undefined}
            data-visited={stood.has(n.id) ? "true" : undefined}
            data-selected={sameSelection(selected, part) ? "true" : undefined}
            data-part={partKey(part)}
            role="button"
            tabIndex={0}
            aria-label={`step ${stateWord(which, n.id)}`}
            onClick={pick}
            onKeyDown={(k) => pressed(k, pick)}
          >
            <g className="explained">
              <rect x={n.x} y={n.y} width={n.w} height={n.h} rx={n.ending === undefined ? 10 : 4} />
              {n.ending !== undefined && <rect x={n.x + 3} y={n.y + 3} width={n.w - 6} height={n.h - 6} rx={2} className="machine-ending-inner" />}
              <text x={n.x + n.w / 2} y={lineY} textAnchor="middle" className="graph-node-name">
                {n.nameLines.map((l, i) => (
                  <tspan key={i} x={n.x + n.w / 2} dy={i === 0 ? 11 : 14}>
                    {l}
                  </tspan>
                ))}
              </text>
              {n.metaLines.length > 0 && (
                <text x={n.x + n.w / 2} y={lineY + n.nameLines.length * 14} textAnchor="middle" className="graph-node-meta">
                  {n.metaLines.map((l, i) => (
                    <tspan key={i} x={n.x + n.w / 2} dy={i === 0 ? 11 : 13}>
                      {l}
                    </tspan>
                  ))}
                </text>
              )}
              <SvgHint text={stepHint(which, s, n.ending, changed)} />
            </g>
            {changed && <circle cx={n.x + n.w - 7} cy={n.y + 7} r={3.5} className="machine-changed" />}
          </g>
        );
      })}
    </>
  );
}

/** The layered fallback, for a jkb that names no spine: as drawn before the spine layout. */
function FallbackPicture({
  g,
  which,
  drawing,
  states,
  taken,
  stood,
  labelOf,
  selected,
  onSelect,
  nodeProps,
}: PictureProps & { readonly g: ReturnType<typeof machineGeometry> }): React.JSX.Element {
  const bundleOf = new Map<string, Bundle>(drawing.bundles.map((b) => [b.to, b]));
  return (
    <>
      <g className="machine-edge-hits" aria-hidden="true">
        {g.edges.map((e) => (
          <path
            key={e.key}
            d={pathThrough(e.points)}
            className="machine-edge-hit"
            data-edge={e.key}
            onClick={() => onSelect({ kind: "edge", machine: which, from: e.row.from, event: e.row.event })}
          />
        ))}
      </g>
      {g.edges.map((e) => {
        const t = e.row;
        const went = taken.get(rowKey(t.from, t.event));
        const l = e.label;
        const part: MachineSelection = { kind: "edge", machine: which, from: t.from, event: t.event };
        const pick = (): void => onSelect(part);
        return (
          <g
            key={e.key}
            className="machine-edge"
            data-reconciled={t.reconciled ? "true" : undefined}
            data-visited={went !== undefined ? "true" : undefined}
            data-back={e.back ? "true" : undefined}
            data-selected={sameSelection(selected, part) ? "true" : undefined}
            data-part={partKey(part)}
            role="button"
            tabIndex={0}
            aria-label={edgeLabel(t, which)}
            onClick={pick}
            onKeyDown={(k) => pressed(k, pick)}
          >
            <path d={pathThrough(e.points)} className="graph-edge" markerEnd="url(#machine-arrow)" />
            <text x={l.x + l.w / 2} y={l.y + l.h / 2} textAnchor="middle" dominantBaseline="central" className="graph-edge-label">
              {labelOf(t)}
            </text>
          </g>
        );
      })}
      {g.nodes.map((n) => {
        const s = states.get(n.id);
        const meta = s === undefined ? undefined : nodeMeta(s);
        const { current, acts, part } = nodeProps(n.id);
        const pick = (): void => onSelect(part);
        return (
          <g
            key={n.id}
            className="machine-state"
            data-state={n.id}
            data-ending={s?.settled ? "side" : undefined}
            data-settled={s?.settled ? "true" : undefined}
            data-initial={s?.initial ? "true" : undefined}
            data-acts={acts ? "true" : undefined}
            data-current={current ? "true" : undefined}
            data-visited={stood.has(n.id) ? "true" : undefined}
            data-selected={sameSelection(selected, part) ? "true" : undefined}
            data-part={partKey(part)}
            role="button"
            tabIndex={0}
            aria-label={`step ${stateWord(which, n.id)}`}
            onClick={pick}
            onKeyDown={(k) => pressed(k, pick)}
          >
            <rect x={n.x} y={n.y} width={n.w} height={n.h} rx={n.h / 2} />
            <text x={n.x + n.w / 2} y={n.y + (meta !== undefined ? 19 : 28)} textAnchor="middle" className="graph-node-name">
              {stateWord(which, n.id)}
            </text>
            {meta !== undefined && (
              <text x={n.x + n.w / 2} y={n.y + 35} textAnchor="middle" className="graph-node-meta">
                {meta}
              </text>
            )}
          </g>
        );
      })}
      {g.markers.map((b) => {
        const m = bundleOf.get(b.to);
        if (m === undefined) return null;
        const rows = m.groups.flatMap((x) => x.rows);
        const went = takenOf(taken, rows);
        const part: MachineSelection = { kind: "bundle", machine: which, to: m.to };
        const pick = (): void => onSelect(part);
        return (
          <g
            key={`marker-${m.to}`}
            className="machine-marker machine-bundle"
            data-bus={m.to}
            data-visited={went > 0 ? "true" : undefined}
            data-selected={sameSelection(selected, part) ? "true" : undefined}
            data-part={partKey(part)}
            role="button"
            tabIndex={0}
            aria-label={`${bundleWords(rows)}, into ${stateWord(which, m.to)}`}
            onClick={pick}
            onKeyDown={(k) => pressed(k, pick)}
          >
            <rect x={b.x} y={b.y} width={b.w} height={b.h} rx={b.h / 2} />
            <text x={b.x + b.w / 2} y={b.y + b.h / 2} textAnchor="middle" dominantBaseline="central" className="machine-marker-label">
              {markerText(m)}
            </text>
          </g>
        );
      })}
    </>
  );
}

