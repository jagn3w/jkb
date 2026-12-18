import { useEffect, useMemo, useRef, useState } from "react";

import {
  bundleSources,
  conditionWords,
  eventsFiredBy,
  machineDrawing,
  moverWords,
  moveWord,
  moveSide,
  rowKey,
  STATED,
  stateDoing,
  stateRows,
  stateWord,
  whoOr,
  type AgentTemplate,
  type GraphEdge,
  type MachineDrawing,
  type MachineName,
  type MachineSelection,
  type MachineTable,
  type MoveSide,
  type WorkflowGraph,
} from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN, explainFact } from "../explain";
import { bundleWords, changedStep, edgeLabel } from "./LifecyclePane";

/** How often a task took each row (`takenByRow`), on the Executions tab; absent elsewhere. */
type Taken = ReadonlyMap<string, number> | undefined;

/** ` · taken ×N` for a row a task took, or nothing. */
function takenText(taken: Taken, t: GraphEdge): string {
  const n = taken?.get(rowKey(t.from, t.event));
  return n === undefined ? "" : ` · taken ×${n}`;
}

/** A labelled value in the panel's facts list; its label explains itself (`explainFact`). */
function Fact({ name, children }: { readonly name: string; readonly children: React.ReactNode }): React.JSX.Element {
  const explained = explainFact(name);
  return (
    <>
      <dt>{explained === undefined ? name : <Explained text={explained}>{name}</Explained>}</dt>
      <dd>{children}</dd>
    </>
  );
}

/** Where the fold's open state is remembered, per window. */
const FOLD_KEY = "jkb.app.workflows.panelFold";

function rememberedFold(): boolean {
  try {
    return window.localStorage.getItem(FOLD_KEY) === "open";
  } catch {
    return false;
  }
}

/**
 * jkb's own terms, for agents and the command line: closed by default, its open state remembered
 * for the window, so the panel speaks plainly first and the ids are one click away.
 */
function Fold({ children }: { readonly children: React.ReactNode }): React.JSX.Element {
  const [open, setOpen] = useState(rememberedFold);
  return (
    <details
      className="machine-fold"
      open={open}
      onToggle={(e) => {
        const now = (e.currentTarget as HTMLDetailsElement).open;
        setOpen(now);
        try {
          window.localStorage.setItem(FOLD_KEY, now ? "open" : "closed");
        } catch {
          // Storage unavailable: the fold keeps its state for this view only.
        }
      }}
    >
      <summary>
        <Explained text={EXPLAIN.workflows.fold} focusable={false}>
          For agents and the command line
        </Explained>
      </summary>
      {children}
    </details>
  );
}

/** A row as jkb writes it: `implement --submit_work--> review`. */
const rawRow = (t: GraphEdge): string => `${t.from} --${t.event}--> ${t.to ?? STATED}`;

/** The raw rows, as the fold lists them: each with who fires it, its guard, and the count taken. */
function RawRows({ rows, taken }: { readonly rows: readonly GraphEdge[]; readonly taken: Taken }): React.JSX.Element {
  return (
    <ul className="machine-raw">
      {rows.map((t) => (
        <li key={rowKey(t.from, t.event)} className="machine-row" data-reconciled={t.reconciled ? "true" : undefined}>
          <code>{rawRow(t)}</code>
          <span className="muted">
            {" "}
            · {t.fired_by}
            {t.guarded ? " · guarded" : ""}
            {takenText(taken, t)}
          </span>
          {t.to === null && <div className="muted machine-row-note">the operator names the destination</div>}
        </li>
      ))}
    </ul>
  );
}

/** One move in a step's lists: its words, who makes it, and what must hold first. */
function Move({
  t,
  machine,
  drawing,
  arriving,
  taken,
  onSelect,
}: {
  readonly t: GraphEdge;
  readonly machine: MachineName;
  readonly drawing: MachineDrawing;
  readonly arriving: boolean;
  readonly taken: Taken;
  readonly onSelect: (sel: MachineSelection) => void;
}): React.JSX.Element {
  const other = arriving ? t.from : t.to;
  const words = `${moveWord(t.event)} ${arriving ? "from" : "to"} ${other === null ? "a step you name" : stateWord(machine, other)}`;
  // A move drawn as an arrow selects its arrow; one folded into a bundle, its bundle.
  const bundled = t.to !== null && drawing.bundles.some((b) => b.to === t.to && b.groups.some((g) => g.rows.includes(t)));
  const sel: MachineSelection | undefined = drawing.edges.includes(t)
    ? { kind: "edge", machine, from: t.from, event: t.event }
    : bundled
      ? { kind: "bundle", machine, to: t.to as string }
      : undefined;
  const condition = conditionWords(t);
  return (
    <li className="machine-move" data-reconciled={t.reconciled ? "true" : undefined} data-taken={taken?.has(rowKey(t.from, t.event)) ? "true" : undefined}>
      {sel === undefined ? (
        <span>{words}</span>
      ) : (
        <button type="button" className="link" onClick={() => onSelect(sel)}>
          {words}
        </button>
      )}
      <span className="muted"> · by {moverWords(t)}{takenText(taken, t)}</span>
      {condition !== undefined && <div className="muted machine-row-note">only when {condition}</div>}
    </li>
  );
}

