import { useCallback, useEffect, useMemo, useState } from "react";

import {
  decodePlanList,
  decodeQueuePrompt,
  decodeQueueView,
  decodeQueues,
  decodeStrategies,
  pickOf,
  planOps,
  queueOps,
  scopeOf,
  strategyLabel,
  strategyName,
  strategyOption,
  type ExecPlan,
  type OpRequest,
  type QueueEntry,
  type QueueView,
  type Queues,
  type Strategies,
} from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { TaskRow } from "../design/PlansView";
import { pinThenPrompt, planTarget, playPlanSpec, playTaskSpec, taskTarget } from "../design/play";
import { useNavigation } from "../navigation";
import {
  createdWords,
  diffRows,
  executeAsk,
  factsShort,
  movedMark,
  nudged,
  queueLabel,
  staleWords,
  stepsBar,
} from "../queue/queueView";
import { rerankSpec } from "../queue/rerank";
import { BoardPane, ViewSwitch, type WorkView } from "../queue/WorkViews";
import { PhaseBarView } from "../sessions/TaskRows";
import { useTerminals } from "../terminal/TerminalProvider";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

type Loaded = { readonly kind: "loading" } | { readonly kind: "loaded"; readonly queues: Queues } | { readonly kind: "failed"; readonly message: string };

/** The global queue's key in the picker. */
const EVERY = "*";

/**
 * The Queue tab: the work manager's one view, which is also the roadmap. A repository's queue (or
 * every repository's, interleaved) in order, each entry with its place, its pin, what moved, its
 * progress, Claude's reason and its facts, and Execute. A pending proposal is shown as a diff to
 * accept or reject; a stale queue says what changed and offers Re-rank. Every order is jkb's: this
 * draws `queue.show` and sends the operator's decisions as `queue.*` ops.
 */
