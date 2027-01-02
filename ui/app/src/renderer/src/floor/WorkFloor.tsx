//! The Work floor: what is happening now, by repository and staging branch. A lane per staging
//! branch, its open tasks by stage, the agents on each card with what they are doing, and finished
//! work as a count. Read by main's one fetcher for the window (`window.jkb.floor`), never here.

import { useEffect, useState } from "react";

import type { ExecView, Floor, FloorAsk, FloorCard, RepoFloor } from "@jkb/core";

import { EXPLAIN } from "../explain";
import { Explained } from "../Explained";
import { useCompact } from "./compact";
import { floorEmpty, foldFollows, laneCardUids, nowItems, olderWords, pendingBranches, reposInOrder, requestWords, splitOlder, workerWords, type FoldState, type NowItem } from "./floor";
import { CardView, Lane } from "./Lane";
import { Sprite } from "./Sprite";
import { branchesToRead, repoDir, retiredByRead, trunkStrip, type RepoRead } from "./trunk";

/** What the floor's reading stands at: none yet, the floor (perhaps with a busy note), or a failure. */
export type FloorRead =
  | { readonly kind: "reading" }
  | { readonly kind: "unavailable" }
  | { readonly kind: "read"; readonly floor: Floor; readonly busy?: number; readonly error?: string }
  | { readonly kind: "failed"; readonly message: string; readonly busy?: number };

/**
 * The floor `ask` names, as main's fetcher reads it: watched while this is mounted, with the window's
 * visibility told to main so a hidden window reads nothing. `unavailable` with no bridge (a render
 * with no window).
 */
export function useFloor(ask: FloorAsk): FloorRead {
  const bridge = typeof window === "undefined" ? undefined : window.jkb?.floor;
  const askKey = JSON.stringify({ repos: ask.repos ?? null, session: ask.session ?? null });
  const [read, setRead] = useState<FloorRead>(bridge === undefined ? { kind: "unavailable" } : { kind: "reading" });
  useEffect(() => {
    if (bridge === undefined) return;
    let key: string | undefined;
    let live = true;
    setRead({ kind: "reading" });
    const off = bridge.onEvent((e) => {
      if (!live || e.key !== key) return;
      if (e.kind === "floor") setRead({ kind: "read", floor: e.floor });
      else if (e.kind === "busy") setRead((r) => (r.kind === "read" || r.kind === "failed" ? { ...r, busy: e.retry_in_ms } : { kind: "failed", message: "jkb is busy", busy: e.retry_in_ms }));
      else setRead((r) => (r.kind === "read" ? { ...r, error: e.message } : { kind: "failed", message: e.message }));
    });
    const parsed = JSON.parse(askKey) as { repos: string[] | null; session: string | null };
    void bridge.watch({ ...(parsed.repos === null ? {} : { repos: parsed.repos }), ...(parsed.session === null ? {} : { session: parsed.session }) }).then((k) => {
      if (live) key = k;
      else bridge.unwatch(k);
    });
    const shown = (): void => bridge.visible(document.visibilityState === "visible");
    document.addEventListener("visibilitychange", shown);
    shown();
    return () => {
      live = false;
      off();
      document.removeEventListener("visibilitychange", shown);
      if (key !== undefined) bridge.unwatch(key);
    };
  }, [bridge, askKey]);
  return read;
}

/** Where main says the repos folder is, asked once per window. */
let reposFolder: Promise<string | undefined> | undefined;
function hostRepos(): Promise<string | undefined> {
  reposFolder ??= window.jkb.info().then(
    (info) => info.terminal.hostRepos,
    () => undefined,
  );
  return reposFolder;
}

/**
 * What each repository's git says of the floor's lanes, read by main through the host jkb for the
 * repository's main checkout under the repos folder: asked again whenever the floor moves (main
 * answers from its cache unless a ref moved). `undefined` with no window to read through.
 */