/** Each list's heading. */
const SIDE_TITLES: Readonly<Record<MoveSide, string>> = { main: "On the main path", back: "Back", out: "Out" };

/** One of a step's lists of moves: on the main path, back, or out. */
function Moves({
  side,
  rows,
  machine,
  drawing,
  arriving,
  taken,
  onSelect,
}: {
  readonly side: MoveSide;
  readonly rows: readonly GraphEdge[];
  readonly machine: MachineName;
  readonly drawing: MachineDrawing;
  readonly arriving: boolean;
  readonly taken: Taken;
  readonly onSelect: (sel: MachineSelection) => void;
}): React.JSX.Element | null {
  if (rows.length === 0) return null;
  const title = SIDE_TITLES[side];
  return (
    <section className="machine-rows" aria-label={title}>
      <h4>
        <Explained text={EXPLAIN.workflows.moves[side]}>{title}</Explained>
      </h4>
      <ul>
        {rows.map((t) => (
          <Move key={rowKey(t.from, t.event)} t={t} machine={machine} drawing={drawing} arriving={arriving} taken={taken} onSelect={onSelect} />
        ))}
      </ul>
    </section>
  );
}

/** A step's moves one way (`leaving` or arriving), grouped as the picture draws them. */
function MoveLists({
  heading,
  rows,
  table,
  machine,
  drawing,
  arriving,
  taken,
  onSelect,
}: {
  readonly heading: string;
  readonly rows: readonly GraphEdge[];
  readonly table: MachineTable;
  readonly machine: MachineName;
  readonly drawing: MachineDrawing;
  readonly arriving: boolean;
  readonly taken: Taken;
  readonly onSelect: (sel: MachineSelection) => void;
}): React.JSX.Element {
  const by = (side: MoveSide): GraphEdge[] => rows.filter((t) => moveSide(table, t) === side);
  const lists = (
    <>
      <Moves side="main" rows={by("main")} machine={machine} drawing={drawing} arriving={arriving} taken={taken} onSelect={onSelect} />
      <Moves side="back" rows={by("back")} machine={machine} drawing={drawing} arriving={arriving} taken={taken} onSelect={onSelect} />
      <Moves side="out" rows={by("out")} machine={machine} drawing={drawing} arriving={arriving} taken={taken} onSelect={onSelect} />
    </>
  );
  return (
    <section className="machine-moves" aria-label={heading}>
      <h3>{heading}</h3>
      {rows.length === 0 ? <p className="muted plan-hint">{arriving ? "Nothing leads here." : "Nothing: the task stops here."}</p> : lists}
    </section>
  );
}

/**
 * The Lifecycle pane's side panel, in plain words: the step, move or bundle selected in the picture,
 * each answering a newcomer's question first. A step says where it sits (where a task starts, the
 * success ending, a side ending), who acts there under the strategy (and who would under the
 * default, where the strategy changes it), what they do, where it goes next (on the main path, back,
 * out) and how it gets here, that a task can always be moved to any step by hand, and the agent
 * templates acting as its role. A move says from where to where, who makes it (a person, a role, or
 * jkb on its own when the fact it waits for is recorded) and what must hold first. A bundle lists its
 * moves and the steps they leave from. jkb's own terms — the rows, event ids, who fires them, the
 * guards, the op classes a role may run, the command — are in one fold at the bottom, closed by
 * default. Read-only.
 */
