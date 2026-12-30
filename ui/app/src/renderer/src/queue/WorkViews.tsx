import { useCallback, useEffect, useState } from "react";

import { boardOps, decodeBoard, decodeWorkflowMove, laneKey, type Board, type BoardFilter, type BoardLane, type Card, type MoveOption } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { useNavigation } from "../navigation";
import { BoardView } from "./BoardView";
import { dropVerdict, laneOffset, lanesOf, readPhase, type DropVerdict, type LaneView } from "./board";
import { finishedHidden, type FinishedHidden } from "./finished";
import { PlansView, type PlansExecution } from "./PlansView";
import { FilterBar, NO_FILTER, type ViewFilter } from "./FilterBar";
import { ListView } from "./ListView";
import { MoveConfirm, MoveMenu } from "./MoveConfirm";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/** The work manager's views: the queue, the board and the list. */
export const WORK_VIEWS = ["queue", "plans", "board", "list", "floor"] as const;
export type WorkView = (typeof WORK_VIEWS)[number];

const LABEL: Readonly<Record<WorkView, string>> = { queue: "Queue", plans: "Milestones", board: "Board", list: "List", floor: "Floor" };

/** The switch at the top of the Tasks tab: Queue, Milestones, Board, List, Floor. The repository picker is shared. */
export function ViewSwitch({ view, onChange }: { readonly view: WorkView; readonly onChange: (v: WorkView) => void }): React.JSX.Element {
  return (
    <div className="view-switch" role="group" aria-label="View">
      {WORK_VIEWS.map((v) => (
        <button key={v} type="button" aria-pressed={view === v} className="bar-button" data-active={view === v || undefined} onClick={() => onChange(v)} aria-description={EXPLAIN.board.view(v)}>
          {LABEL[v]}
        </button>
      ))}
    </div>
  );
}

type Loaded = { readonly kind: "loading" } | { readonly kind: "loaded"; readonly board: Board } | { readonly kind: "failed"; readonly message: string };

/**
 * The Board and List views' pane: reads `task.board` for the tab's repo and the filters, on showing,
 * on a filter change, on the refresh button and after its own move — there is no live feed. A move is
 * the one `workflow.fire` the card's confirm names, always with the stage the card was read in; jkb
 * decides it, and a refusal is shown on the card. Nothing here writes a status, a stage or a tag any
 * other way. Finished work is asked for exactly when the saved "Show finished" choice is on
 * (`finished.ts`); the pane tells the tab how much it held back, for the header's button.
 */