export function useRepoReads(floor: Floor | undefined): ReadonlyMap<string, RepoRead> | undefined {
  const bridge = typeof window === "undefined" ? undefined : window.jkb?.code;
  const asks = floor === undefined ? [] : floor.repos.map((r) => [r.repo, branchesToRead(r)] as const);
  const key = JSON.stringify(asks);
  const [reads, setReads] = useState<{ readonly key: string; readonly reads: ReadonlyMap<string, RepoRead> }>({ key: "", reads: new Map() });
  const seq = floor?.seq;
  useEffect(() => {
    if (bridge === undefined) return undefined;
    let live = true;
    const parsed = JSON.parse(key) as [string, string[]][];
    void hostRepos().then((home) => {
      for (const [repo, names] of parsed) {
        const dir = home === undefined ? undefined : repoDir(home, repo);
        const put = (read: RepoRead): void => {
          if (live) setReads((r) => ({ key, reads: new Map(r.key === key ? r.reads : []).set(repo, read) }));
        };
        if (dir === undefined) {
          put({ kind: "unread", why: repo === "" ? "These tasks record no repository." : "Where the repos folder is could not be read." });
          continue;
        }
        if (names.length === 0) continue;
        void bridge.branches(dir, names, false).then((r) => {
          if (!r.ok) put({ kind: "unread", why: r.error });
          else if (r.value.state === "read") put({ kind: "read", trunk: r.value.trunk?.name ?? null, facts: new Map(r.value.branches.map((b) => [b.name, b])) });
          else put({ kind: "unread", why: r.value.state === "error" ? r.value.message : `${repo} is not a checkout in the repos folder` });
        });
      }
    });
    return () => {
      live = false;
    };
    // The floor's seq is a dependency on purpose: a moved floor asks again, answered from main's
    // cache unless a ref moved.
  }, [bridge, key, seq]);
  if (bridge === undefined) return undefined;
  const out = new Map<string, RepoRead>(reads.key === key ? reads.reads : []);
  for (const [repo] of asks) if (!out.has(repo)) out.set(repo, { kind: "reading" });
  return out;
}

