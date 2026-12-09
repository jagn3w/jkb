import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";

import type { ExecView } from "@jkb/core";

import { OPENED_KEY, parseOpened, unseenFailure, withOpened, type Opened } from "./opened";
import { history, historyFull, listAll } from "./queue";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/**
 * The run requests every tab reads, one read for the window (the Executions design, as the Sessions
 * workspace shows it): the requests still waiting or running, in every session, and the newest that
 * ended — what the chips, the side panel and the tab's dot are drawn from.
 */
export interface Requests {
  /** Pending and running, every session's, oldest first; `undefined` until first read. */
  readonly open: readonly ExecView[] | undefined;
  /** The newest requests that ended, every session's. */
  readonly ended: readonly ExecView[];
  /** More were waiting than one read takes: the oldest are shown. */
  readonly openCut: boolean;
  /** Why the last read failed, if it did. */
  readonly failed: string | undefined;
  /** Why live updates are off, if they are. */
  readonly feed: string | undefined;
  /** Bumped on every change the feed announces: a session's own history re-reads on it. */
  readonly version: number;
  /** Read again now. */
  reload(): void;
  /** Whether `v` is a failure the operator has not opened. */
  unseen(v: ExecView): boolean;
  /** The operator opened `id`'s output: its failure dot goes. */
  markOpened(id: string): void;
  /** The sessions with a failure the operator has not opened, among the newest that ended. */
  readonly unseenSessions: ReadonlySet<string>;
  /** The sessions with a request waiting on the operator. */
  readonly pendingSessions: ReadonlyMap<string, number>;
}

const RequestsContext = createContext<Requests>({
  open: undefined,
  ended: [],
  openCut: false,
  failed: undefined,
  feed: undefined,
  version: 0,
  reload: () => undefined,
  unseen: () => false,
  markOpened: () => undefined,
  unseenSessions: new Set(),
  pendingSessions: new Map(),
});

export function useRequests(): Requests {
  return useContext(RequestsContext);
}

function loadOpened(): Opened {
  try {
    const now = Date.now();
    const o = parseOpened(window.localStorage.getItem(OPENED_KEY), now);
    // A fresh record is kept at once, so its `since` is the first start's, not the first click's.
    window.localStorage.setItem(OPENED_KEY, JSON.stringify(o));
    return o;
  } catch {
    return { since: Date.now(), ids: [] };
  }
}

/**
 * Live by subscription, never a poll: main's group on `exec/requests` says when a request was made
 * or moved, and the lists are read again.
 */
export function RequestsProvider({ children }: { readonly children: React.ReactNode }): React.JSX.Element {
  const [open, setOpen] = useState<readonly ExecView[] | undefined>(undefined);
  const [ended, setEnded] = useState<readonly ExecView[]>([]);
  const [openCut, setOpenCut] = useState(false);
  const [failed, setFailed] = useState<string | undefined>(undefined);
  const [feed, setFeed] = useState<string | undefined>(undefined);
  const [version, setVersion] = useState(0);
  // Read in an effect: the bridge and storage are never reached during render.
  const [opened, setOpened] = useState<Opened>({ since: Number.POSITIVE_INFINITY, ids: [] });
  const reads = useRef(0);

  const reload = useCallback(async () => {
    const mine = ++reads.current;
    const [pending, running, all] = await Promise.all([
      listAll(op, "pending"),
      listAll(op, "running"),
      listAll(op, undefined, { newest: true, enough: historyFull }),
    ]);
    if (mine !== reads.current) return;
    if (!pending.ok || !running.ok || !all.ok) {
      const e = !pending.ok ? pending.error : !running.ok ? running.error : !all.ok ? all.error : undefined;
      setFailed(e?.message ?? "could not read the run requests");
      return;
    }
    setFailed(undefined);
    setOpen([...pending.value.requests, ...running.value.requests]);
    setOpenCut(pending.value.cut || running.value.cut);
    setEnded(history(all.value.requests));
    setVersion((n) => n + 1);
  }, []);

  useEffect(() => {
    setOpened(loadOpened());
    let live = true;
    const off = window.jkb.exec.onEvent((event) => {
      if (event.kind === "changed" || event.kind === "gap") void reload();
      if (event.kind === "error") setFeed(event.message);
      if (event.kind === "live" || event.kind === "gap") setFeed(undefined);
    });
    // Read after the group is on the topic, so no change falls between the read and the feed.
    void window.jkb.exec.subscribe().then((joined) => {
      if (!live) return;
      if (!joined.ok) setFeed(`live updates are off: ${joined.error.message}`);
      void reload();
    });
    return () => {
      live = false;
      off();
      window.jkb.exec.unsubscribe();
    };
  }, [reload]);

  const markOpened = useCallback((id: string) => {
    setOpened((o) => {
      const next = withOpened(o, id);
      if (next !== o) {
        try {
          window.localStorage.setItem(OPENED_KEY, JSON.stringify(next));
        } catch {
          // Storage unavailable: the dot goes for this window's life only.
        }
      }
      return next;
    });
  }, []);

  const value = useMemo<Requests>(() => {
    const unseen = (v: ExecView): boolean => unseenFailure(opened, v);
    const pendingSessions = new Map<string, number>();
    for (const v of open ?? []) if (v.state === "pending") pendingSessions.set(v.session, (pendingSessions.get(v.session) ?? 0) + 1);
    return {
      open,
      ended,
      openCut,
      failed,
      feed,
      version,
      reload: () => void reload(),
      unseen,
      markOpened,
      unseenSessions: new Set(ended.filter(unseen).map((v) => v.session)),
      pendingSessions,
    };
  }, [open, ended, openCut, failed, feed, version, reload, opened, markOpened]);

  return <RequestsContext.Provider value={value}>{children}</RequestsContext.Provider>;
}