export function QueueTab(): React.JSX.Element {
  const terminals = useTerminals();
  const nav = useNavigation();
  const [loaded, setLoaded] = useState<Loaded>({ kind: "loading" });
  const [picked, setPicked] = useState<string>(EVERY);
  const [notice, setNotice] = useState<string | undefined>(undefined);
  const [busy, setBusy] = useState(false);
  const [open, setOpen] = useState<string | undefined>(undefined);
  const [strategies, setStrategies] = useState<Strategies | undefined>(undefined);
  const [strategy, setStrategy] = useState<string | undefined>(undefined);
  // The view on screen, per window: Queue, Board or List. The repo picker is all three's.
  const [mode, setMode] = useState<WorkView>("queue");
  // Bumped by the refresh button, so the Board and List views read again too.
  const [refresh, setRefresh] = useState(0);

  const load = useCallback(async () => {
    const [answer, listed] = await Promise.all([op(queueOps.all()).then(decodeQueues), op(planOps.strategies()).then(decodeStrategies)]);
    setLoaded(answer.ok ? { kind: "loaded", queues: answer.value } : { kind: "failed", message: answer.error.message });
    if (listed.ok) {
      setStrategies(listed.value);
      setStrategy((s) => (pickOf(listed.value, s) === undefined ? undefined : s));
    }
  }, []);

  // Read on first show and each time the tab is shown again: the queue's staleness is derived on
  // every read, so a re-read is how work landed elsewhere shows up here.
  const shown = nav.active === "queue";
  useEffect(() => {
    if (!shown) return;
    void load();
    setRefresh((n) => n + 1);
  }, [shown, load]);

  const queues = loaded.kind === "loaded" ? loaded.queues : undefined;
  const view: QueueView | undefined = useMemo(() => {
    if (queues === undefined) return undefined;
    return picked === EVERY ? queues.global : (queues.queues.find((q) => q.repo === picked) ?? queues.global);
  }, [queues, picked]);

  /** Send one of the operator's decisions; on `stale`, read again and say so. */
  const decide = useCallback(
    async (request: OpRequest) => {
      setBusy(true);
      setNotice(undefined);
      try {
        const answer = decodeQueueView(await op(request));
        if (!answer.ok) setNotice(answer.error.code === "stale" ? EXPLAIN.queue.changed : answer.error.message);
      } finally {
        await load();
        setBusy(false);
      }
    },
    [load],
  );

  const rerank = useCallback(async () => {
    if (view === undefined) return;
    const roots = terminals.roots;
    if (roots === undefined) {
      setNotice("The terminal is not ready yet.");
      return;
    }
    const prompt = decodeQueuePrompt(await op(queueOps.prompt(scopeOf(view))));
    if (!prompt.ok) {
      setNotice(prompt.error.message);
      return;
    }
    terminals.open(rerankSpec(prompt.value, view.global ? null : view.repo, roots, crypto.randomUUID()), "pane");
  }, [view, terminals]);

  /** Execute: today's *Play* — the plan's, or the task's in its own checkout. Pins only on a pick. */
  const execute = useCallback(
    async (entry: QueueEntry) => {
      const ask = executeAsk(entry);
      const roots = terminals.roots;
      if (ask === undefined) return;
      if (roots === undefined) {
        setNotice("The terminal is not ready yet.");
        return;
      }
      setBusy(true);
      setNotice(undefined);
      try {
        if (ask.kind === "plan") {
          const answer = await pinThenPrompt(op, planTarget(ask.design, ask.plan), strategy, planOps.play(ask.plan, strategy));
          if (!answer.ok) return setNotice(answer.error.message);
          terminals.open(playPlanSpec(answer.value, ask.design, ask.repo, roots, crypto.randomUUID()), "pane");
        } else {
          const answer = await pinThenPrompt(op, taskTarget(ask.design, ask.uid), strategy, planOps.playTask(ask.uid));
          if (!answer.ok) return setNotice(answer.error.message);
          terminals.open(playTaskSpec(answer.value, ask.design, ask.repo, roots, crypto.randomUUID()), "pane");
        }
      } finally {
        setBusy(false);
      }
    },
    [terminals, strategy],
  );

  return (
    <div className="queue-tab">
      <header className="design-bar queue-bar">
        <h1>Queue</h1>
        <ViewSwitch view={mode} onChange={setMode} />
        {mode === "queue" && (
          <Explained text={EXPLAIN.queue.what} className="muted">
            Claude proposes, you decide
          </Explained>
        )}
        <label className="picker">
          <Explained text={EXPLAIN.queue.picker}>Queue</Explained>
          <select aria-label="Queue" value={picked} disabled={queues === undefined} onChange={(e) => setPicked(e.target.value)}>
            <option value={EVERY}>Every repository</option>
            {(queues?.queues ?? []).map((q) => (
              <option key={q.repo ?? EVERY} value={q.repo ?? EVERY}>
                {queueLabel(q)}
              </option>
            ))}
          </select>
        </label>
        {mode === "queue" && (
        <label className="picker">
          <Explained text={EXPLAIN.design.strategyPicker}>Strategy</Explained>
          <select
            aria-label="Strategy"
            value={strategy ?? ""}
            disabled={strategies === undefined}
            onChange={(e) => setStrategy(e.target.value === "" ? undefined : e.target.value)}
          >
            <option value="">Each task's own{strategies === undefined ? "" : ` (default ${strategyLabel(strategies.default)})`}</option>
            {(strategies?.strategies ?? []).map((s) => (
              <option key={s.name} value={strategyName(s.name)}>
                {strategyOption(s, strategies?.default ?? "")}
              </option>
            ))}
          </select>
        </label>
        )}
        <span className="spacer" />
        {mode === "queue" && (
          <button type="button" className="bar-button" disabled={view === undefined || busy} onClick={() => void rerank()} aria-description={EXPLAIN.queue.rerank}>
            Re-rank
          </button>
        )}
        <button
          type="button"
          className="bar-button"
          onClick={() => {
            void load();
            setRefresh((n) => n + 1);
          }}
          aria-label={mode === "queue" ? "Refresh the queue" : "Refresh the board"}
          aria-description={mode === "queue" ? EXPLAIN.queue.refresh : EXPLAIN.board.refresh}
        >
          ↻
        </button>
      </header>
      <div className="queue-body">
        {notice !== undefined && (
          <p className="queue-notice" role="status">
            {notice}
          </p>
        )}
        {mode !== "queue" ? (
          <BoardPane view={mode} repo={picked === EVERY ? undefined : picked} refresh={refresh} />
        ) : loaded.kind === "failed" ? (
          <p className="muted plan-hint">Cannot read the queue: {loaded.message}</p>
        ) : view === undefined ? (
          <p className="muted plan-hint">Reading the queue…</p>
        ) : (
          <QueueBody view={view} busy={busy} open={open} setOpen={setOpen} decide={decide} rerank={rerank} execute={execute} />
        )}
      </div>
    </div>
  );
}

