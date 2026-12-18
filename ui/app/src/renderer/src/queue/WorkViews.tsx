import { useCallback, useEffect, useState } from "react";

import { boardOps, decodeBoard, decodeWorkflowMove, type Board, type Card, type MoveOption } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { useNavigation } from "../navigation";
import { BoardView } from "./BoardView";
import { dropVerdict, readPhase, type DropVerdict } from "./board";
import { FilterBar, NO_FILTER, type ViewFilter } from "./FilterBar";
import { ListView } from "./ListView";
import { MoveConfirm, MoveMenu } from "./MoveConfirm";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/** The work manager's views: the queue, the board and the list. */
export const WORK_VIEWS = ["queue", "board", "list"] as const;
export type WorkView = (typeof WORK_VIEWS)[number];

const LABEL: Readonly<Record<WorkView, string>> = { queue: "Queue", board: "Board", list: "List" };

/** The switch at the top of the work manager's tab: Queue, Board, List. The repo picker is shared. */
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
 * other way.
 */
export function BoardPane({ view, repo, refresh }: { readonly view: "board" | "list"; readonly repo: string | undefined; readonly refresh: number }): React.JSX.Element {
  const nav = useNavigation();
  const [filter, setFilter] = useState<ViewFilter>(NO_FILTER);
  const [loaded, setLoaded] = useState<Loaded>({ kind: "loading" });
  const [dragging, setDragging] = useState<Card | undefined>(undefined);
  const [refused, setRefused] = useState<{ readonly column: string; readonly verdict: DropVerdict } | undefined>(undefined);
  const [menu, setMenu] = useState<Card | undefined>(undefined);
  const [confirm, setConfirm] = useState<{ readonly card: Card; readonly moves: readonly MoveOption[] } | undefined>(undefined);
  const [notices, setNotices] = useState<ReadonlyMap<string, string>>(new Map());
  const [busy, setBusy] = useState(false);

  // A plan of one repo is not another's: a new repo starts the filters again.
  useEffect(() => setFilter(NO_FILTER), [repo]);

  const load = useCallback(async () => {
    const answer = decodeBoard(
      await op(
        boardOps.board({
          ...(repo === undefined ? {} : { repo }),
          ...(filter.plan === undefined ? {} : { plan: filter.plan }),
          ...(filter.step === undefined ? {} : { step: filter.step }),
          ...(filter.strategy === undefined ? {} : { strategy: filter.strategy }),
          claimed: filter.claimed,
          settled: filter.settled,
        }),
      ),
    );
    setLoaded(answer.ok ? { kind: "loaded", board: answer.value } : { kind: "failed", message: answer.error.message });
  }, [repo, filter]);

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
  const showSettled = (show: boolean) => setFilter((f) => ({ ...f, settled: show }));
  return (
    <div className="board-pane" aria-busy={busy || undefined}>
      <FilterBar facets={board?.facets} filter={filter} onChange={setFilter} />
      {board !== undefined && board.truncated > 0 && (
        <p className="queue-notice" role="status">
          <Explained text={EXPLAIN.board.truncated(board.truncated)}>{board.truncated} more not shown</Explained>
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
      ) : view === "board" ? (
        <BoardView
          board={board}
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
          showSettled={filter.settled}
          notices={notices}
        />
      ) : (
        <ListView board={board} filteredPlan={filter.plan} onOpen={open} onMenu={setMenu} onShowSettled={showSettled} showSettled={filter.settled} notices={notices} />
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
