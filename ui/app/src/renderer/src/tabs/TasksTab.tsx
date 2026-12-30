import { useCallback, useEffect, useMemo, useState } from "react";

import {
  applyWrite,
  decodePlanList,
  decodeQueuePrompt,
  decodeQueueView,
  decodeQueues,
  decodeStrategies,
  pickOf,
  planOps,
  queueOps,
  queueProgress,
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
import { useShowFinished } from "../finished";
import { ShowFinishedButton } from "../ShowFinished";
import { sprintLabel, SprintSize, TaskRow } from "../design/PlansView";
import { useNavigation } from "../navigation";
import {
  createdWords,
  defaultRepository,
  diffRows,
  EVERY,
  executeAsk,
  factsShort,
  movedMark,
  nudged,
  queueLabel,
  staleCounts,
  stepsBar,
  unrankedCount,
} from "../queue/queueView";
import { queueFinished, stepsShown, type FinishedHidden } from "../queue/finished";
import { rerankSpec } from "../queue/rerank";
import { WorkFloor } from "../floor/WorkFloor";
import { BoardPane, ViewSwitch, type WorkView } from "../queue/WorkViews";
import { PhaseBarView } from "../sessions/TaskRows";
import { useRecentRepo } from "../sessions/RecentRepo";
import { PlanWorkMark, WorkMark } from "../queue/WorkMark";
import { planShows, STATE_FILTERS, STATE_LABEL, taskShows, type StateFilter } from "../queue/workState";
import { useTerminals } from "../terminal/TerminalProvider";
import { RowNotices, sendWorkOf, targetKey, useExecute, type ExecTarget, type Execution } from "../queue/Execute";
import { planBlock, taskBlock } from "../queue/inFlight";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

type Loaded = { readonly kind: "loading" } | { readonly kind: "loaded"; readonly queues: Queues } | { readonly kind: "failed"; readonly message: string };

/** Where the Repository picker's last pick is kept, for this window only. */
const LAST_PICKED = "jkb.tasks.repository";

function lastPicked(): string | undefined {
  try {
    return window.sessionStorage.getItem(LAST_PICKED) ?? undefined;
  } catch {
    return undefined;
  }
}

function rememberPick(repo: string): void {
  try {
    window.sessionStorage.setItem(LAST_PICKED, repo);
  } catch {
    // A window that cannot keep it opens on the default again; nothing else depends on it.
  }
}

/**
 * The Queue tab: the work manager's one view, which is also the roadmap. A repository's queue (or
 * every repository's, interleaved) in order, each entry with its place, its pin, what moved, its
 * progress, Claude's reason and its facts, and Execute. A pending proposal is shown as a diff to
 * accept or reject; a stale queue says what changed and offers Re-rank. Every order is jkb's: this
 * draws `queue.show` and sends the operator's decisions as `queue.*` ops.
 */
export function TasksTab(): React.JSX.Element {
  const terminals = useTerminals();
  const nav = useNavigation();
  const [loaded, setLoaded] = useState<Loaded>({ kind: "loading" });
  // The operator's pick in this window; until there is one, the picker opens on `defaultRepository`.
  const [chosen, setChosen] = useState<string | undefined>(lastPicked);
  const recent = useRecentRepo();
  const [stateFilter, setStateFilter] = useState<StateFilter>("all");
  const [notice, setNotice] = useState<string | undefined>(undefined);
  const [busy, setBusy] = useState(false);
  // The write on its way, by the button that sent it: that button says it is waiting.
  const [sending, setSending] = useState<string | undefined>(undefined);
  // A read is on its way: the answer on screen stays, marked as being read again.
  const [reading, setReading] = useState(false);
  const [open, setOpen] = useState<string | undefined>(undefined);
  const [strategies, setStrategies] = useState<Strategies | undefined>(undefined);
  const [strategy, setStrategy] = useState<string | undefined>(undefined);
  // The view on screen, per window: Queue, Board or List. The repo picker is all three's.
  const [mode, setMode] = useState<WorkView>("queue");
  // Bumped by the refresh button, so the Board and List views read again too.
  const [refresh, setRefresh] = useState(0);
  // The saved "Show finished" choice, shared with every session's Work sub-tab and kept across launches.
  const [showFinished, setShowFinished] = useShowFinished();
  // How much finished work the Plans, Board or List answer on screen holds back (the button's count).
  const [heldBack, setHeldBack] = useState<FinishedHidden | undefined>(undefined);

  const load = useCallback(async () => {
    setReading(true);
    const [answer, listed] = await Promise.all([op(queueOps.all()).then(decodeQueues), op(planOps.strategies()).then(decodeStrategies)]).finally(() =>
      setReading(false),
    );
    setLoaded(answer.ok ? { kind: "loaded", queues: answer.value } : { kind: "failed", message: answer.error.message });
    if (listed.ok) {
      setStrategies(listed.value);
      setStrategy((s) => (pickOf(listed.value, s) === undefined ? undefined : s));
    }
  }, []);

  // Read on first show and each time the tab is shown again: the queue's staleness is derived on
  // every read, so a re-read is how work landed elsewhere shows up here.
  const shown = nav.active === "tasks";
  useEffect(() => {
    if (!shown) return;
    void load();
    setRefresh((n) => n + 1);
  }, [shown, load]);

  const queues = loaded.kind === "loaded" ? loaded.queues : undefined;
  const picked = useMemo(
    () =>
      defaultRepository({
        lastPicked: chosen,
        sessionRepo: recent,
        repos: (queues?.queues ?? []).filter((q) => q.repo !== null && q.entries.length > 0).map((q) => q.repo ?? ""),
      }),
    [chosen, recent, queues],
  );
  const pick = useCallback((repo: string) => {
    rememberPick(repo);
    setChosen(repo);
  }, []);
  const view: QueueView | undefined = useMemo(() => {
    if (queues === undefined) return undefined;
    return picked === EVERY ? queues.global : (queues.queues.find((q) => q.repo === picked) ?? queues.global);
  }, [queues, picked]);
  const held = mode === "queue" ? (view === undefined ? undefined : { tasks: queueFinished(view) }) : heldBack;
  // A new view's answer has its own count: the last view's is not shown meanwhile.
  useEffect(() => setHeldBack(undefined), [mode]);

  /**
   * Send one of the operator's decisions. Every write answers the queue as it reads after it, which
   * replaces the view on screen: nothing is read again unless the queue changed since it was read.
   * `key` names the button that sent it, which shows it is waiting until the answer.
   */
  const decide = useCallback(
    async (request: OpRequest, key: string) => {
      setBusy(true);
      setSending(key);
      setNotice(undefined);
      try {
        const answer = applyWrite(queues, decodeQueueView(await op(request)));
        if (answer.kind === "applied") setLoaded({ kind: "loaded", queues: answer.queues });
        else if (answer.kind === "refused") setNotice(answer.message);
        else {
          setNotice(EXPLAIN.queue.changed);
          await load();
        }
      } finally {
        setSending(undefined);
        setBusy(false);
      }
    },
    [load, queues],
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

  const ex = useExecute(strategy, setNotice);
  const anyBusy = busy || ex.busy;

  /** Execute on a plan or a step from the Plans view, in the repository picked. */
  const executeIn = useCallback(
    (target: { readonly design: string; readonly plan: string; readonly step?: string }) => {
      if (picked === EVERY) return;
      void ex.execute(
        target.step === undefined
          ? { kind: "plan", design: target.design, plan: target.plan, repo: picked }
          : { kind: "step", design: target.design, plan: target.plan, step: target.step, repo: picked },
      );
    },
    [picked, ex],
  );

  return (
    <div className="queue-tab">
      <header className="design-bar queue-bar">
        <h1>Tasks</h1>
        <ViewSwitch view={mode} onChange={setMode} />
        <label className="picker">
          <Explained text={EXPLAIN.queue.picker}>Repository</Explained>
          <select aria-label="Repository" value={picked} disabled={queues === undefined} onChange={(e) => pick(e.target.value)}>
            <option value={EVERY}>Every repository</option>
            {(queues?.queues ?? []).map((q) => (
              <option key={q.repo ?? EVERY} value={q.repo ?? EVERY}>
                {queueLabel(q)}
              </option>
            ))}
          </select>
        </label>
        {/* Straight after the Repository picker, the last control every view has: the button sits
            in the same place in all four views, before anything the Queue alone draws. */}
        {/* The floor shows finished work as counts, so it has nothing to hide or show. */}
        {mode !== "floor" && <ShowFinishedButton view={mode} shown={showFinished} held={held} onChange={setShowFinished} />}
        {mode === "queue" && (
          <Explained text={EXPLAIN.queue.what} className="muted">
            Claude proposes, you decide
          </Explained>
        )}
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
        {mode === "queue" && (
          <label className="picker">
            <Explained text={EXPLAIN.queue.stateFilter}>Show</Explained>
            <select aria-label="Show" value={stateFilter} onChange={(e) => setStateFilter(e.target.value as StateFilter)}>
              {STATE_FILTERS.map((f) => (
                <option key={f} value={f}>
                  {STATE_LABEL[f]}
                </option>
              ))}
            </select>
          </label>
        )}
        <span className="spacer" />
        {reading && queues !== undefined && (
          <span className="muted queue-reading" role="status">
            Reading…
          </span>
        )}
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
        {mode === "floor" ? (
          <WorkFloor ask={picked === EVERY ? {} : { repos: [picked] }} onOpen={(uid) => nav.openTimeline("task", uid)} emptyText="Nothing is open in a lane, and nothing landed in the last 24 hours." />
        ) : mode !== "queue" ? (
          <BoardPane
            view={mode}
            repo={picked === EVERY ? undefined : picked}
            refresh={refresh}
            execution={picked === EVERY ? undefined : { execute: executeIn, ex, repo: picked }}
            showFinished={showFinished}
            onShowFinished={setShowFinished}
            onHeldBack={setHeldBack}
          />
        ) : loaded.kind === "failed" ? (
          <p className="muted plan-hint">Cannot read the queue: {loaded.message}</p>
        ) : view === undefined ? (
          <p className="muted plan-hint">Reading the queue…</p>
        ) : (
          <QueueBody view={view} stateFilter={stateFilter} showFinished={showFinished} busy={anyBusy} sending={sending} open={open} setOpen={setOpen} decide={decide} rerank={rerank} ex={ex} />
        )}
      </div>
    </div>
  );
}

function QueueBody({
  view,
  stateFilter,
  showFinished,
  busy,
  sending,
  open,
  setOpen,
  decide,
  rerank,
  ex,
}: {
  readonly view: QueueView;
  readonly stateFilter: StateFilter;
  /** The saved "Show finished" choice: off draws no finished step or task in an opened plan. */
  readonly showFinished: boolean;
  readonly busy: boolean;
  readonly open: string | undefined;
  readonly setOpen: (uid: string | undefined) => void;
  readonly decide: (request: OpRequest, key: string) => Promise<void>;
  readonly sending: string | undefined;
  readonly rerank: () => Promise<void>;
  readonly ex: Execution;
}): React.JSX.Element {
  const scope = scopeOf(view);
  const rows = diffRows(view);
  const counts = staleCounts(view.stale_because);
  const unranked = unrankedCount(view);
  const shown = view.entries.filter((e) => (e.kind === "plan" ? planShows(e.plan_work, stateFilter) : taskShows(e.work, stateFilter)));
  return (
    <>
      {view.stale && counts.length > 0 && (
        <div className="queue-stale" role="status">
          <Explained text={EXPLAIN.queue.stale}>Out of date:</Explained>
          <span className="queue-stale-why">
            {counts.map((c, i) => (
              <details key={c.why} className="queue-stale-count">
                <summary>
                  <Explained text={EXPLAIN.queue.staleCount(c.why)} focusable={false}>
                    {c.words}
                  </Explained>
                  {i < counts.length - 1 ? "," : ""}
                </summary>
                <ul className="queue-stale-titles">
                  {c.titles.map((t, j) => (
                    <li key={j}>{t}</li>
                  ))}
                </ul>
              </details>
            ))}
            <span className="muted">since the last accepted order</span>
          </span>
          <button type="button" className="bar-button" disabled={busy} onClick={() => void rerank()} aria-description={EXPLAIN.queue.rerank}>
            Re-rank
          </button>
        </div>
      )}
      {unranked > 0 && (
        <p className="queue-unranked muted" role="note">
          <Explained text={EXPLAIN.queue.unranked}>{unranked === 1 ? "1 entry is" : `${unranked} entries are`} not ranked yet</Explained>: Re-rank asks Claude to order them and give each a reason.
        </p>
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
              onClick={() => void decide(queueOps.accept(scope, view.proposal?.seq ?? 0), "accept")}
              aria-description={EXPLAIN.queue.accept}
            >
              {sending === "accept" ? "Accepting…" : "Accept"}
            </button>
            <button
              type="button"
              className="bar-button"
              disabled={busy}
              onClick={() => void decide(queueOps.reject(scope, view.proposal?.seq ?? 0), "reject")}
              aria-description={EXPLAIN.queue.reject}
            >
              {sending === "reject" ? "Rejecting…" : "Reject"}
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
        <p className="muted plan-hint">Nothing to rank: no live milestones and no open Open work tasks.</p>
      ) : (
        <ol className="queue-rows" aria-label="Queue">
          {shown.length === 0 && <li className="muted plan-hint">Nothing here is {STATE_LABEL[stateFilter].toLowerCase()}.</li>}
          {shown.map((e) => (
            <QueueRow
              key={e.uid}
              view={view}
              entry={e}
              busy={busy}
              expanded={open === e.uid}
              onExpand={() => setOpen(open === e.uid ? undefined : e.uid)}
              decide={decide}
              sending={sending}
              ex={ex}
              showFinished={showFinished}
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
  sending,
  expanded,
  onExpand,
  decide,
  ex,
  showFinished,
}: {
  readonly view: QueueView;
  readonly entry: QueueEntry;
  readonly showFinished: boolean;
  readonly busy: boolean;
  readonly expanded: boolean;
  readonly onExpand: () => void;
  readonly decide: (request: OpRequest, key: string) => Promise<void>;
  readonly sending: string | undefined;
  readonly ex: Execution;
}): React.JSX.Element {
  const nav = useNavigation();
  const scope = scopeOf(view);
  const mark = movedMark(e);
  const bar = stepsBar(e);
  const up = nudged(view, e.uid, -1);
  const down = nudged(view, e.uid, 1);
  const target = execTarget(e);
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
        <Explained text={EXPLAIN.queue.kind(e.kind)}>{e.kind === "plan" ? "milestone" : e.kind}</Explained>
      </span>
      {e.here && e.design !== null ? (
        <button
          type="button"
          className="link queue-title"
          onClick={() => nav.openDesign(e.design ?? "", e.kind === "task" ? { task: e.uid } : undefined)}
          data-morph={e.kind === "task" ? e.uid : (e.design ?? undefined)}
        >
          {e.title}
        </button>
      ) : (
        <Explained text={EXPLAIN.queue.stub} className="queue-title">
          {e.title}
        </Explained>
      )}
      <span className="queue-progress">
        {bar !== undefined && <PhaseBarView bar={bar} />}
        {e.kind === "plan" && e.facts !== null && (
          <Explained text={EXPLAIN.queue.progress(e.facts.steps_total, e.facts.steps_done, e.facts.tasks_total, e.facts.tasks_done ?? 0)}>
            {queueProgress(e.facts)}
          </Explained>
        )}
        {e.facts === null && <span className="muted">{e.state}</span>}
        {e.kind === "task" ? <WorkMark work={e.work} now={Date.now()} /> : <PlanWorkMark work={e.plan_work} />}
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
          onClick={() => void decide(e.pinned ? queueOps.unpin(scope, e.uid, view.seq) : queueOps.pin(scope, e.uid, view.seq), `pin:${e.uid}`)}
          aria-description={e.pinned ? EXPLAIN.queue.unpin : EXPLAIN.queue.pin}
        >
          {sending === `pin:${e.uid}` ? "…" : e.pinned ? "Unpin" : "Pin"}
        </button>
        <button
          type="button"
          className="bar-button"
          disabled={busy || up === undefined}
          onClick={() => up !== undefined && void decide(queueOps.move(scope, e.uid, up, view.seq), `up:${e.uid}`)}
          aria-label="Move up"
          aria-description={EXPLAIN.queue.up}
        >
          {sending === `up:${e.uid}` ? "…" : "↑"}
        </button>
        <button
          type="button"
          className="bar-button"
          disabled={busy || down === undefined}
          onClick={() => down !== undefined && void decide(queueOps.move(scope, e.uid, down, view.seq), `down:${e.uid}`)}
          aria-label="Move down"
          aria-description={EXPLAIN.queue.down}
        >
          {sending === `down:${e.uid}` ? "…" : "↓"}
        </button>
        <button
          type="button"
          className="bar-button play-button"
          disabled={busy || target === undefined}
          onClick={() => target !== undefined && void ex.execute(target)}
          aria-description={
            target !== undefined
              ? EXPLAIN.execute.hover(EXPLAIN.queue.execute, e.kind === "plan" ? planBlock(e.plan_work) : taskBlock(e.work))
              : EXPLAIN.queue.executeRefused(e.here ? "no_design" : "elsewhere")
          }
        >
          ▶ Execute
        </button>
        <button
          type="button"
          className="bar-button"
          disabled={busy || target === undefined}
          onClick={() => target !== undefined && ex.openSend(targetKey(target), sendWorkOf(target, e.kind === "plan" ? "this milestone" : "this task"))}
          aria-description={EXPLAIN.sendTo.button}
        >
          Send to…
        </button>
      </span>
      <span className="queue-reason">
        {e.reason !== "" && <Explained text={EXPLAIN.queue.reason}>{e.reason}</Explained>}
        {e.facts !== null && (
          <span className="queue-facts muted">
            <Explained text={EXPLAIN.queue.facts(e.facts.unblocks, e.facts.must_fix, e.facts.open + e.facts.in_progress + e.facts.needs_review, createdWords(e.facts.created_at))}>
              {factsShort(e.facts, Date.now()) || "facts"}
            </Explained>
          </span>
        )}
        {view.global && <span className="queue-repo muted">{e.repo}</span>}
      </span>
      {target !== undefined && <RowNotices ex={ex} rowKey={targetKey(target)} what={e.kind === "plan" ? "this milestone" : "this task"} />}
      {expanded && e.design !== null && <PlanSteps design={e.design} plan={e.uid} show={showFinished} />}
    </li>
  );
}

/**
 * A milestone's sprints and their tasks, read from the same `design.plans` answer the Design tab's
 * Milestones view draws, each sprint with its size against the cap. With `show` off, a finished
 * sprint and a live sprint's finished tasks are left out (`stepsShown`).
 */
function PlanSteps({ design, plan, show }: { readonly design: string; readonly plan: string; readonly show: boolean }): React.JSX.Element {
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
  if (found === undefined) return <p className="muted plan-hint queue-steps">Reading its sprints…</p>;
  if (found === "missing") return <p className="muted plan-hint queue-steps">Its sprints cannot be read.</p>;
  if (found.steps.length === 0) return <p className="muted plan-hint queue-steps">No sprints yet.</p>;
  const steps = stepsShown(found.steps, show);
  const hidden = found.steps.length - steps.length;
  return (
    <ol className="plan-steps queue-steps" data-single={found.steps.length === 1 || undefined}>
      {steps.map(({ step, lines }) => (
        <li key={step.uid}>
          <div className="step-text">
            <Explained text={EXPLAIN.design.sprint} focusable={false}>
              {sprintLabel(step, found.steps.indexOf(step), found.steps.length)}
            </Explained>
            <SprintSize step={step} />
          </div>
          {lines.length === 0 ? (
            <p className="muted plan-hint">{step.tasks.length === 0 ? "No tasks yet." : "No task still in play."}</p>
          ) : (
            <ul className="plan-tasks">
              {lines.map(({ task: t, muted }) => (
                <TaskRow key={t.uid} task={t} muted={muted} selected={false} onSelect={(uid) => nav.openDesign(design, { task: uid })} />
              ))}
            </ul>
          )}
        </li>
      ))}
      {hidden > 0 && (
        <li className="muted plan-hint">
          <Explained text={EXPLAIN.finished.stepsHidden(hidden)}>{hidden === 1 ? "1 finished sprint hidden" : `${hidden} finished sprints hidden`}</Explained>
        </li>
      )}
    </ol>
  );
}

/** What a queue entry's Execute starts: its plan, or the task in its own checkout. */
function execTarget(e: QueueEntry): ExecTarget | undefined {
  const ask = executeAsk(e);
  if (ask === undefined) return undefined;
  return ask.kind === "plan"
    ? { kind: "plan", design: ask.design, plan: ask.plan, repo: ask.repo }
    : { kind: "task", design: ask.design, uid: ask.uid, repo: ask.repo };
}