function QueueBody({
  view,
  busy,
  open,
  setOpen,
  decide,
  rerank,
  execute,
}: {
  readonly view: QueueView;
  readonly busy: boolean;
  readonly open: string | undefined;
  readonly setOpen: (uid: string | undefined) => void;
  readonly decide: (request: OpRequest) => Promise<void>;
  readonly rerank: () => Promise<void>;
  readonly execute: (entry: QueueEntry) => Promise<void>;
}): React.JSX.Element {
  const scope = scopeOf(view);
  const rows = diffRows(view);
  return (
    <>
      {view.stale && view.stale_because.length > 0 && (
        <div className="queue-stale" role="status">
          <Explained text={EXPLAIN.queue.stale}>Out of date</Explained>
          <span className="queue-stale-why">{staleWords(view.stale_because)}</span>
          <button type="button" className="bar-button" disabled={busy} onClick={() => void rerank()} aria-description={EXPLAIN.queue.rerank}>
            Re-rank
          </button>
        </div>
      )}
      {view.proposal !== null && (
        <section className="queue-proposal" aria-label="Proposed order">
          <header className="pane-bar">
            <h2>
              <Explained text={EXPLAIN.queue.proposal(view.proposal.by)}>Proposed order</Explained>
            </h2>
            <span className="spacer" />
            <button
              type="button"
              className="bar-button"
              disabled={busy}
              onClick={() => void decide(queueOps.accept(scope, view.proposal?.seq ?? 0))}
              aria-description={EXPLAIN.queue.accept}
            >
              Accept
            </button>
            <button
              type="button"
              className="bar-button"
              disabled={busy}
              onClick={() => void decide(queueOps.reject(scope, view.proposal?.seq ?? 0))}
              aria-description={EXPLAIN.queue.reject}
            >
              Reject
            </button>
          </header>
          <ol className="queue-diff">
            {rows.map((r) => (
              <li key={r.uid} data-change={r.change} data-pinned={r.pinned || undefined}>
                <span className="queue-pos">{r.to}</span>
                <span className="queue-moved" data-dir={r.change}>
                  <Explained text={EXPLAIN.queue.diffMove(r.change, r.by, r.now)}>{r.change === "same" ? "=" : `${r.change === "up" ? "↑" : "↓"}${r.by}`}</Explained>
                </span>
                <span className="queue-title">{r.title}</span>
                <span className="queue-reason muted">{r.reason}</span>
              </li>
            ))}
          </ol>
        </section>
      )}
      {view.entries.length === 0 ? (
        <p className="muted plan-hint">Nothing to rank: no live plans and no open Open work tasks.</p>
      ) : (
        <ol className="queue-rows" aria-label="Queue">
          {view.entries.map((e) => (
            <QueueRow
              key={e.uid}
              view={view}
              entry={e}
              busy={busy}
              expanded={open === e.uid}
              onExpand={() => setOpen(open === e.uid ? undefined : e.uid)}
              decide={decide}
              execute={execute}
            />
          ))}
        </ol>
      )}
    </>
  );
}