/** A repository's trunk strip, under its lanes: pull requests into trunk, and what landed straight on it in 24 h. */
function TrunkStripView({ repo, read, onOpen }: { readonly repo: RepoFloor; readonly read: RepoRead | undefined; readonly onOpen: (uid: string) => void }): React.JSX.Element | null {
  const strip = trunkStrip(repo, read);
  if (read === undefined) return null;
  const trunk = strip.trunk ?? "trunk";
  return (
    <section className="floor-trunk-strip" aria-label={`Trunk of ${repo.repo}`}>
      <h4 className="floor-trunk-head">
        <Explained text={EXPLAIN.floor.trunkStrip(repo.repo, trunk)}>
          <span className="floor-repo-name">{repo.repo}</span> · <code>{trunk}</code>
        </Explained>
      </h4>
      {strip.unread !== null ? (
        <p className="muted floor-trunk-line">
          <Explained text={EXPLAIN.floor.unread(strip.unread)}>{read.kind === "reading" ? "reading its branches…" : "its branches could not be read"}</Explained>
        </p>
      ) : (
        <>
          <p className="floor-trunk-line">
            <Explained text={EXPLAIN.floor.prsInto(trunk)}>{`Pull requests into ${trunk}`}</Explained>
            {": "}
            {strip.prs.length === 0 ? (
              <span className="muted">none open from these staging branches</span>
            ) : (
              strip.prs.map((p, i) => (
                <span key={p.branch} className="floor-trunk-pr" data-state={p.state}>
                  {i > 0 && " · "}
                  <code>{p.branch}</code>{" "}
                  <Explained text={EXPLAIN.work.prState(p.state)}>{`PR #${p.number}${p.state === "unknown" ? "" : ` ${p.state}`}`}</Explained>
                </span>
              ))
            )}
          </p>
          <details className="floor-trunk-line floor-trunk-reached">
            <summary>
              <Explained text={EXPLAIN.floor.reached(trunk)}>{`Landed straight on ${trunk} in 24 h: ${strip.reached?.count ?? 0}`}</Explained>
            </summary>
            {strip.reached !== null && (
              <ul className="floor-landed-list">
                {strip.reached.recent.map((t) => (
                  <li key={t.uid}>
                    <button type="button" className="link" onClick={() => onOpen(t.uid)}>
                      {t.title}
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </details>
        </>
      )}
    </section>
  );
}

/**
 * A fold, closed by default: opened when it comes to hold the selected task (`reveal`), and otherwise
 * left as the operator set it — a selection moving elsewhere never closes a fold they opened.
 */
function Fold({ className, label, reveal, summary, children }: { readonly className: string; readonly label: string; readonly reveal: boolean; readonly summary: React.ReactNode; readonly children: React.ReactNode }): React.JSX.Element {
  const [kept, setKept] = useState<FoldState>({ open: reveal, revealed: reveal });
  // Adjusted while rendering, so no frame draws it closed once the selection moved into it.
  const state = foldFollows(kept, reveal);
  if (state !== kept) setKept(state);
  return (
    <details className={className} aria-label={label} open={state.open} onToggle={(e) => {
      const open = e.currentTarget.open;
      setKept((k) => (k.open === open ? k : { ...k, open }));
    }}>
      <summary className="floor-loose-head">{summary}</summary>
      {children}
    </details>
  );
}

/** What a loose section shares: the time, how to open a card, the repository's read, and compactness. */
interface CardsCtx {
  readonly now: number;
  readonly onOpen: (uid: string) => void;
  readonly read: RepoRead | undefined;
  readonly compact: boolean;
}

/**
 * A section of cards outside every lane: not on a branch yet, or released without finishing. `fold`
 * draws it as a closed fold (released work: nobody is moving it), opened only while it holds the
 * selected task.
 */
function Loose({ label, kind, cards, ctx, fold = false, selected }: { readonly label: string; readonly kind: "unbranched" | "released"; readonly cards: readonly FloorCard[]; readonly ctx: CardsCtx; readonly fold?: boolean; readonly selected?: string | undefined }): React.JSX.Element | null {
  if (cards.length === 0) return null;
  const head = (
    <>
      <Explained text={EXPLAIN.floor[kind]}>{label}</Explained> <span className="muted">{cards.length}</span>
    </>
  );
  const list = (
    <ul className="floor-cards">
      {cards.map((c) => (
        <CardView key={c.uid} card={c} now={ctx.now} onOpen={ctx.onOpen} read={ctx.read} compact={ctx.compact} />
      ))}
    </ul>
  );
  if (fold)
    return (
      <Fold className="floor-loose floor-fold" label={label} reveal={selected !== undefined && cards.some((c) => c.uid === selected)} summary={head}>
        {list}
      </Fold>
    );
  return (
    <section className="floor-loose" aria-label={label}>
      <h4 className="floor-loose-head">{head}</h4>
      {list}
    </section>
  );
}

/** The Now strip's line for one item. */
function NowLine({ item, now, onOpen, onRequest }: { readonly item: NowItem; readonly now: number; readonly onOpen: (uid: string) => void; readonly onRequest: ((id: string) => void) | undefined }): React.JSX.Element {
  if (item.kind === "request")
    return (
      <li className="floor-now-item" data-kind="request">
        <Explained text={EXPLAIN.floor.nowRequest}>waiting on you</Explained>
        {": "}
        {onRequest === undefined ? (
          requestWords(item.request)
        ) : (
          <button type="button" className="link" onClick={() => onRequest(item.request.id)}>
            {requestWords(item.request)}
          </button>
        )}
      </li>
    );
  const { worker: w, card, repo, lane } = item;
  const where = [repo, lane ?? "not on a branch yet"].filter((p) => p !== "").join(" · ");
  return (
    <li className="floor-now-item" data-kind="worker" data-verdict={w.verdict}>
      <Explained text={EXPLAIN.floor.worker(w.session_name, w.verdict, w.basis)}>{workerWords(w, now)}</Explained>
      {" — "}
      <button type="button" className="link floor-now-title" onClick={() => onOpen(card.uid)}>
        {card.title}
      </button>{" "}
      <span className="muted">{where}</span>
    </li>
  );
}

/** The Now strip, above every repository: who is moving a task now, and what waits for you. */
function NowStrip({ items, now, onOpen, onRequest }: { readonly items: readonly NowItem[]; readonly now: number; readonly onOpen: (uid: string) => void; readonly onRequest: ((id: string) => void) | undefined }): React.JSX.Element {
  return (
    <section className="floor-now" aria-label="Now">
      <h3 className="floor-now-head">
        <Explained text={EXPLAIN.floor.now}>Now</Explained>
      </h3>
      {items.length === 0 ? (
        <p className="muted floor-now-empty">
          <Explained text={EXPLAIN.floor.nowEmpty}>Nothing is running right now.</Explained>
        </p>
      ) : (
        <ul className="floor-now-list">
          {items.map((it) => (
            <NowLine key={it.kind === "request" ? `r:${it.request.id}` : `w:${it.card.uid}`} item={it} now={now} onOpen={onOpen} onRequest={onRequest} />
          ))}
        </ul>
      )}
    </section>
  );
}

/**
 * A repository's retired branches: staging branches git said share no history with trunk. Folded
 * by default, each named with how many open tasks still land on it, never drawn as a lane.
 */
function Retired({ retired, onOpen }: { readonly retired: RepoFloor["retired"]; readonly onOpen: (uid: string) => void }): React.JSX.Element | null {
  if (retired.length === 0) return null;
  return (
    <details className="floor-loose floor-retired" aria-label="Retired branches">
      <summary className="floor-loose-head">
        <Explained text={EXPLAIN.floor.retired}>Retired branches</Explained> <span className="muted">{retired.length}</span>
      </summary>
      <ul className="floor-retired-list">
        {retired.map((b) => (
          <li key={b.branch}>
            <details>
              <summary>
                <Explained text={EXPLAIN.floor.retiredBranch(b.branch, new Date(b.read_at_ms).toLocaleString())}>
                  <span className="floor-retired-name">{b.branch}</span>
                </Explained>{" "}
                <span className="muted">
                  · {b.open.length} open {b.open.length === 1 ? "task" : "tasks"} still {b.open.length === 1 ? "lands" : "land"} on it
                </span>
              </summary>
              <ul className="floor-landed-list">
                {b.open.map((t) => (
                  <li key={t.uid}>
                    <button type="button" className="link" onClick={() => onOpen(t.uid)}>
                      {t.title}
                    </button>
                  </li>
                ))}
              </ul>
            </details>
          </li>
        ))}
      </ul>
    </details>
  );
}

/**
 * One repository: its live lanes, its trunk strip, its live loose cards, "Released without finishing"
 * folded, one "Older than 3 days" fold for what nobody moved in three days, then its retired branches.
 */
function RepoSection({
  repo,
  read,
  now,
  onOpen,
  compact,
  pending,
  selected,
}: {
  readonly repo: RepoFloor;
  readonly read: RepoRead | undefined;
  readonly now: number;
  readonly onOpen: (uid: string) => void;
  readonly compact: boolean;
  readonly pending: ReadonlySet<string>;
  readonly selected: string | undefined;
}): React.JSX.Element {
  const { lanes, retired } = retiredByRead(repo, read, now, pending);
  const split = splitOlder({ lanes, unbranched: repo.unbranched, released: repo.released }, now, pending);
  const older = split.older;
  const olderCount = older.lanes.length + older.unbranched.length + older.released.length;
  const ctx: CardsCtx = { now, onOpen, read, compact };
  const olderHolds = selected !== undefined && (older.lanes.some((l) => laneCardUids(l).includes(selected)) || [...older.unbranched, ...older.released].some((c) => c.uid === selected));
  return (
    <section className="floor-repo" aria-label={`Repository ${repo.repo}`}>
      <h3 className="floor-trunk">
        <Explained text={EXPLAIN.floor.trunk(repo.repo)}>
          <span className="floor-repo-name">{repo.repo === "" ? "no repository" : repo.repo}</span>
        </Explained>
      </h3>
      {split.live.lanes.map((l) => (
        <Lane key={l.branch} lane={l} read={read} now={now} onOpen={onOpen} compact={compact} />
      ))}
      {split.live.lanes.length > 0 && <TrunkStripView repo={{ ...repo, lanes }} read={read} onOpen={onOpen} />}
      <Loose label="Not on a branch yet" kind="unbranched" cards={split.live.unbranched} ctx={ctx} />
      <Loose label="Released without finishing" kind="released" cards={split.live.released} ctx={ctx} fold selected={selected} />
      {olderCount > 0 && (
        <Fold
          className="floor-loose floor-fold floor-older"
          label="Older than 3 days"
          reveal={olderHolds}
          summary={
            <>
              <Explained text={EXPLAIN.floor.older}>Older than 3 days</Explained> <span className="muted">{olderWords(older)}</span>
            </>
          }
        >
          {older.lanes.map((l) => (
            <Lane key={l.branch} lane={l} read={read} now={now} onOpen={onOpen} compact={compact} />
          ))}
          {/* With no live lane the trunk strip says nothing current: it goes with the history. */}
          {split.live.lanes.length === 0 && older.lanes.length > 0 && <TrunkStripView repo={{ ...repo, lanes }} read={read} onOpen={onOpen} />}
          <Loose label="Not on a branch yet" kind="unbranched" cards={older.unbranched} ctx={ctx} />
          <Loose label="Released without finishing" kind="released" cards={older.released} ctx={ctx} />
        </Fold>
      )}
      <Retired retired={retired} onOpen={onOpen} />
    </section>
  );
}

/**
 * The floor itself, from a reading: the Now strip, then one section per repository, those with an
 * agent moving a task first and "no repository" last.
 */
export function FloorView({
  floor,
  reads,
  onOpen,
  emptyText,
  requests = [],
  onRequest,
  selected,
  compact = false,
}: {
  readonly floor: Floor;
  /** What each repository's git says of its lanes; `undefined` draws no git facts (no window). */
  readonly reads?: ReadonlyMap<string, RepoRead> | undefined;
  readonly onOpen: (uid: string) => void;
  readonly emptyText: string;
  /** The session's open run requests: those waiting on you join the Now strip. */
  readonly requests?: readonly ExecView[];
  /** Open a run request for review. */
  readonly onRequest?: ((id: string) => void) | undefined;
  /** The task whose detail is open: a fold that holds it is drawn open. */
  readonly selected?: string | undefined;
  /** Each card on one line. */
  readonly compact?: boolean;
}): React.JSX.Element {
  const now = floor.now_ms;
  const items = nowItems(floor, requests);
  if (floorEmpty(floor) && items.length === 0)
    return (
      <p className="muted plan-hint floor-empty">
        <Sprite kind="empty" />
        {emptyText}
      </p>
    );
  const pending = pendingBranches(requests);
  return (
    <div className="work-floor" data-compact={compact || undefined}>
      <NowStrip items={items} now={now} onOpen={onOpen} onRequest={onRequest} />
      {reposInOrder(floor).map((r) => (
        <RepoSection key={r.repo} repo={r} read={reads?.get(r.repo)} now={now} onOpen={onOpen} compact={compact} pending={pending} selected={selected} />
      ))}
    </div>
  );
}

/**
 * The floor `ask` names, read live, or `given` (a render with no window). `emptyText` is what an empty
 * floor says.
 */
export function WorkFloor({
  ask,
  given,
  onOpen,
  emptyText,
  requests,
  onRequest,
  selected,
}: {
  readonly ask: FloorAsk;
  readonly given?: Floor;
  readonly onOpen: (uid: string) => void;
  readonly emptyText: string;
  /** The session's open run requests (a session's Work sub-tab); none on the Tasks tab. */
  readonly requests?: readonly ExecView[];
  readonly onRequest?: ((id: string) => void) | undefined;
  readonly selected?: string | undefined;
}): React.JSX.Element {
  const [compact] = useCompact();
  const live = useFloor(ask);
  const read: FloorRead = given === undefined ? live : { kind: "read", floor: given };
  const reads = useRepoReads(read.kind === "read" ? read.floor : undefined);
  const busy = read.kind === "read" || read.kind === "failed" ? read.busy : undefined;
  return (
    <div className="floor-pane">
      {busy !== undefined && (
        <p className="muted floor-busy" role="status">
          <Explained text={EXPLAIN.floor.busy(Math.round(busy / 1000))}>jkb is busy: reading less often</Explained>
        </p>
      )}
      {read.kind === "reading" ? (
        <p className="muted plan-hint">Reading the floor…</p>
      ) : read.kind === "unavailable" ? (
        <p className="muted plan-hint">The floor is read by the app&apos;s window, and there is none here.</p>
      ) : read.kind === "failed" ? (
        <p className="muted plan-hint">Cannot read the floor: {read.message}</p>
      ) : (
        <FloorView floor={read.floor} reads={reads} onOpen={onOpen} emptyText={emptyText} {...(requests === undefined ? {} : { requests })} onRequest={onRequest} selected={selected} compact={compact} />
      )}
    </div>
  );
}
