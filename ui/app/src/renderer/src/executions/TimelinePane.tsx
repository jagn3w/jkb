import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import {
  ALL_CHIPS,
  CHIP_LABEL,
  cutAtWord,
  mergeMarks,
  HISTORY_VIEWS,
  JOURNAL_CHIPS,
  binPlan,
  binUnitFor,
  byTask,
  decodePlanTimeline,
  decodeSessionTimeline,
  decodeTaskTimeline,
  foldedProcesses,
  heldLine,
  historyView,
  hhmm,
  journal,
  journalRows,
  lanesOf,
  LANE_RANGES,
  DEFAULT_LANE_RANGE,
  FIRST_PAGE,
  type LaneHold,
  type LaneRange,
  machineDrawing,
  rawLines,
  rowShown,
  readSessionHistory,
  rowsBetween,
  selectionIn,
  stateWords,
  takenByRow,
  timelineOps,
  type HistoryView,
  type JournalFilter,
  type JournalRow,
  type MachineName,
  type MachineSelection,
  type Part,
  type PlanTimeline,
  type RowLink,
  type SessionCard,
  type SessionHistoryRead,
  type SessionTimeline,
  type TaskView,
  type TimelineEvent,
} from "@jkb/core";

import { useNavigation, type TimelineScope } from "../navigation";
import { dirTail } from "../sessions/workspace";
import { taskTarget } from "../sessions/jump";
import { LifecyclePane, movesOn, type VisitedOverlay } from "../workflows/LifecyclePane";
import { MachinePanel } from "../workflows/MachinePanel";
import { ask, latest, newAsks, onLinked, onShown, pageApplies, type ShowState } from "./asks";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { PrLabel } from "../PrLabel";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

type Loaded<T> =
  | { readonly kind: "idle" }
  | { readonly kind: "loading" }
  | { readonly kind: "loaded"; readonly value: T; readonly at: number }
  | { readonly kind: "failed"; readonly message: string };

/** The view last picked, per window: the journal until one is. */
const VIEW_KEY = "jkb.app.sessions.historyView";

