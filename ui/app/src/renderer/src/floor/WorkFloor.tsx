//! The Work floor: what is happening now, by repository and staging branch. A lane per staging
//! branch, its open tasks by stage, the agents on each card with what they are doing, and finished
//! work as a count. Read by main's one fetcher for the window (`window.jkb.floor`), never here.

import { useEffect, useState } from "react";

import type { Floor, FloorAsk, FloorCard, RepoFloor } from "@jkb/core";

import { EXPLAIN } from "../explain";
import { Explained } from "../Explained";
import { floorEmpty, lanesInOrder } from "./floor";
import { CardView, Lane } from "./Lane";
import { Sprite } from "./Sprite";
import { branchesToRead, repoDir, trunkStrip, type RepoRead } from "./trunk";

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

/** A section of cards outside every lane: not on a branch yet, or released without finishing. */
function Loose({ label, kind, cards, now, onOpen }: { readonly label: string; readonly kind: "unbranched" | "released"; readonly cards: readonly FloorCard[]; readonly now: number; readonly onOpen: (uid: string) => void }): React.JSX.Element | null {
  if (cards.length === 0) return null;
  return (
    <section className="floor-loose" aria-label={label}>
      <h4 className="floor-loose-head">
        <Explained text={EXPLAIN.floor[kind]}>{label}</Explained> <span className="muted">{cards.length}</span>
      </h4>
      <ul className="floor-cards">
        {cards.map((c) => (
          <CardView key={c.uid} card={c} now={now} onOpen={onOpen} />
        ))}
      </ul>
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

/** The floor itself, from a reading: one section per repository, its trunk strip, then its lanes. */
export function FloorView({
  floor,
  reads,
  onOpen,
  emptyText,
}: {
  readonly floor: Floor;
  /** What each repository's git says of its lanes; `undefined` draws no git facts (no window). */
  readonly reads?: ReadonlyMap<string, RepoRead> | undefined;
  readonly onOpen: (uid: string) => void;
  readonly emptyText: string;
}): React.JSX.Element {
  const now = floor.now_ms;
  if (floorEmpty(floor))
    return (
      <p className="muted plan-hint floor-empty">
        <Sprite kind="empty" />
        {emptyText}
      </p>
    );
  return (
    <div className="work-floor">
      {floor.repos.map((r) => (
        <section key={r.repo} className="floor-repo" aria-label={`Repository ${r.repo}`}>
          <h3 className="floor-trunk">
            <Explained text={EXPLAIN.floor.trunk(r.repo)}>
              <span className="floor-repo-name">{r.repo === "" ? "no repository" : r.repo}</span>
            </Explained>
          </h3>
          {lanesInOrder(r).map((l) => (
            <Lane key={l.branch} lane={l} read={reads?.get(r.repo)} now={now} onOpen={onOpen} />
          ))}
          {r.lanes.length > 0 && <TrunkStripView repo={r} read={reads?.get(r.repo)} onOpen={onOpen} />}
          <Loose label="Not on a branch yet" kind="unbranched" cards={r.unbranched} now={now} onOpen={onOpen} />
          <Loose label="Released without finishing" kind="released" cards={r.released} now={now} onOpen={onOpen} />
          <Retired retired={r.retired} onOpen={onOpen} />
        </section>
      ))}
    </div>
  );
}

/**
 * The floor `ask` names, read live, or `given` (a render with no window). `emptyText` is what an empty
 * floor says.
 */
export function WorkFloor({ ask, given, onOpen, emptyText }: { readonly ask: FloorAsk; readonly given?: Floor; readonly onOpen: (uid: string) => void; readonly emptyText: string }): React.JSX.Element {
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
        <FloorView floor={read.floor} reads={reads} onOpen={onOpen} emptyText={emptyText} />
      )}
    </div>
  );
}