function QueueRow({
  view,
  entry: e,
  busy,
  expanded,
  onExpand,
  decide,
  execute,
}: {
  readonly view: QueueView;
  readonly entry: QueueEntry;
  readonly busy: boolean;
  readonly expanded: boolean;
  readonly onExpand: () => void;
  readonly decide: (request: OpRequest) => Promise<void>;
  readonly execute: (entry: QueueEntry) => Promise<void>;
}): React.JSX.Element {
  const nav = useNavigation();
  const scope = scopeOf(view);
  const mark = movedMark(e);
  const bar = stepsBar(e);
  const up = nudged(view, e.uid, -1);
  const down = nudged(view, e.uid, 1);
  const ask = executeAsk(e);
  return (
    <li className="queue-row" data-pinned={e.pinned || undefined} data-here={e.here}>
      <span className="queue-pos">
        <Explained text={EXPLAIN.queue.position}>{e.position + 1}</Explained>
      </span>
      <span className="queue-marks">
        {e.pinned && (
          <Explained text={EXPLAIN.queue.pinned} mark>
            <span className="queue-pin">pinned</span>
          </Explained>
        )}
        {mark !== undefined && (
          <Explained text={EXPLAIN.queue.moved(mark.dir, mark.by)}>
            <span className="queue-moved" data-dir={mark.dir}>
              {mark.text}
            </span>
          </Explained>
        )}
      </span>
      <span className="queue-kind">
        <Explained text={EXPLAIN.queue.kind(e.kind)}>{e.kind}</Explained>
      </span>
      {e.here && e.design !== null ? (
        <button type="button" className="link queue-title" onClick={() => nav.openDesign(e.design ?? "", e.kind === "task" ? { task: e.uid } : undefined)}>
          {e.title}
        </button>
      ) : (
        <Explained text={EXPLAIN.queue.stub} className="queue-title">
          {e.title}
        </Explained>
      )}
      <span className="queue-progress">
        {bar !== undefined && e.facts !== null && (
          <>
            <PhaseBarView bar={bar} />
            <Explained text={EXPLAIN.queue.progress(e.facts.steps_done, e.facts.steps_total)}>
              {e.facts.steps_done}/{e.facts.steps_total}
            </Explained>
          </>
        )}
        {e.facts === null && <span className="muted">{e.state}</span>}
      </span>
      <span className="queue-actions">
        {e.kind === "plan" && e.here && (
          <button type="button" className="bar-button" aria-expanded={expanded} onClick={onExpand} aria-description={EXPLAIN.queue.expand}>
            {expanded ? "▾" : "▸"}
          </button>
        )}
        <button
          type="button"
          className="bar-button"
          disabled={busy}
          onClick={() => void decide(e.pinned ? queueOps.unpin(scope, e.uid, view.seq) : queueOps.pin(scope, e.uid, view.seq))}
          aria-description={e.pinned ? EXPLAIN.queue.unpin : EXPLAIN.queue.pin}
        >
          {e.pinned ? "Unpin" : "Pin"}
        </button>
        <button
          type="button"
          className="bar-button"
          disabled={busy || up === undefined}
          onClick={() => up !== undefined && void decide(queueOps.move(scope, e.uid, up, view.seq))}
          aria-label="Move up"
          aria-description={EXPLAIN.queue.up}
        >
          ↑
        </button>
        <button
          type="button"
          className="bar-button"
          disabled={busy || down === undefined}
          onClick={() => down !== undefined && void decide(queueOps.move(scope, e.uid, down, view.seq))}
          aria-label="Move down"
          aria-description={EXPLAIN.queue.down}
        >
          ↓
        </button>
        <button type="button" className="bar-button play-button" disabled={busy || ask === undefined} onClick={() => void execute(e)} aria-description={EXPLAIN.queue.execute}>
          ▶ Execute
        </button>
      </span>
      <span className="queue-reason">
        {e.reason === "" ? (
          <span className="muted">No reason yet: Re-rank asks Claude for one.</span>
        ) : (
          <Explained text={EXPLAIN.queue.reason}>{e.reason}</Explained>
        )}
        {e.facts !== null && (
          <span className="queue-facts muted">
            <Explained text={EXPLAIN.queue.facts(e.facts.unblocks, e.facts.must_fix, e.facts.open + e.facts.in_progress + e.facts.needs_review, createdWords(e.facts.created_at))}>
              {factsShort(e.facts, Date.now()) || "facts"}
            </Explained>
          </span>
        )}
        {view.global && <span className="queue-repo muted">{e.repo}</span>}
      </span>
      {expanded && e.design !== null && <PlanSteps design={e.design} plan={e.uid} />}
    </li>
  );
}

/** A plan's steps and their tasks, read from the same `design.plans` answer the Plans tab draws. */
function PlanSteps({ design, plan }: { readonly design: string; readonly plan: string }): React.JSX.Element {
  const nav = useNavigation();
  const [found, setFound] = useState<ExecPlan | "missing" | undefined>(undefined);
  useEffect(() => {
    let live = true;
    void op(planOps.plans(design))
      .then(decodePlanList)
      .then((r) => {
        if (live) setFound(r.ok ? (r.value.plans.find((p) => p.uid === plan) ?? "missing") : "missing");
      });
    return () => {
      live = false;
    };
  }, [design, plan]);
  if (found === undefined) return <p className="muted plan-hint queue-steps">Reading its steps…</p>;
  if (found === "missing") return <p className="muted plan-hint queue-steps">Its steps cannot be read.</p>;
  if (found.steps.length === 0) return <p className="muted plan-hint queue-steps">No steps yet.</p>;
  return (
    <ol className="plan-steps queue-steps">
      {found.steps.map((step) => (
        <li key={step.uid}>
          <div className="step-text">{step.text}</div>
          {step.tasks.length === 0 ? (
            <p className="muted plan-hint">No tasks yet.</p>
          ) : (
            <ul className="plan-tasks">
              {step.tasks.map((t) => (
                <TaskRow key={t.uid} task={t} selected={false} onSelect={(uid) => nav.openDesign(design, { task: uid })} />
              ))}
            </ul>
          )}
        </li>
      ))}
    </ol>
  );
}