/** A Unix-ms time in the operator's clock, to the second. */
export function clock(ms: number): string {
  const d = new Date(ms);
  const pad = (n: number): string => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

/** The operator's offset from UTC at `ms`, in minutes east. */
const offsetAt = (ms: number): number => -new Date(ms).getTimezoneOffset();

/** Add a page's events to what is shown (the page is past the last one, in the same direction). */
function appended<T extends { readonly events: readonly TimelineEvent[]; readonly next: string | null }>(was: T, page: T): T {
  return { ...page, events: [...was.events, ...page.events] };
}

/** A session's next page added to what is shown: its events, its tasks unioned in order. */
function appendedSession(was: SessionTimeline, page: SessionTimeline): SessionTimeline {
  const known = new Set(was.tasks.map((t) => t.uid));
  return { ...appended(was, page), tasks: [...was.tasks, ...page.tasks.filter((t) => !known.has(t.uid))] };
}

/** How the host names a session: its `session.summary` name and card, when it has them. */
export interface SessionNaming {
  readonly name: string | undefined;
  readonly card: SessionCard | undefined;
}

/**
 * A timeline opened by a link, in a session's History sub-tab (the Sessions tab design, "A session's
 * history is one journal, drawn three ways"): a task's path over its strategy, or a plan's progress.
 * A session's own history is `SessionHistoryPanel`, which the sub-tab mounts directly. Re-read on
 * demand — *Refresh*, showing it again, a link — never polled.
 *
 * What it shows is its host's to say (`show`), never navigation's last timeline request: the host's
 * state is the one source, so *Back* restoring a place shows that place's timeline, not whichever
 * link was followed last.
 */
export function TimelinePane({
  show: wanted,
  shown,
  naming,
  onRun,
}: {
  /** The timeline to show. */
  readonly show: { readonly scope: TimelineScope; readonly id: string };
  readonly shown: boolean;
  readonly naming: (session: string) => SessionNaming;
  /** Open a run's Output overlay. */
  readonly onRun: (id: string) => void;
}): React.JSX.Element {
  const [scope, setScope] = useState<TimelineScope | undefined>(undefined);
  const [id, setId] = useState("");
  /** Bumped to make the session's history read itself again. */
  const [reload, setReload] = useState(0);
  const [taskView, setTaskView] = useState<Loaded<TaskView>>({ kind: "idle" });
  const [planView, setPlanView] = useState<Loaded<PlanTimeline>>({ kind: "idle" });
  // Each ask is numbered within its scope and only the latest answer is kept, so a slow earlier one
  // cannot land last, and an ask in one scope never strands another's.
  const asked = useRef(newAsks());
  const defaultJump = useHistoryJump();
  const jump = (link: RowLink): void => (link.kind === "run" ? onRun(link.id) : defaultJump(link));

  const show = useCallback(async (what: TimelineScope, which: string) => {
    const mine = ask(asked.current, what);
    const current = (): boolean => latest(asked.current, what, mine);
    const now = Date.now();
    const fail = (message: string) => ({ kind: "failed" as const, message });
    switch (what) {
      case "session": {
        // The history reads itself (`SessionHistoryPanel`): asking is bumping its reload.
        setReload((n) => n + 1);
        return;
      }
      case "task": {
        setTaskView({ kind: "loading" });
        const a = decodeTaskTimeline(await op(timelineOps.task(which)));
        if (current()) setTaskView(a.ok ? { kind: "loaded", value: a.value, at: now } : fail(a.error.message));
        return;
      }
      case "plan": {
        setPlanView({ kind: "loading" });
        const a = decodePlanTimeline(await op(timelineOps.plan(which)));
        if (current()) setPlanView(a.ok ? { kind: "loaded", value: a.value, at: now } : fail(a.error.message));
        return;
      }
    }
  }, []);

  // What the host asks to show. Declared before the re-read on show, which it pre-empts: both run in
  // the commit that shows the pane, and the host names what to show.
  const showing = useRef<ShowState>({ wasShown: false, linked: false });
  const { scope: wantedScope, id: wantedId } = wanted;
  useEffect(() => {
    showing.current = onLinked(showing.current);
    setScope(wantedScope);
    setId(wantedId);
    void show(wantedScope, wantedId);
  }, [wantedScope, wantedId, show]);

  const refresh = (): void => {
    if (scope !== undefined && id !== "") void show(scope, id);
  };
  // Re-read what is shown each time the overlay is shown: a history read hours ago would show no
  // session as stalled that has gone quiet since.
  const refreshNow = useRef(refresh);
  refreshNow.current = refresh;
  useEffect(() => {
    const { reRead, next } = onShown(showing.current, shown);
    showing.current = next;
    if (reRead) refreshNow.current();
  }, [shown]);

  // The next page, numbered with its scope's asks and applied only to the view it was asked from: a
  // page that arrives after the operator opened another session or task is dropped.
  const more = async (): Promise<void> => {
    if (scope === "task" && taskView.kind === "loaded" && taskView.value.timeline.next !== null) {
      const { uid, next: cursor } = taskView.value.timeline;
      const mine = ask(asked.current, "task");
      const a = decodeTaskTimeline(await op(timelineOps.task(uid, cursor)));
      if (!a.ok || !latest(asked.current, "task", mine)) return;
      setTaskView((was) =>
        was.kind === "loaded" && pageApplies({ id: was.value.timeline.uid, next: was.value.timeline.next }, uid, cursor)
          ? { ...was, value: { ...a.value, timeline: appended(was.value.timeline, a.value.timeline) } }
          : was,
      );
    }
  };

  const loaded: Loaded<unknown> = scope === "task" ? taskView : scope === "plan" ? planView : { kind: "idle" };
  const asOf = loaded.kind === "loaded" ? loaded.at : undefined;

  return (
    <section className="timeline-pane" aria-label="Timeline">
      {scope === undefined && <p className="muted plan-hint">Open a task&apos;s or a milestone&apos;s timeline from its link.</p>}
      {scope === "session" && <SessionHistoryPanel session={id} naming={naming(id)} reload={reload} onJump={jump} />}
      {scope === "task" && (
        <>
          <Bar title="Task" asOf={asOf} onRefresh={refresh} />
          <div className="pane-body">
            <Shown what={taskView} name="the task">
              {(v) => <TaskTimelineView view={v} />}
            </Shown>
            {taskView.kind === "loaded" && taskView.value.timeline.next !== null && (
              <button type="button" className="bar-button timeline-more" onClick={() => void more()}>
                Load more events
              </button>
            )}
          </div>
        </>
      )}
      {scope === "plan" && (
        <>
          <Bar title="Milestone" asOf={asOf} onRefresh={refresh} />
          <div className="pane-body">
            <Shown what={planView} name="the milestone">
              {(p, at) => <PlanChart plan={p} nowMs={at} offsetMin={offsetAt(at)} />}
            </Shown>
          </div>
        </>
      )}
    </section>
  );
}

function Bar({ title, asOf, onRefresh }: { readonly title: string; readonly asOf: number | undefined; readonly onRefresh: () => void }): React.JSX.Element {
  return (
    <header className="pane-bar">
      <h2>{title}</h2>
      <span className="spacer" />
      {asOf !== undefined && (
        <Explained text={EXPLAIN.history.asOf}>
          <span className="muted timeline-asof">as of {hhmm(asOf, offsetAt(asOf))}</span>
        </Explained>
      )}
      <button type="button" className="bar-button" onClick={onRefresh}>
        Refresh
      </button>
    </header>
  );
}

function Shown<T>({
  what,
  name,
  children,
}: {
  readonly what: Loaded<T>;
  readonly name: string;
  readonly children: (value: T, at: number) => React.JSX.Element;
}): React.JSX.Element {
  switch (what.kind) {
    case "idle":
      return <p className="muted plan-hint">Loading…</p>;
    case "loading":
      return <p className="muted plan-hint">Loading {name}…</p>;
    case "failed":
      return <p className="muted plan-hint">Cannot read {name}&apos;s history: {what.message}</p>;
    case "loaded":
      return children(what.value, what.at);
  }
}

// ---- one session's history ------------------------------------------------------------------------

/**
 * Where a row's link goes, by default: a task or a review round to its design's Tasks view (or the
 * task's path, when no design holds it), a prompt to its design, a run to nowhere — a host opens its
 * Output overlay. Every jump goes through `navigation.ts`, so the app-wide Back records it.
 */
export function useHistoryJump(): (link: RowLink) => void {
  const nav = useNavigation();
  return useCallback(
    (link: RowLink) => {
      switch (link.kind) {
        case "run":
          return;
        case "prompt":
          nav.openDesign(link.design);
          return;
        case "task":
        case "review": {
          const uid = link.kind === "task" ? link.uid : link.task;
          void taskTarget(uid).then((t) => (t.kind === "design" ? nav.openDesign(t.design, { task: uid }) : nav.openTimeline("task", uid)));
          return;
        }
      }
    },
    [nav],
  );
}

/** The one line said when an older `jkb serve` served the history; `undefined` when a current one did. */
export function olderNotice(older: SessionHistoryRead["older"]): string | undefined {
  if (older === null) return undefined;
  const base = "This jkb serve is older than the app: runs and prompts need a newer jkb serve.";
  switch (older.cut) {
    case "none":
      return base;
    case "older":
      return `${base} Only its newest events are shown.`;
    case "newer":
      return `${base} Its history is too long to read to the end here: the newest events are not shown.`;
  }
}

/**
 * A session's history, reading itself: the newest page of `session`'s events, older pages on demand,
 * and the view toggle remembered per window. Hosts mount it as they will (the Sessions tab's History
 * sub-tab); `onJump` is where a row's link goes, and `reload` changing reads it anew.
 */
export function SessionHistoryPanel({
  session,
  onJump,
  naming = { name: undefined, card: undefined },
  reload = 0,
  headed = true,
}: {
  /** Draw the session's name and state: `false` inside the session page, which draws them already. */
  readonly headed?: boolean;
  readonly session: string;
  readonly onJump: (link: RowLink) => void;
  readonly naming?: SessionNaming;
  readonly reload?: number;
}): React.JSX.Element {
  const [loaded, setLoaded] = useState<Loaded<SessionTimeline>>({ kind: "idle" });
  const [view, setViewState] = useState<HistoryView>("journal");
  // Only the latest read lands: a slow earlier one, or one for another session, is dropped.
  const asked = useRef(0);

  useEffect(() => {
    try {
      setViewState(historyView(window.localStorage.getItem(VIEW_KEY)));
    } catch {
      // Storage unavailable: the journal.
    }
  }, []);
  const setView = (v: HistoryView): void => {
    setViewState(v);
    try {
      window.localStorage.setItem(VIEW_KEY, v);
    } catch {
      // Storage unavailable: kept until the window closes.
    }
  };

  /** Served the old way by a `jkb serve` that predates the newest-first page. */
  const [older, setOlder] = useState<SessionHistoryRead["older"]>(null);
  /** Why the last *Load older events* failed. */
  const [moreFailed, setMoreFailed] = useState<string | undefined>(undefined);

  // The first paint is a short page of the newest events (`FIRST_PAGE`); *Load older events*, and
  // Lanes when its range reaches past what is read, page back a whole page at a time. A refresh keeps
  // the rows on screen until the new page arrives. Each open is timed with performance marks
  // (`history:asked`, `history:answered`, `history:painted`), so its cost can be read in the app.
  const read = useCallback(async () => {
    const mine = ++asked.current;
    const now = Date.now();
    setLoaded((was) => (was.kind === "loaded" ? was : { kind: "loading" }));
    setMoreFailed(undefined);
    performance.mark("history:asked");
    const a = await readSessionHistory(op, session, FIRST_PAGE);
    if (mine !== asked.current) return;
    performance.mark("history:answered");
    painting.current = true;
    setOlder(a.ok ? a.value.older : null);
    setLoaded(a.ok ? { kind: "loaded", value: a.value.timeline, at: now } : { kind: "failed", message: a.error.message });
  }, [session]);
  useEffect(() => {
    void read();
  }, [read, reload]);
  const painting = useRef(false);
  useEffect(() => {
    if (!painting.current || loaded.kind === "loading") return;
    painting.current = false;
    performance.mark("history:painted");
    try {
      performance.measure("history: open to first paint", "history:asked", "history:painted");
      performance.measure("history: the read", "history:asked", "history:answered");
    } catch {
      // A mark was cleared: nothing to measure.
    }
  }, [loaded]);

  /** The cursor an older page is being read from: one read at a time. */
  const reading = useRef<string | null>(null);
  const more = useCallback(async (): Promise<void> => {
    if (loaded.kind !== "loaded" || loaded.value.next === null) return;
    const cursor = loaded.value.next;
    if (reading.current === cursor) return;
    reading.current = cursor;
    const mine = ++asked.current;
    setMoreFailed(undefined);
    const a = decodeSessionTimeline(await op(timelineOps.sessionNewest(session, cursor)));
    if (reading.current === cursor) reading.current = null;
    if (mine !== asked.current) return;
    if (!a.ok) {
      setMoreFailed(a.error.message);
      return;
    }
    setLoaded((was) =>
      was.kind === "loaded" && pageApplies({ id: was.value.summary.session, next: was.value.next }, session, cursor)
        ? { ...was, value: appendedSession(was.value, a.value) }
        : was,
    );
  }, [loaded, session]);

  return (
    <Shown what={loaded} name="the session">
      {(t, at) => (
        <SessionHistory
          timeline={t}
          naming={naming}
          headed={headed}
          nowMs={at}
          offsetMin={offsetAt(at)}
          view={view}
          onView={setView}
          onRefresh={() => void read()}
          onJump={onJump}
          onMore={t.next === null ? undefined : () => void more()}
          notice={olderNotice(older)}
          moreFailed={moreFailed}
        />
      )}
    </Shown>
  );
}

/** The most characters a task chip shows: cut at a word, the full line on hover. */
const CHIP_CHARS = 60;

/** The words of a row's link. */
const LINK_WORDS: Readonly<Record<RowLink["kind"], string>> = { task: "Task", run: "Output", review: "Task", prompt: "Design" };
/** A link that leaves this tab ends in ↗: a task, a round and a prompt open in the Design tab. */
const LEAVES_TAB: Readonly<Record<RowLink["kind"], boolean>> = { task: true, run: false, review: true, prompt: true };
/** Where a row's link lands, for the link morph: the task's title, or the design's. A run opens an overlay. */
const linkMorph = (link: RowLink): string | undefined =>
  link.kind === "task" ? link.uid : link.kind === "review" ? link.task : link.kind === "prompt" ? link.design : undefined;

/**
 * One session's history: its header (name, state, branch, as of, *Refresh*), the strip of tasks it
 * holds, the view toggle, the filter chips, and the events drawn as the journal, by task, or as lanes.
 */
export function SessionHistory({
  timeline,
  naming,
  nowMs,
  offsetMin,
  view,
  onView,
  onRefresh,
  onJump: open,
  onMore,
  notice,
  moreFailed,
  headed = true,
}: {
  /** Draw the session's name and state: `false` inside the session page, which draws them already. */
  readonly headed?: boolean;
  readonly timeline: SessionTimeline;
  readonly naming: SessionNaming;
  readonly nowMs: number;
  readonly offsetMin: number;
  readonly view: HistoryView;
  readonly onView: (v: HistoryView) => void;
  readonly onRefresh: () => void;
  /** Where a row's link goes. */
  readonly onJump: (link: RowLink) => void;
  /** Read the page before the oldest shown; absent when there is none. */
  readonly onMore: (() => void) | undefined;
  /** One line about how this history was read (an older `jkb serve`). */
  readonly notice?: string | undefined;
  /** Why the last *Load older events* failed. */
  readonly moreFailed?: string | undefined;
}): React.JSX.Element {
  const [filter, setFilter] = useState<JournalFilter>(ALL_CHIPS);
  const [task, setTask] = useState<string | undefined>(undefined);
  const s = timeline.summary;
  const card = naming.card;
  const titles = useMemo(() => {
    const m = new Map<string, string>();
    for (const t of timeline.tasks) m.set(t.uid, t.title);
    for (const h of card?.holds ?? []) m.set(h.uid, h.title);
    return m;
  }, [timeline.tasks, card]);
  const rows = useMemo(() => journalRows(timeline.events, titles), [timeline.events, titles]);
  const held = card !== undefined
    ? card.holds.filter((h) => h.claimed)
    : timeline.tasks.filter((t) => t.holds_claim).map((t) => ({ uid: t.uid, title: t.title, phase: null, status: t.status, claimed_at_ms: t.claimed_at_ms }));
  const state = stateWords(s);
  const name = naming.name ?? (s.cwd === null ? "Session" : dirTail(s.cwd));
  const pickTask = (uid: string): void => setTask((t) => (t === uid ? undefined : uid));

  return (
    <div className="journal-pane">
      <header className="journal-head">
        {headed && (
          <>
            <h2>{name}</h2>
            <span className="sep">·</span>
          </>
        )}
        {state.alert ? (
          <Explained text={EXPLAIN.history.stalled}>
            <span className="journal-alert">{state.text}</span>
          </Explained>
        ) : (
          headed && (
            <Explained text={EXPLAIN.history.state}>
              <span className="muted">{state.text}</span>
            </Explained>
          )
        )}
        {headed && card?.branch != null && (
          <>
            <span className="sep">·</span>
            <code className="session-branch">{card.branch}</code>
          </>
        )}
        <span className="spacer" />
        <Explained text={EXPLAIN.history.asOf}>
          <span className="muted timeline-asof">as of {hhmm(nowMs, offsetMin)}</span>
        </Explained>
        <button type="button" className="bar-button" onClick={onRefresh}>
          Refresh
        </button>
      </header>
      <div className="journal-held" aria-label="Its tasks">
        <Explained text={EXPLAIN.history.tasks}>
          <span className="muted">Tasks</span>
        </Explained>
        {held.length === 0 && <span className="muted">none claimed</span>}
        {held.map((h) => (
          <button key={h.uid} type="button" className="journal-chip" aria-pressed={task === h.uid} onClick={() => pickTask(h.uid)}>
            <Explained text={EXPLAIN.history.lane(heldLine(h, offsetMin))} focusable={false}>
              {cutAtWord(heldLine(h, offsetMin), CHIP_CHARS)}
            </Explained>
          </button>
        ))}
        {task !== undefined && !held.some((h) => h.uid === task) && (
          <button type="button" className="journal-chip" aria-pressed onClick={() => setTask(undefined)}>
            <Explained text={EXPLAIN.history.filtered(titles.get(task) ?? task)} focusable={false}>
              {titles.get(task) ?? task} ×
            </Explained>
          </button>
        )}
      </div>
      <div className="journal-controls">
        <Explained text={EXPLAIN.history.views}>
          <span className="muted">View</span>
        </Explained>
        <div className="segmented" role="radiogroup" aria-label="View">
          {HISTORY_VIEWS.map((v) => (
            <button key={v.id} type="button" role="radio" aria-checked={view === v.id} className="bar-button" data-active={view === v.id ? "true" : undefined} onClick={() => onView(v.id)}>
              {v.label}
            </button>
          ))}
        </div>
        <div className="journal-chips" role="group" aria-label="Show">
          <Explained text={EXPLAIN.history.chipLabels(CHIP_LABEL, JOURNAL_CHIPS)}>
            <span className="muted">Show</span>
          </Explained>
          {JOURNAL_CHIPS.map((c) => (
            <button key={c} type="button" className="journal-chip" data-chip={c} aria-pressed={filter[c]} onClick={() => setFilter((f) => ({ ...f, [c]: !f[c] }))}>
              {CHIP_LABEL[c]}
            </button>
          ))}
        </div>
      </div>
      <div className="journal-body">
        {notice !== undefined && (
          <p className="muted journal-notice" role="status">
            {notice}
          </p>
        )}
        {rows.length === 0 && <p className="muted plan-hint">Nothing recorded for this session yet.</p>}
        {view === "journal" && <Journal rows={rows} filter={filter} task={task} nowMs={nowMs} offsetMin={offsetMin} onOpen={open} />}
        {view === "tasks" &&
          byTask(rows, timeline.tasks)
            .filter((b) => task === undefined || b.uid === task)
            .map((b) => (
              <details key={b.uid ?? "(session)"} className="journal-block" open>
                <summary>
                  <span className={b.held ? "journal-block-held" : undefined}>{b.title}</span>{" "}
                  <span className="muted">
                    {b.rows.length} event{b.rows.length === 1 ? "" : "s"}
                  </span>
                </summary>
                <Journal rows={b.rows} filter={filter} task={undefined} nowMs={nowMs} offsetMin={offsetMin} onOpen={open} />
              </details>
            ))}
        {view === "lanes" && (
          <LanesView
            rows={rows.filter((r) => rowShown(r, filter, task))}
            timeline={timeline}
            nowMs={nowMs}
            offsetMin={offsetMin}
            onTask={pickTask}
            onOpen={open}
            filter={filter}
            groups={card?.holds}
            live={s.state === "live"}
            session={s.session}
            onOlder={onMore}
          />
        )}
        {onMore !== undefined && (
          <button type="button" className="bar-button timeline-more" onClick={onMore}>
            Load older events
          </button>
        )}
        {moreFailed !== undefined && (
          <p className="journal-failed" role="status">
            Cannot read older events: {moreFailed}
          </p>
        )}
      </div>
    </div>
  );
}

function Sentence({ parts }: { readonly parts: readonly Part[] }): React.JSX.Element {
  return (
    <span className="journal-sentence">
      {parts.map((p, i) => (p.style === "code" ? <code key={i}>{p.text}</code> : p.style === "em" ? <em key={i}>{p.text}</em> : <span key={i}>{p.text}</span>))}
    </span>
  );
}

/** Rows newest first, with day breaks and quiet gaps; a row expands to the raw events behind it. */
export function Journal({
  rows,
  filter,
  task,
  nowMs,
  offsetMin,
  onOpen,
}: {
  readonly rows: readonly JournalRow[];
  readonly filter: JournalFilter;
  readonly task: string | undefined;
  readonly nowMs: number;
  readonly offsetMin: number;
  readonly onOpen: (link: RowLink) => void;
}): React.JSX.Element {
  const [open, setOpen] = useState<ReadonlySet<string>>(new Set());
  const items = journal(rows, task === undefined ? { filter, now_ms: nowMs, offset_min: offsetMin } : { filter, task, now_ms: nowMs, offset_min: offsetMin });
  const toggle = (key: string): void =>
    setOpen((was) => {
      const next = new Set(was);
      if (!next.delete(key)) next.add(key);
      return next;
    });
  if (rows.length > 0 && items.length === 0) return <p className="muted plan-hint">Nothing shown: every chip that would show something is off.</p>;
  return (
    <ol className="journal">
      {items.map((it) => {
        if (it.kind === "day") {
          return (
            <li key={it.key} className="journal-day">
              {it.label}
            </li>
          );
        }
        if (it.kind === "quiet") {
          return (
            <li key={it.key} className="journal-quiet">
              <Explained text={EXPLAIN.history.quiet}>{it.label}</Explained>
            </li>
          );
        }
        const r = it.row;
        const expanded = open.has(r.key);
        return (
          <li key={it.key} className="journal-row" data-kind={r.kind} data-alert={r.alert || undefined} data-muted={r.muted || undefined}>
            <div className="journal-line">
              <button
                type="button"
                className="journal-expand"
                aria-expanded={expanded}
                aria-label={expanded ? "Hide the recorded events" : "Show the recorded events"}
                onClick={() => toggle(r.key)}
              >
                {expanded ? "▾" : "▸"}
              </button>
              <time className="journal-time">{hhmm(r.at_ms, offsetMin)}</time>
              {r.muted ? (
                <Explained text={EXPLAIN.history.muted(foldedProcesses(r))}>
                  <Sentence parts={r.parts} />
                </Explained>
              ) : (
                <Sentence parts={r.parts} />
              )}
              {r.link !== null && (
                <button
                  type="button"
                  data-morph={linkMorph(r.link)}
                  className="link journal-link"
                  data-leaves={LEAVES_TAB[r.link.kind] || undefined}
                  onClick={() => onOpen(r.link as RowLink)}
                >
                  {LINK_WORDS[r.link.kind]}
                </button>
              )}
            </div>
            {expanded && (
              <ul className="journal-raw">
                {rawLines(r).map((line, i) => (
                  <li key={i}>
                    <code>{line}</code>
                  </li>
                ))}
              </ul>
            )}
          </li>
        );
      })}
    </ol>
  );
}

/** The legend's marks, one per kind, and the alert. */
const LEGEND: readonly { readonly kind: string; readonly label: string; readonly alert?: boolean }[] = [
  { kind: "moves", label: "move" },
  { kind: "reviews", label: "review" },
  { kind: "runs", label: "run" },
  { kind: "prompts", label: "prompt" },
  { kind: "runs", label: "problem", alert: true },
];

/** The track width marks are merged at before it is measured. */
const TRACK_GUESS_PX = 720;

/** Each session's lane range, remembered for the window's life, as the view toggle is. */
const LANE_RANGE_OF = new Map<string, LaneRange>();
const RANGE_LABEL: Readonly<Record<LaneRange, string>> = { "6h": "6 hours", "24h": "24 hours", "3d": "3 days", all: "All" };

/**
 * *Lanes*: a full-width axis with hour ticks and day bands, one lane per task, a legend, and a hover
 * card with each mark's sentence. Clicking a lane's name filters to its task; dragging over the
 * lanes selects a time range, whose events are shown as a journal below, with *Zoom* to draw only it.
 *
 * A session's lanes (`groups` given) are drawn at a long session's scale: over the last 24 hours by
 * default (6 hours, 3 days or all of it, remembered per session), grouped by the Work tree's groups,
 * finished groups folded into one lane each (a click opens one), and finished tasks with nothing in
 * the range left out and counted. `onOlder` is asked for while the range reaches past what is read.
 */
function LanesView({
  rows,
  timeline,
  nowMs,
  offsetMin,
  onTask,
  onOpen,
  filter,
  groups,
  live = true,
  session,
  onOlder,
}: {
  readonly rows: readonly JournalRow[];
  readonly timeline: SessionTimeline;
  readonly nowMs: number;
  readonly offsetMin: number;
  readonly onTask: (uid: string) => void;
  readonly onOpen: (link: RowLink) => void;
  readonly filter: JournalFilter;
  /** The session's holds: group the lanes and draw a range. Absent: every lane, all of the time. */
  readonly groups?: readonly LaneHold[] | undefined;
  readonly live?: boolean;
  /** Whose range is remembered. */
  readonly session?: string;
  /** Read the page before the oldest read; absent when there is none. */
  readonly onOlder?: (() => void) | undefined;
}): React.JSX.Element {
  const ranged = groups !== undefined;
  const [named, setNamedState] = useState<LaneRange>(() => (session === undefined ? DEFAULT_LANE_RANGE : (LANE_RANGE_OF.get(session) ?? DEFAULT_LANE_RANGE)));
  const setNamed = (r: LaneRange): void => {
    setNamedState(r);
    setZoom(undefined);
    if (session !== undefined) LANE_RANGE_OF.set(session, r);
  };
  const [zoom, setZoom] = useState<{ readonly from_ms: number; readonly to_ms: number } | undefined>(undefined);
  const [opened, setOpened] = useState<ReadonlySet<string>>(new Set());
  const l = lanesOf(rows, timeline.tasks, nowMs, offsetMin, ranged ? { range: zoom ?? named, live, groups, opened } : {});
  // The track's width, measured, so marks merge by what is drawn; a first guess until it is.
  const grid = useRef<HTMLDivElement>(null);
  const [trackPx, setTrackPx] = useState(TRACK_GUESS_PX);
  useEffect(() => {
    const track = grid.current?.querySelector(".lanes-track");
    if (!(track instanceof HTMLElement) || typeof ResizeObserver === "undefined") return;
    const seen = new ResizeObserver(() => setTrackPx(Math.max(1, track.clientWidth)));
    seen.observe(track);
    return () => seen.disconnect();
  }, []);
  const span = l.end_ms - l.start_ms;
  const pct = (t: number): string => `${((t - l.start_ms) / span) * 100}%`;
  const [drag, setDrag] = useState<{ readonly from: number; readonly to: number } | undefined>(undefined);
  const [range, setRange] = useState<{ readonly from: number; readonly to: number } | undefined>(undefined);
  const timeAt = (e: React.MouseEvent<HTMLElement>): number => {
    const box = e.currentTarget.getBoundingClientRect();
    return l.start_ms + Math.min(1, Math.max(0, (e.clientX - box.left) / Math.max(1, box.width))) * span;
  };
  const shownRange = drag ?? range;
  // Older pages are read only while the range reaches past the oldest event read.
  const oldestRead = timeline.events.reduce((m, e) => Math.min(m, e.at_ms), Number.POSITIVE_INFINITY);
  const wantsOlder = ranged && onOlder !== undefined && (named === "all" || l.start_ms < oldestRead);
  useEffect(() => {
    if (wantsOlder) onOlder?.();
  }, [wantsOlder, oldestRead, onOlder]);
  return (
    <div className="lanes">
      {ranged && (
        <div className="journal-controls lanes-range-picker">
          <Explained text={EXPLAIN.history.range}>
            <span className="muted">Range</span>
          </Explained>
          <div className="segmented" role="radiogroup" aria-label="Range">
            {LANE_RANGES.map((r) => (
              <button key={r} type="button" role="radio" aria-checked={zoom === undefined && named === r} className="bar-button" data-active={zoom === undefined && named === r ? "true" : undefined} onClick={() => setNamed(r)}>
                {RANGE_LABEL[r]}
              </button>
            ))}
          </div>
          {zoom !== undefined && (
            <button type="button" className="bar-button" onClick={() => setZoom(undefined)}>
              Zoomed: {hhmm(zoom.from_ms, offsetMin)}–{hhmm(zoom.to_ms, offsetMin)} ×
            </button>
          )}
          {l.before > 0 && (
            <Explained text={EXPLAIN.history.before(l.before)}>
              <span className="muted">
                {l.before} event{l.before === 1 ? "" : "s"} before this range
              </span>
            </Explained>
          )}
          {l.after > 0 && (
            <Explained text={EXPLAIN.history.after(l.after)}>
              <span className="muted">
                {l.after} after it
              </span>
            </Explained>
          )}
        </div>
      )}
      <ul className="lanes-legend" aria-label="Legend">
        {LEGEND.map((m) => (
          <li key={m.label}>
            <span className="lane-mark lane-mark-legend" data-kind={m.kind} data-alert={m.alert || undefined} /> {m.label}
          </li>
        ))}
        <li>
          <Explained text={EXPLAIN.history.lanes}>
            <span className="muted">drag to list a time range</span>
          </Explained>
        </li>
      </ul>
      <div className="lanes-grid" ref={grid}>
        <div className="lanes-label" />
        <div className="lanes-axis" aria-hidden>
          {l.days.map((d, i) => (
            <span key={d.start_ms} className="lanes-day" data-odd={i % 2 === 1 || undefined} style={{ left: pct(d.start_ms), width: `${((d.end_ms - d.start_ms) / span) * 100}%` }}>
              {d.label}
            </span>
          ))}
          {l.ticks.map((t) => (
            <span key={t.at_ms} className="lanes-tick" style={{ left: pct(t.at_ms) }}>
              {t.label}
            </span>
          ))}
        </div>
        {l.lanes.map((lane) => (
          <div key={lane.key} className="lanes-row" data-folded={lane.folded !== null || undefined}>
            <button
              type="button"
              className="lanes-label"
              data-held={lane.held || undefined}
              disabled={lane.uid === null && lane.folded === null}
              aria-expanded={lane.folded === null ? undefined : false}
              onClick={() => {
                if (lane.folded !== null && lane.group !== null) {
                  const g = lane.group;
                  setOpened((was) => new Set(was).add(g));
                } else if (lane.uid !== null) onTask(lane.uid);
              }}
            >
              {lane.folded !== null ? (
                <Explained text={EXPLAIN.history.folded(lane.folded.landed, lane.folded.titles)} focusable={false}>
                  {lane.title}
                </Explained>
              ) : lane.uid !== null ? (
                <Explained text={EXPLAIN.history.lane(lane.title)} focusable={false}>
                  {lane.title}
                </Explained>
              ) : (
                <Explained text={EXPLAIN.history.sessionLane(lane.summary)} focusable={false}>
                  {lane.title}
                  {lane.summary !== "" && <span className="lanes-summary muted"> · {lane.summary}</span>}
                </Explained>
              )}
            </button>
            <div
              className="lanes-track"
              onMouseDown={(e) => {
                const t = timeAt(e);
                setDrag({ from: t, to: t });
              }}
              onMouseMove={(e) => drag !== undefined && setDrag({ from: drag.from, to: timeAt(e) })}
              onMouseUp={() => {
                if (drag !== undefined) setRange(Math.abs(drag.to - drag.from) < span / 200 ? undefined : drag);
                setDrag(undefined);
              }}
            >
              {l.days.map((d, i) => (i % 2 === 1 ? <span key={d.start_ms} className="lanes-band" style={{ left: pct(d.start_ms), width: `${((d.end_ms - d.start_ms) / span) * 100}%` }} /> : null))}
              {shownRange !== undefined && (
                <span
                  className="lanes-selected"
                  style={{ left: pct(Math.min(shownRange.from, shownRange.to)), width: `${(Math.abs(shownRange.to - shownRange.from) / span) * 100}%` }}
                />
              )}
              {/* Each mark is explained by its event's sentence: the app's one card shows it. Marks
                  closer than their own width are one counted mark, whose card lists them. */}
              {mergeMarks(lane.marks, l.start_ms, l.end_ms, trackPx).map((c) => (
                <Explained
                  key={c.key}
                  text={EXPLAIN.history.mark(c.marks)}
                  mark
                  className="lane-mark"
                  style={{ left: pct(c.at_ms) }}
                  data={{
                    "data-kind": c.kind ?? "mixed",
                    "data-alert": c.problem !== null ? "true" : undefined,
                    "data-problem": c.problem ?? undefined,
                    "data-count": c.marks.length > 1 ? String(c.marks.length) : undefined,
                  }}
                >
                  {c.marks.length > 1 ? c.marks.length : c.problem === "open" ? "!" : undefined}
                </Explained>
              ))}
            </div>
          </div>
        ))}
      </div>
      {l.hidden > 0 && (
        <p className="muted lanes-hidden">
          <Explained text={EXPLAIN.history.hiddenLanes(l.hidden)}>
            {l.hidden === 1 ? "1 finished task had" : `${l.hidden} finished tasks had`} no activity in this range (not shown)
          </Explained>
        </p>
      )}
      {range !== undefined && (
        <div className="lanes-selection">
          <div className="journal-controls">
            <strong>
              {hhmm(Math.min(range.from, range.to), offsetMin)}–{hhmm(Math.max(range.from, range.to), offsetMin)}
            </strong>
            {ranged && (
              <button
                type="button"
                className="bar-button"
                aria-description={EXPLAIN.history.zoom}
                onClick={() => {
                  setZoom({ from_ms: Math.min(range.from, range.to), to_ms: Math.max(range.from, range.to) });
                  setRange(undefined);
                }}
              >
                Zoom
              </button>
            )}
            <button type="button" className="bar-button" onClick={() => setRange(undefined)}>
              Clear
            </button>
          </div>
          <Journal rows={rowsBetween(rows, range.from, range.to)} filter={filter} task={undefined} nowMs={nowMs} offsetMin={offsetMin} onOpen={onOpen} />
        </div>
      )}
    </div>
  );
}

// ---- a task, and a plan (opened from links) --------------------------------------------------------

function eventLine(e: TimelineEvent): string {
  const move = e.to !== null ? ` ${e.from ?? "∅"} → ${e.to}` : "";
  const by = e.actor !== null ? ` by ${e.actor}${e.role !== null ? ` (${e.role})` : ""}` : "";
  return `${e.event}${move}${by}`;
}

/** Events in jkb's order, one row each. */
export function EventList({ events }: { readonly events: readonly TimelineEvent[] }): React.JSX.Element {
  if (events.length === 0) return <p className="muted plan-hint">No events recorded.</p>;
  return (
    <table className="timeline-table timeline-events">
      <thead>
        <tr>
          <th>when</th>
          <th>source</th>
          <th>event</th>
          <th>detail</th>
        </tr>
      </thead>
      <tbody>
        {events.map((e) => (
          <tr key={`${e.source}-${e.id}-${e.at_ms}`} data-source={e.source}>
            <td>{clock(e.at_ms)}</td>
            <td>{e.source}</td>
            <td>{eventLine(e)}</td>
            <td>{[e.refused ? "refused" : null, e.reason, e.detail].filter((x) => x !== null).join(" · ")}</td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

/**
 * One task: its path drawn over its strategy's graph, and its events. A state, edge or marker picked
 * in the picture opens its rows under it, each with how often the task took it.
 */
export function TaskTimelineView({ view }: { readonly view: TaskView }): React.JSX.Element {
  const t = view.timeline;
  const [which, setWhich] = useState<MachineName>("workflow");
  const [picked, setPicked] = useState<MachineSelection | undefined>(undefined);
  const visited: VisitedOverlay = useMemo(() => ({ workflow: t.visited, lifecycle: t.visited_status }), [t]);
  // Another task's view can take the selection away: then nothing is shown.
  const shown = useMemo(() => {
    if (picked === undefined) return undefined;
    const table = picked.machine === "workflow" ? view.graph.workflow : view.graph.lifecycle;
    return selectionIn(machineDrawing(table), picked) ? picked : undefined;
  }, [picked, view.graph]);
  useEffect(() => {
    if (picked !== undefined && shown === undefined) setPicked(undefined);
  }, [picked, shown]);
  const taken = useMemo(() => (shown === undefined ? undefined : takenByRow(movesOn(visited, shown.machine))), [shown, visited]);
  return (
    <div className="timeline-task">
      <p className="timeline-summary">
        <strong>{t.title}</strong> · <Explained text={EXPLAIN.design.taskStatus}>{t.status ?? "?"}</Explained>
        {t.claim !== null && (
          <>
            {" "}
            · claimed by {t.claim.owner}
            {t.claim.claimed_at_ms !== null ? ` since ${clock(t.claim.claimed_at_ms)}` : ""}
          </>
        )}
        {t.landing.state !== "none" && (
          <>
            {" "}
            · {t.landing.state} {t.landing.branch ?? ""} → {t.landing.onto ?? ""}
            {t.landing.pr !== null && (
              <>
                {" ("}
                <PrLabel pr={t.landing.pr} oldRepository={t.landing.pr_old_repository} />
                {")"}
              </>
            )}
          </>
        )}
      </p>
      {t.visited.length === 0 && t.visited_status.length > 0 && (
        <p className="muted plan-hint">No workflow history: this task predates the workflow log, so only its status path is drawn.</p>
      )}
      <LifecyclePane
        graph={view.graph}
        role={undefined}
        visited={visited}
        which={which}
        onWhich={(w) => {
          setWhich(w);
          setPicked(undefined);
        }}
        selected={shown}
        onSelect={setPicked}
      />
      {shown !== undefined && <MachinePanel graph={view.graph} selection={shown} taken={taken} onSelect={setPicked} />}
      <EventList events={t.events} />
    </div>
  );
}

const CHART_W = 720;
const CHART_H = 180;
const BANDS = ["done", "in_progress", "open"] as const;
const BAND_LABEL: Record<(typeof BANDS)[number], string> = { done: "done", in_progress: "in progress", open: "open" };

/** One plan: open, in progress and done stacked over time, binned by hour or day; cancelled apart. */
export function PlanChart({
  plan,
  nowMs,
  offsetMin,
}: {
  readonly plan: PlanTimeline;
  readonly nowMs: number;
  readonly offsetMin: number;
}): React.JSX.Element {
  const unit = binUnitFor(plan.points, nowMs);
  const bins = binPlan(plan.points, unit, nowMs, offsetMin);
  const last = plan.points[plan.points.length - 1];
  const top = Math.max(1, ...bins.map((b) => b.open + b.in_progress + b.done));
  const w = bins.length === 0 ? 0 : CHART_W / bins.length;
  const yOf = (n: number): number => CHART_H - (n / top) * CHART_H;
  return (
    <div className="timeline-plan">
      <p className="timeline-summary">
        <strong>{plan.title}</strong> · {plan.tasks} task{plan.tasks === 1 ? "" : "s"}
        {last !== undefined && (
          <>
            {" "}
            · now {last.open} open, {last.in_progress} in progress, {last.done} done
            {last.cancelled > 0 ? `, ${last.cancelled} cancelled` : ""}
          </>
        )}
      </p>
      {bins.length === 0 ? (
        <p className="muted plan-hint">No tasks under this milestone yet.</p>
      ) : (
        <svg width={CHART_W} height={CHART_H + 20} role="img" aria-label={`Plan progress by ${unit}`} className="timeline-chart">
          {bins.map((b, i) => {
            let base = 0;
            return (
              <g key={b.start_ms} transform={`translate(${i * w},0)`}>
                {BANDS.map((band) => {
                  const n = b[band];
                  const y = yOf(base + n);
                  const h = yOf(base) - y;
                  base += n;
                  return n === 0 ? null : <rect key={band} x={0} y={y} width={Math.max(1, w - 0.5)} height={h} className="plan-band" data-band={band} />;
                })}
              </g>
            );
          })}
          <text x={0} y={CHART_H + 14} className="lane-axis">
            {clock((bins[0] as (typeof bins)[number]).start_ms)}
          </text>
          <text x={CHART_W} y={CHART_H + 14} textAnchor="end" className="lane-axis">
            {clock((bins[bins.length - 1] as (typeof bins)[number]).end_ms)} · by {unit}
          </text>
        </svg>
      )}
      <ul className="plan-legend">
        {BANDS.map((band) => (
          <li key={band}>
            <span className="plan-swatch" data-band={band} /> {BAND_LABEL[band]}
          </li>
        ))}
        <li className="muted">cancelled is counted apart, not drawn</li>
        <li>
          <Explained text={EXPLAIN.history.planChart}>
            <span className="muted">how to read it</span>
          </Explained>
        </li>
      </ul>
    </div>
  );
}