export function BoardPane({
  view,
  repo,
  refresh,
  execution,
  showFinished,
  onShowFinished,
  onHeldBack,
}: {
  readonly view: "board" | "list" | "plans";
  readonly repo: string | undefined;
  readonly refresh: number;
  /** The saved "Show finished" choice: finished tasks are asked for, and drawn, exactly when on. */
  readonly showFinished: boolean;
  /** Writes the choice: closing the finished strip or fold turns it off. */
  readonly onShowFinished: (on: boolean) => void;
  /** Told how much finished work the answer on screen holds back; `undefined` while none is read. */
  readonly onHeldBack: (held: FinishedHidden | undefined) => void;
  /** Execute on a plan or a step (the Plans view's headers), as the queue's Execute starts it. */
  readonly execution?: PlansExecution;
}): React.JSX.Element {
  const nav = useNavigation();
  const [filter, setFilter] = useState<ViewFilter>(NO_FILTER);
  const [loaded, setLoaded] = useState<Loaded>({ kind: "loading" });
  const [dragging, setDragging] = useState<Card | undefined>(undefined);
  const [refused, setRefused] = useState<{ readonly column: string; readonly verdict: DropVerdict } | undefined>(undefined);
  const [menu, setMenu] = useState<Card | undefined>(undefined);
  const [confirm, setConfirm] = useState<{ readonly card: Card; readonly moves: readonly MoveOption[] } | undefined>(undefined);
  const [notices, setNotices] = useState<ReadonlyMap<string, string>>(new Map());
  const [busy, setBusy] = useState(false);
  // Where the page drawn starts, when grouped by stage: "Show the next 500" moves it on.
  const [offset, setOffset] = useState(0);
  // The pages read for one lane beyond the first answer (by lane key), and which lanes are open.
  const [extra, setExtra] = useState<ReadonlyMap<string, readonly Card[]>>(new Map());
  const [opened, setOpened] = useState<ReadonlyMap<string, boolean>>(new Map());

  // A plan of one repo is not another's: a new repo starts the filters again.
  useEffect(() => setFilter(NO_FILTER), [repo]);
  useEffect(() => setOffset(0), [repo, filter]);

  /** `task.board`'s fields for the filters on screen. */
  const asked = useCallback(
    (more: Partial<BoardFilter> = {}): BoardFilter => ({
      ...(repo === undefined ? {} : { repo }),
      ...(filter.plan === undefined ? {} : { plan: filter.plan }),
      ...(filter.step === undefined ? {} : { step: filter.step }),
      ...(filter.strategy === undefined ? {} : { strategy: filter.strategy }),
      ...(filter.state === "all" ? {} : { state: filter.state }),
      claimed: filter.claimed,
      settled: showFinished,
      ...more,
    }),
    [repo, filter, showFinished],
  );

  const load = useCallback(async () => {
    const answer = decodeBoard(await op(boardOps.board(asked(filter.groupBy === "stage" && view !== "plans" ? { offset } : {}))));
    setExtra(new Map());
    setLoaded(answer.ok ? { kind: "loaded", board: answer.value } : { kind: "failed", message: answer.error.message });
  }, [asked, offset, filter.groupBy, view]);

  /** Read the next page of one lane, after the cards it shows now. */
  const readLane = useCallback(
    async (lane: BoardLane, shown: readonly Card[]) => {
      const answer = decodeBoard(await op(boardOps.board(asked({ lane, offset: laneOffset(shown) }))));
      if (!answer.ok) {
        setNotices((prev) => new Map(prev).set(laneKey(lane), answer.error.message));
        return;
      }
      setExtra((prev) => new Map(prev).set(laneKey(lane), [...(prev.get(laneKey(lane)) ?? []), ...answer.value.cards]));
    },
    [asked],
  );

  useEffect(() => {
    void load();
  }, [load, view, refresh]);

  /** Fire one move from the stage the card was read in, then read the board again. */
  const fire = useCallback(
    async (card: Card, move: MoveOption, reason: string | undefined) => {
      const from = readPhase(card);
      setConfirm(undefined);
      if (from === undefined) return;
      setBusy(true);
      try {
        const answer = decodeWorkflowMove(await op(boardOps.fire(card.hold.uid, move.event, from, reason)));
        const why = !answer.ok ? answer.error.message : answer.value.moved ? undefined : (answer.value.refusal ?? undefined);
        setNotices((prev) => {
          const next = new Map(prev);
          if (why === undefined) next.delete(card.hold.uid);
          else next.set(card.hold.uid, why);
          return next;
        });
      } finally {
        await load();
        setBusy(false);
      }
    },
    [load],
  );

  /** A drop: a confirm when a move the caller may make lands there, else the reason, in place. */
  const drop = useCallback((card: Card, column: string) => {
    setDragging(undefined);
    const verdict = dropVerdict(card, column);
    if (verdict.kind === "fire") setConfirm({ card, moves: [verdict.move] });
    else if (verdict.kind === "choose") setConfirm({ card, moves: verdict.moves });
    else if (verdict.kind !== "same") setRefused({ column, verdict });
  }, []);

  const open = useCallback(
    (card: Card) => {
      if (card.design !== null) nav.openDesign(card.design.uid, { task: card.hold.uid });
      else nav.openTimeline("task", card.hold.uid);
    },
    [nav],
  );

  const board = loaded.kind === "loaded" ? loaded.board : undefined;
  useEffect(() => onHeldBack(board === undefined ? undefined : finishedHidden(board)), [board, onHeldBack]);
  const showSettled = onShowFinished;
  const byStep = filter.groupBy === "step" && view !== "plans";

  /** One board (the whole answer, or one lane's cards in it) as the view on screen draws it. */
  const drawn = (b: Board, lane: boolean) =>
    view === "board" ? (
      <BoardView
        board={b}
        filteredPlan={filter.plan}
        dragging={dragging}
        refused={refused}
        onDragStart={(c) => {
          setRefused(undefined);
          setDragging(c);
        }}
        onDragEnd={() => setDragging(undefined)}
        onDrop={drop}
        onOpen={open}
        onMenu={setMenu}
        onShowSettled={showSettled}
        showSettled={showFinished && !lane}
        notices={notices}
      />
    ) : (
      <ListView board={b} filteredPlan={filter.plan} onOpen={open} onMenu={setMenu} onShowSettled={showSettled} showSettled={showFinished && !lane} notices={notices} />
    );

  /** One lane: folded with its count, unfolded its cards in the stage columns, then the next page. */
  const laneSection = (b: Board, l: LaneView) => {
    const more = extra.get(l.key) ?? [];
    const cards = [...l.cards, ...more.filter((c) => !l.cards.some((d) => d.hold.uid === c.hold.uid))];
    const left = Math.max(0, l.count - cards.length);
    const isOpen = opened.get(l.key) ?? !l.folded;
    return (
      <details
        key={l.key}
        className="board-lane"
        open={isOpen}
        onToggle={(e) => {
          const now = (e.target as HTMLDetailsElement).open;
          if (now === isOpen) return;
          setOpened((prev) => new Map(prev).set(l.key, now));
          // Unfolding a lane reads it: a folded lane cost one count, not its cards.
          if (now && cards.length < l.count && more.length === 0) void readLane(l.lane, cards);
        }}
      >
        <summary className="board-lane-head">
          <Explained text={EXPLAIN.board.lane(l.lane.kind)}>{l.title}</Explained> <span className="muted board-count">{l.count}</span>
        </summary>
        {isOpen && drawn({ ...b, cards, unreadable: [] }, true)}
        {isOpen && left > 0 && (
          <p className="queue-notice" role="status">
            <Explained text={EXPLAIN.board.laneMore(left)}>{left} more not shown</Explained>
            <button type="button" className="bar-button" onClick={() => void readLane(l.lane, cards)} aria-description={EXPLAIN.board.nextPage}>
              Show the next 500
            </button>
          </p>
        )}
        {notices.has(l.key) && <p className="queue-notice">{notices.get(l.key)}</p>}
      </details>
    );
  };

  return (
    <div className="board-pane" aria-busy={busy || undefined}>
      <FilterBar
        facets={board?.facets}
        filter={filter}
        onChange={setFilter}
        grouping={view !== "plans"}
      />
      {board !== undefined && board.truncated > 0 && !byStep && (
        <p className="queue-notice" role="status">
          <Explained text={EXPLAIN.board.truncated(board.truncated)}>{board.truncated} more not shown</Explained>: only the first 500 are drawn; narrow by plan, step or state.
          {view !== "plans" && (
            <button type="button" className="bar-button" onClick={() => setOffset(board.offset + board.cards.filter((c) => !["landed", "cancelled"].includes(c.column)).length)} aria-description={EXPLAIN.board.nextPage}>
              Show the next 500
            </button>
          )}
        </p>
      )}
      {board?.queue_unreadable != null && (
        <p className="queue-notice" role="status">
          <Explained text={EXPLAIN.board.queueUnreadable(board.queue_unreadable)}>Not in the queue's order: the queue could not be read</Explained>
        </p>
      )}
      {loaded.kind === "failed" ? (
        <p className="muted plan-hint">Cannot read the board: {loaded.message}</p>
      ) : board === undefined ? (
        <p className="muted plan-hint">Reading the board…</p>
      ) : view === "plans" ? (
        <PlansView board={board} showFinished={showFinished} onOpen={open} onMenu={setMenu} execution={execution} />
      ) : byStep ? (
        <div className="board-lanes">{lanesOf(board).map((l) => laneSection(board, l))}</div>
      ) : (
        drawn(board, false)
      )}
      {menu !== undefined && (
        <MoveMenu
          card={menu}
          onClose={() => setMenu(undefined)}
          onPick={(m) => {
            setMenu(undefined);
            setConfirm({ card: menu, moves: [m] });
          }}
        />
      )}
      {confirm !== undefined && <MoveConfirm card={confirm.card} moves={confirm.moves} onConfirm={(m, reason) => void fire(confirm.card, m, reason)} onKeep={() => setConfirm(undefined)} />}
    </div>
  );
}