export function MachinePanel({
  graph,
  selection,
  taken,
  agents,
  onSelect,
  onOpenAgent,
}: {
  readonly graph: WorkflowGraph;
  readonly selection: MachineSelection;
  readonly taken?: ReadonlyMap<string, number>;
  /** The agent set's templates, to link a step's actor to; omitted where there is no agent panel. */
  readonly agents?: readonly AgentTemplate[];
  readonly onSelect: (sel: MachineSelection | undefined) => void;
  readonly onOpenAgent?: (name: string) => void;
}): React.JSX.Element {
  const machine = selection.machine;
  const table = machine === "workflow" ? graph.workflow : graph.lifecycle;
  const drawing = useMemo(() => machineDrawing(table), [table]);
  const select = (sel: MachineSelection): void => onSelect(sel);
  const panel = useRef<HTMLElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  // A link followed inside the panel replaces the body it sat in, and focus would fall to the page,
  // where Escape reaches nobody: take it to the heading instead. A pick made in the picture keeps
  // its focus there.
  const key = JSON.stringify(selection);
  useEffect(() => {
    const at = document.activeElement;
    if (at === null || at === document.body || panel.current?.contains(at) === true) heading.current?.focus();
  }, [key]);
  const word = (state: string): string => stateWord(machine, state);
  const stateLink = (state: string): React.JSX.Element => (
    <button type="button" className="link" onClick={() => select({ kind: "state", machine, name: state })}>
      {word(state)}
    </button>
  );

  let title: string;
  let id: string | undefined;
  let body: React.JSX.Element;
  if (selection.kind === "state") {
    const s = table.states.find((x) => x.name === selection.name);
    const rows = stateRows(drawing, selection.name);
    const current = machine === "workflow" ? graph.phase === selection.name : graph.status === selection.name;
    const spine = table.spine ?? [];
    const where = s?.initial
      ? EXPLAIN.workflows.startsHere
      : spine.at(-1) === selection.name
        ? EXPLAIN.workflows.endsHere
        : s?.settled
          ? EXPLAIN.workflows.sideEnding
          : undefined;
    const actors = s?.actors ?? [];
    const who = actors.length > 0 ? whoOr(actors) : s?.next_role != null && !s.settled ? whoOr([s.next_role]) : undefined;
    const changed = s !== undefined && machine === "workflow" && changedStep(s);
    const role = s?.next_role ?? null;
    const templates = role === null ? [] : (agents ?? []).filter((a) => a.role === role && !a.fragment);
    const ops = role === null ? undefined : graph.role_ops[role];
    const fires = role === null ? [] : eventsFiredBy(table, role);
    const stays = rows.listed.filter((t) => t.to !== null);
    const override = rows.listed.some((t) => t.to === null);
    title = word(selection.name);
    id = selection.name;
    body = (
      <>
        {where !== undefined && <p className="machine-where">{where}</p>}
        <dl className="machine-facts">
          {who !== undefined && <Fact name="who acts here">{who}</Fact>}
          {changed && <Fact name="under the default">{whoOr(s.default_actors)}</Fact>}
          <Fact name="what they do">{stateDoing(machine, selection.name)}</Fact>
          {graph.task !== null && current && (
            <Fact name={machine === "workflow" ? "step of" : "status of"}>
              <code>{graph.task}</code>
            </Fact>
          )}
          {agents !== undefined && role !== null && !s?.settled && machine === "workflow" && (
            <Fact name="agent template">
              {templates.length === 0
                ? `no agent template acts as ${whoOr([role])}`
                : templates.map((a) => (
                    <button key={a.name} type="button" className="link" onClick={() => onOpenAgent?.(a.name)}>
                      {a.name}
                    </button>
                  ))}
            </Fact>
          )}
        </dl>
        <MoveLists heading="Where it goes next" rows={rows.leaves} table={table} machine={machine} drawing={drawing} arriving={false} taken={taken} onSelect={select} />
        <MoveLists heading="How it gets here" rows={rows.arrives} table={table} machine={machine} drawing={drawing} arriving taken={taken} onSelect={select} />
        {stays.length > 0 && (
          <p className="muted machine-row-note">
            {EXPLAIN.workflows.stays(stays.map((t) => moveWord(t.event)))}
            {stays.some((t) => taken?.has(rowKey(t.from, t.event))) ? ` Taken ×${stays.reduce((n, t) => n + (taken?.get(rowKey(t.from, t.event)) ?? 0), 0)}.` : ""}
          </p>
        )}
        {override && (
          <p className="muted machine-row-note" data-override="true">
            {EXPLAIN.workflows.byHand}
            {rows.listed.some((t) => t.to === null && taken?.has(rowKey(t.from, t.event)))
              ? ` Moved by hand ×${rows.listed.filter((t) => t.to === null).reduce((n, t) => n + (taken?.get(rowKey(t.from, t.event)) ?? 0), 0)}.`
              : ""}
          </p>
        )}
        <Fold>
          <dl className="machine-facts">
            <Fact name="state">
              <code>{selection.name}</code>
            </Fact>
            {s?.next_step != null && (
              <Fact name="next step">
                <code>{s.next_step}</code>
              </Fact>
            )}
            {role !== null && machine === "workflow" && (
              <>
                <Fact name="role">
                  <code>{role}</code>
                </Fact>
                <Fact name="may run">{ops === undefined ? "not answered by this jkb" : ops.length === 0 ? "no op classes" : ops.join(", ")}</Fact>
                <Fact name="may fire">{fires.length === 0 ? "no events under this strategy" : fires.join(", ")}</Fact>
              </>
            )}
          </dl>
          <RawRows rows={[...rows.leaves, ...rows.listed]} taken={taken} />
        </Fold>
      </>
    );
  } else if (selection.kind === "edge") {
    const t = drawing.edges.find((x) => x.from === selection.from && x.event === selection.event);
    title = t === undefined ? moveWord(selection.event) : edgeLabel(t, machine);
    id = selection.event;
    const condition = t === undefined ? undefined : conditionWords(t);
    body =
      t === undefined ? (
        <p className="muted plan-hint">This move is not in the machine.</p>
      ) : (
        <>
          <dl className="machine-facts">
            <Fact name="from">{stateLink(t.from)}</Fact>
            <Fact name="to">{t.to === null ? "a step you name" : stateLink(t.to)}</Fact>
            <Fact name="who makes it">{moverWords(t)}</Fact>
            <Fact name="only when">{condition ?? "nothing else needs to hold"}</Fact>
            <Fact name="also">{t.planned ? "jkb does the work that goes with it, as part of the same move" : "nothing beyond the move"}</Fact>
            {taken !== undefined && <Fact name="taken">{`×${taken.get(rowKey(t.from, t.event)) ?? 0}`}</Fact>}
          </dl>
          <Fold>
            <dl className="machine-facts">
              <Fact name="event">
                <code>{t.event}</code>
              </Fact>
              <Fact name="fired by">{t.fired_by}</Fact>
              <Fact name="guard">{t.guard ?? (t.guarded ? "guarded" : "none")}</Fact>
              {t.command !== null && (
                <Fact name="command">
                  <code>{t.command}</code>
                </Fact>
              )}
            </dl>
            <RawRows rows={[t]} taken={taken} />
          </Fold>
        </>
      );
  } else {
    const target = selection.to;
    const b = drawing.bundles.find((x) => x.to === target);
    const rows = b === undefined ? [] : b.groups.flatMap((g) => g.rows);
    title = b === undefined ? `Into ${word(target)}` : `${bundleWords(rows)}, into ${word(target)}`;
    body =
      b === undefined ? (
        <p className="muted plan-hint">These moves are not in the machine.</p>
      ) : (
        <>
          <p className="machine-where">{EXPLAIN.workflows.bundle(bundleSources(b).length)}</p>
          <dl className="machine-facts">
            <Fact name="to">{stateLink(target)}</Fact>
          </dl>
          {b.groups.map((g) => {
            const first = g.rows[0] as GraphEdge;
            const condition = conditionWords(first);
            return (
              <section key={g.event} className="machine-rows" aria-label={moveWord(g.event)}>
                <h4>{moveWord(g.event)}</h4>
                <p className="muted machine-row-note">
                  by {moverWords(first)}
                  {condition === undefined ? "" : `, only when ${condition}`}
                </p>
                <ul>
                  {g.rows.map((r) => (
                    <li key={rowKey(r.from, r.event)} className="machine-move" data-taken={taken?.has(rowKey(r.from, r.event)) ? "true" : undefined}>
                      from {stateLink(r.from)}
                      <span className="muted">{takenText(taken, r)}</span>
                    </li>
                  ))}
                </ul>
              </section>
            );
          })}
          <Fold>
            <RawRows rows={rows} taken={taken} />
          </Fold>
        </>
      );
  }

  return (
    <section
      ref={panel}
      className="machine-panel"
      aria-label={title}
      onKeyDown={(e) => {
        if (e.key === "Escape") onSelect(undefined);
      }}
    >
      <header className="pane-bar">
        <h2 ref={heading} tabIndex={-1}>
          {title}
        </h2>
        {id !== undefined && <code className="machine-id muted">{id}</code>}
        <span className="spacer" />
        <button type="button" className="bar-button" onClick={() => onSelect(undefined)} aria-label="Close">
          ×
        </button>
      </header>
      <div className="pane-body">{body}</div>
    </section>
  );
}
