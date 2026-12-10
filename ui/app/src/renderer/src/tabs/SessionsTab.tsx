import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import {
  decodeSessionSummaries,
  joinSessions,
  nameSource,
  sessionRenameOp,
  sessionSummaryOp,
  type ExecView,
  type GitPlace,
  type RowLink,
  type SessionCard,
  type SessionHint,
  type SessionRow,
} from "@jkb/core";

import { NeedsRail, OutputView, ReviewRun } from "../executions/RequestsPane";
import { useRequests } from "../executions/RequestsProvider";
import { afterDecline, afterRun, reviewKey, reviewTarget } from "../executions/review";
import { SessionHistoryPanel, TimelinePane, useHistoryJump } from "../executions/TimelinePane";
import { Explained } from "../executions/historyExplain";
import { useNavigation } from "../navigation";
import { ConfirmEnd } from "../ConfirmEnd";
import { AgentsRules } from "../sessions/AgentsRules";
import { activityWords, appHolds, endConfirm, recordEnd, withAppEnded, type AppEnded } from "../sessions/end";
import { MAX_PAGES, loadHolders, loadPrompts, promptName, type Holders, type Prompts } from "../sessions/data";
import { useJump } from "../sessions/jump";
import { useNeedsInput } from "../sessions/NeedsInputProvider";
import { owningTerminals } from "../sessions/resume";
import { containerPathOf } from "../../../shared/terminal";
import { checkAgain, registryReread } from "../sessions/sweep";
import { TerminalArea } from "../sessions/TerminalArea";
import { WorkPage } from "../sessions/WorkPage";
import {
  SUB_TABS,
  SUB_TAB_LABEL,
  badgeWords,
  branchWords,
  EMPTY_VIEW,
  afterSessionAsk,
  afterTimelineAsk,
  pageOf,
  railOf,
  sessionPlace,
  subTabBadges,
  subTabFor,
  subTabOf,
  withSubTab,
  type Badge,
  type PageView,
  type Rail,
  type SubTab,
} from "../sessions/work";
import { mayBeLive, type TerminalEntry } from "../terminal/state";
import { TerminalPane } from "../terminal/TerminalPane";
import { useTerminals } from "../terminal/TerminalProvider";
import {
  directoryGone,
  distinctNames,
  endedGroups,
  endedWhy,
  inkOf,
  matchesSearch,
  nameOf,
  needOf,
  needWords,
  paneStep,
  roleSummary,
  stripOf,
  whatItDid,
} from "../sessions/workspace";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

type Loaded<T> = { readonly kind: "loading" } | { readonly kind: "loaded"; readonly value: T } | { readonly kind: "failed"; readonly message: string };

/** The session last picked, a per-window convenience (D53.1). */
const SELECTED_KEY = "jkb.app.sessions.selected";

/** What a session's directory says, read from git's files by main: its checkout, or why not. */
type PlaceRead = { readonly ok: true; readonly place: GitPlace } | { readonly ok: false; readonly gone: boolean };

/** What floats over the session's page, never resizing the terminal: a request's review, or a run's output. */
type Overlay =
  /** `held`: the request as the review last acted on it, shown once it has left the open list. */
  { readonly kind: "review"; readonly id: string; readonly held?: ExecView } | { readonly kind: "output"; readonly id: string };


const clock = (ms: number): string => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

/** What the page's derived words mean, said once. */
const EXPLAIN = {
  need: "How many things in this session wait on you now: run requests to review, tasks whose next step only you can take, and failed runs you have not opened. They are listed beside the terminal.",
  branches: "This session's checkout was not read, and its tasks are on these branches. One of them is not the session's branch: a coordinator's tasks land one after another.",
} as const;

/**
 * The Sessions tab: the session workspace (the Sessions tab design; the Executions tab folded in here
 * on 2026-12-09). A one-row **strip** of chips picks the session, live ones in start order, each
 * named by its work, with the red dot when it needs the operator; *More sessions* floats over the
 * terminal with every other session, ended ones of the last 7 days grouped by day.
 *
 * A selected session is a **page of sub-tabs** ("A session is a page of sub-tabs, and a rail keeps
 * what needs you beside the terminal"): one fixed header line naming it, its role, its branch and how
 * many things need the operator, with the `⋯` menu; under it the sub-tab row, **Terminal · Work ·
 * History · Agents & rules**, each with a count or dot when something there is new or waiting. The
 * terminal pane is mounted under every sub-tab and covered by the others, never unmounted or
 * resized: its size depends on the window alone. Beside it a fixed-width **needs-you rail** holds
 * only what needs the operator now, and keeps its width when it holds nothing. Each session
 * remembers its sub-tab in the window; a jump to a session's task, run or event opens the sub-tab
 * that shows it, through `navigation.ts`, recorded for *Back*. Overlays — a request's review, a run's
 * output — float over the page and never resize the terminal. Nothing takes keyboard focus on its
 * own: a new request or a state change only moves a dot.
 *
 * The registry is re-read on Refresh and whenever a notification moves, as before; the requests are
 * live by `exec/requests` (`RequestsProvider`).
 */
export function SessionsTab(): React.JSX.Element {
  const needs = useNeedsInput();
  const requests = useRequests();
  const nav = useNavigation();
  const terminals = useTerminals();
  const shown = nav.active === "sessions";
  /** A pane terminal no registry row names (*Contribute*), picked from its own chip. */
  const [termPick, setTermPick] = useState<number | undefined>(undefined);
  const [pages, setPages] = useState(MAX_PAGES);
  const [listing, setListing] = useState<Loaded<Holders>>({ kind: "loading" });
  const [prompts, setPrompts] = useState<Loaded<Prompts>>({ kind: "loading" });
  const [places, setPlaces] = useState<ReadonlyMap<string, PlaceRead>>(new Map());
  const [cards, setCards] = useState<ReadonlyMap<string, SessionCard>>(new Map());
  const [selected, setSelected] = useState<string | undefined>(undefined);
  const [pinned, setPinned] = useState<readonly string[]>([]);
  /** Each session's sub-tab, in this window. */
  /**
   * Each session's sub-tab, the task each one's Work shows, and the timeline History shows: one
   * state, moved only by `work.ts`'s pure steps (`afterSessionAsk`, `afterTimelineAsk`).
   */
  const [view, setView] = useState<PageView>(EMPTY_VIEW);
  const { subs, tasks: workTasks, other } = view;
  const [overlay, setOverlay] = useState<Overlay | undefined>(undefined);
  const [more, setMore] = useState(false);
  /** The sessions this window ended, shown ended at once (`withAppEnded`). */
  const [appEnded, setAppEnded] = useState<AppEnded>(new Map());
  /** The session whose *End session…* is asking: its terminal, and the confirm's words. */
  const [ending, setEnding] = useState<{ readonly session: string; readonly key: number; readonly title: string; readonly detail: string; readonly keep: string; readonly end: string } | undefined>(undefined);
  /** What an end left to say: it was not confirmed, or the registry was not told. */
  const [endNotice, setEndNotice] = useState<string | undefined>(undefined);
  const generation = useRef(0);
  const promptGeneration = useRef(0);
  const summaryGeneration = useRef(0);

  useEffect(() => {
    try {
      const s = window.localStorage.getItem(SELECTED_KEY);
      if (s !== null) setSelected(s);
    } catch {
      // Storage unavailable: the first live session is picked.
    }
  }, []);
  // The pane's terminals, as the strip offers them.
  const paneTerminals = useMemo(() => terminals.state.entries.filter((e) => e.placement === "pane"), [terminals.state.entries]);
  const paneRef = useRef(paneTerminals);
  paneRef.current = paneTerminals;
  const selectTerminal = terminals.select;
  /**
   * The person picks a session: it is shown, on the sub-tab it was left on, and the pane terminal
   * running it (if the app runs it) comes forward in the pane and takes the focus. Nothing else moves
   * the focus.
   */
  const pick = useCallback(
    (session: string) => {
      setSelected(session);
      setTermPick(undefined);
      setView((v) => (v.other === undefined ? v : { ...v, other: undefined }));
      const owner = paneRef.current.find((e) => e.spec.sessionUuid === session && (e.status.kind === "starting" || e.status.kind === "running"));
      if (owner !== undefined) selectTerminal(owner.key);
      setOverlay(undefined);
      try {
        window.localStorage.setItem(SELECTED_KEY, session);
      } catch {
        // Storage unavailable: kept for this window only.
      }
    },
    [selectTerminal],
  );

  const load = useCallback(async () => {
    const mine = ++generation.current;
    setListing((l) => (l.kind === "loaded" ? l : { kind: "loading" }));
    const answer = await loadHolders(op, true, pages);
    if (mine === generation.current) {
      setListing(answer.ok ? { kind: "loaded", value: answer.value } : { kind: "failed", message: answer.error.message });
    }
    return answer;
  }, [pages]);
  // Each sweep main runs when the container comes up (at app start, later, or after a rebuild): re-read
  // once it is done, so a session it proved ended shows Ended with *Resume here* without anyone asking.
  useEffect(() => window.jkb.sessions.onSwept(() => void load()), [load]);
  /** *Check again*, from *Live elsewhere*: the sweep, then a re-read; what to say if it is not Ended. */
  const checkSession = useCallback(
    async (session: string): Promise<string | undefined> =>
      (await checkAgain(session, () => window.jkb.sessions.sweep(), load, registryReread(session))).notice,
    [load],
  );
  const loadDesignPrompts = useCallback(async () => {
    const mine = ++promptGeneration.current;
    const answer = await loadPrompts(op);
    if (mine !== promptGeneration.current) return;
    setPrompts(answer.ok ? { kind: "loaded", value: answer.value } : { kind: "failed", message: answer.error.message });
  }, []);
  // Read again when a notification moves: a session that just asked for something, or was answered,
  // has news in the registry too.
  useEffect(() => {
    void load();
    void loadDesignPrompts();
  }, [needs.records, load, loadDesignPrompts]);

  const rows = useMemo(
    () =>
      withAppEnded(
        joinSessions(listing.kind === "loaded" ? listing.value.holders : [], needs.records, {
          prompts: prompts.kind === "loaded" ? prompts.value.prompts : [],
          ended: true,
        }),
        appEnded,
      ),
    [listing, needs.records, prompts, appEnded],
  );
  const now = Date.now();
  // A live session not seen for 7 days leaves the strip for *More sessions*' "Not seen since" (`isStale`),
  // judged as of the render that read the listing, like the ended groups below.
  const { strip, more: liveMore, stale } = useMemo(() => stripOf(rows, pinned, selected, Date.now()), [rows, pinned, selected]);
  // A session the app just launched may not be in the registry yet: its terminal stands for it.
  const launched = selected === undefined ? undefined : paneTerminals.find((e) => e.spec.sessionUuid === selected);
  const row =
    termPick !== undefined
      ? undefined
      : (rows.find((r) => r.session === selected) ?? (launched === undefined ? undefined : launchedRow(launched)) ?? strip[0]);
  // A pane terminal the strip has no session chip for: a Contribute, or a launch not yet listed.
  const terminalChips = paneTerminals.filter(
    (e) => e.spec.sessionUuid === undefined || (!strip.some((r) => r.session === e.spec.sessionUuid) && e.spec.sessionUuid !== row?.session),
  );

  // The pane and the selection, as ONE decision (`paneStep`): a launch elsewhere (Play, Discuss,
  // Contribute) selects its terminal in the pane, and the strip follows; only when the pane did not
  // move and the selected session is Here in another terminal (a re-attach relaunched it with
  // `focus: false`) is its terminal brought forward, taking no focus. Two effects each deciding one
  // half selected each other back and forth forever when one batch relaunched one session and opened
  // another.
  const paneSeen = useRef<number | undefined>(undefined);
  const ownerKey = row === undefined ? undefined : owningTerminals(terminals.state.entries).get(row.session)?.key;
  useEffect(() => {
    const key = terminals.state.pane;
    const seen = paneSeen.current;
    const step = paneStep(seen, key, ownerKey, seen !== undefined && !paneRef.current.some((e) => e.key === seen));
    if (step.kind === "bring") selectTerminal(step.key, { focus: false });
    if (step.kind === "stay") {
      // The terminal it showed closed: the session stays selected (now Ended); a picked terminal
      // that closed gives way to the selected session.
      paneSeen.current = key;
      setTermPick((t) => (t === seen ? undefined : t));
      return;
    }
    if (step.kind !== "follow") return;
    paneSeen.current = key;
    const entry = paneRef.current.find((e) => e.key === key);
    if (entry === undefined) return;
    if (entry.spec.sessionUuid === undefined) {
      setTermPick(entry.key);
      return;
    }
    setTermPick(undefined);
    setSelected(entry.spec.sessionUuid);
  }, [terminals.state.pane, ownerKey, selectTerminal]);
  // Grouped as of when the listing was read: a re-render does not regroup it.
  const ended = useMemo(() => endedGroups(rows, Date.now()), [rows]);

  // The sessions named: the strip's, and the ended ones *More sessions* lists for the last 7 days.
  const named = useMemo(() => {
    const out: SessionRow[] = [...strip, ...liveMore, ...stale, ...ended.groups.flatMap((g) => g.rows)];
    if (row !== undefined && !out.includes(row)) out.push(row);
    return out;
  }, [strip, liveMore, stale, ended, row]);

  // Each named session's checkout, read once per directory: its branch and repo for `session.summary`.
  useEffect(() => {
    const dirs = [...new Set(named.map((r) => r.cwd).filter((c) => c !== "" && !places.has(c)))];
    if (dirs.length === 0) return;
    let live = true;
    void Promise.all(dirs.map(async (cwd) => [cwd, await window.jkb.sessions.place(cwd)] as const)).then((read) => {
      if (!live) return;
      setPlaces((was) => {
        const next = new Map(was);
        for (const [cwd, p] of read) next.set(cwd, p.ok ? { ok: true, place: p.value } : { ok: false, gone: directoryGone(cwd, p.error) });
        return next;
      });
    });
    return () => {
      live = false;
    };
  }, [named, places]);

  // Their names, holds and agents, in one read.
  const summarize = useCallback(async () => {
    const mine = ++summaryGeneration.current;
    const hints: SessionHint[] = named.map((r) => {
      const p = places.get(r.cwd);
      return p?.ok === true
        ? { session: r.session, repo: p.place.repo, ...(p.place.branch === null ? {} : { branch: p.place.branch }) }
        : { session: r.session };
    });
    if (hints.length === 0) return;
    const answer = decodeSessionSummaries(await op(sessionSummaryOp(hints)));
    if (mine !== summaryGeneration.current || !answer.ok) return;
    setCards(new Map(answer.value.map((c) => [c.summary.session, c])));
  }, [named, places]);
  useEffect(() => {
    void summarize();
  }, [summarize, requests.version]);

  // *Rename…*: the operator's name for a session, then the names read again so every surface shows it.
  const rename = useCallback(
    async (session: string, name: string): Promise<string | undefined> => {
      const done = await op(sessionRenameOp(session, name));
      if (!done.ok) return done.error.message;
      await summarize();
      return undefined;
    },
    [summarize],
  );

  const titles = prompts.kind === "loaded" ? prompts.value.titles : new Map<string, string>();
  const names = useMemo(
    () =>
      distinctNames(
        named.map((r) => ({
          session: r.session,
          name: nameOf(r, cards.get(r.session), clock, r.prompt === null ? undefined : promptName(r.prompt, titles)),
          branch: cards.get(r.session)?.branch ?? null,
        })),
      ),
    [named, cards, titles],
  );
  const nameFor = (r: SessionRow): string => names.get(r.session) ?? nameOf(r, cards.get(r.session), clock);

  const shownSession = row?.session;
  const sub: SubTab = subTabOf(subs, shownSession);
  const workTask = shownSession === undefined ? undefined : workTasks.get(shownSession);
  const showSub = useCallback((session: string, tab: SubTab) => setView((v) => ({ ...v, subs: withSubTab(v.subs, session, tab) })), []);

  // Where the tab is, for the top bar's *Back*: the session shown, its sub-tab, and the task or the
  // timeline that sub-tab shows. A session the tab can no longer show (gone from the registry, no
  // terminal running it) is a place that is gone.
  const shownName = row === undefined ? undefined : nameFor(row);
  // The page over the terminal: a sub-tab, or — with no session — a timeline a link asked for.
  const page = pageOf(row !== undefined, sub, other);
  const { here } = nav;
  // Until the registry has been read, nothing is known to be gone.
  const listed = listing.kind === "loaded";
  useEffect(() => {
    const exists = (p: { readonly session?: string }): boolean =>
      p.session === undefined ||
      !listed ||
      rows.some((r) => r.session === p.session) ||
      paneRef.current.some((e) => e.spec.sessionUuid === p.session);
    here(sessionPlace({ session: shownSession, sub, page, task: workTask, other, name: shownName }), exists);
  }, [here, shownSession, shownName, sub, page, workTask, other, rows, listed]);

  // *Back*, and a session another tab (or this tab's rail) asked for: picked, on the sub-tab named.
  const sessionAsked = useRef(0);
  const viewRef = useRef(view);
  viewRef.current = view;
  useEffect(() => {
    const req = nav.sessionRequest;
    if (req === undefined || req.seq === sessionAsked.current) return;
    sessionAsked.current = req.seq;
    pick(req.session);
    setPinned((p) => (p.includes(req.session) ? p : [...p, req.session]));
    // The sub-tab, task and History's timeline are the request's, and no timeline when it names
    // none: *Back* to a session's History shows its own history again.
    setView((v) => afterSessionAsk(v, req));
  }, [nav.sessionRequest, pick]);
  // A timeline link opens the History sub-tab: a session's own history, or a task's or plan's.
  const timelineAsked = useRef(0);
  useEffect(() => {
    const req = nav.timelineRequest;
    if (req === undefined || req.seq === timelineAsked.current) return;
    timelineAsked.current = req.seq;
    const step = afterTimelineAsk(viewRef.current, req, shownSession);
    if (step.pick !== undefined) {
      const session = step.pick;
      pick(session);
      setPinned((p) => (p.includes(session) ? p : [...p, session]));
    }
    setView(step.view);
  }, [nav.timelineRequest, pick, shownSession]);

  useEffect(() => {
    if (overlay === undefined) return;
    const onKey = (e: KeyboardEvent): void => {
      if (e.key === "Escape" && shown) setOverlay(undefined);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [overlay, shown]);

  const refresh = (): void => {
    needs.refresh();
    requests.reload();
    setPlaces(new Map());
    void load();
    void loadDesignPrompts();
  };

  const pendingOf = (session: string): number => requests.pendingSessions.get(session) ?? 0;
  const card = row === undefined ? undefined : cards.get(row.session);
  const sessionRequests: readonly ExecView[] = row === undefined ? [] : (requests.open ?? []).filter((v) => v.session === row.session);
  const { openTask } = useJump(row?.session);
  const historyJump = useHistoryJump();
  const onHistoryJump = (link: RowLink): void => (link.kind === "run" ? setOverlay({ kind: "output", id: link.id }) : historyJump(link));
  // The session's checkout, as main read it from git's files: where *Shell here* opens.
  const place = row === undefined ? undefined : places.get(row.cwd);
  const shellRoot = place?.ok === true ? place.place.root : undefined;
  const shellAt = (root: string): void => {
    const roots = terminals.roots;
    if (roots === undefined) return;
    // `root` is the host's spelling (main read git there); the shell runs in the container. It opens
    // in the Shells tab, a jump recorded for *Back*.
    terminals.open({ target: "container", cwd: containerPathOf(root, roots) ?? roots.containerRepos, argv: [], title: "shell" }, "shells");
  };
  /** *End session…*: the confirm, naming the session and what it is doing; nothing ends until it is answered. */
  const askEnd = (r: SessionRow, key: number): void => {
    setEndNotice(undefined);
    setEnding({ session: r.session, key, ...endConfirm(nameFor(r), activityWords(r, cards.get(r.session), Date.now())) });
  };
  /**
   * The confirm said end: the app's terminal ends the program, and once that is confirmed the end is
   * recorded in the registry (`session.gone` for the holds that terminal ran), so the session shows
   * *Ended* with *Resume here* at once — before the re-read, too (`withAppEnded`).
   */
  const endSession = async (session: string, key: number): Promise<void> => {
    const startedAt = terminals.state.entries.find((e) => e.key === key)?.startedAt ?? Date.now();
    if (!(await terminals.close(key))) {
      setEndNotice("The session's end was not confirmed: it may still be running. Its terminal says why.");
      return;
    }
    // A terminal no registry row names (*Contribute*) has nothing to record.
    if (session === "") return;
    setAppEnded((was) => new Map(was).set(session, Date.now()));
    // Read now, not from the listing on screen: a process registers when it starts, after any read.
    const fresh = await loadHolders(op, true, pages);
    const recorded = fresh.ok ? await recordEnd(op, appHolds(fresh.value.holders, session, startedAt)) : fresh;
    if (!recorded.ok) setEndNotice(`The session ended, but the registry was not told (${recorded.error.message}); it shows ended here only.`);
    void load();
  };
  const reviewed = overlay?.kind === "review" ? reviewTarget(requests.open, overlay) : undefined;
  const rail: Rail | undefined =
    row === undefined ? undefined : railOf({ session: row.session, open: requests.open ?? [], ended: requests.ended, unseen: requests.unseen, card });
  const badges = rail === undefined ? {} : subTabBadges(rail);
  // A jump to one of this session's tasks: the Work sub-tab with its detail open, recorded for *Back*.
  const openWorkTask = (uid: string): void => {
    if (row !== undefined) nav.openSession(row.session, { sub: subTabFor("task"), task: uid });
  };
  const owner = row === undefined ? undefined : owningTerminals(terminals.state.entries).get(row.session);
  /** A pane terminal picked from its own chip (*Contribute*): no registry row names it. */
  const pickedTerminal = termPick === undefined ? undefined : paneTerminals.find((e) => e.key === termPick);

  return (
    <div className="sessions-tab">
      <header className="design-bar session-strip">
        <h1 className="sr-only">Sessions</h1>
        <div className="session-chips" role="tablist" aria-label="Sessions">
          {strip.map((r) => (
            <Chip
              key={r.session}
              row={r}
              name={nameFor(r)}
              selected={r.session === row?.session}
              ink={inkOf(r, cards.get(r.session), now)}
              dot={needOf(r.notify, pendingOf(r.session)) !== undefined || requests.unseenSessions.has(r.session)}
              onPick={() => pick(r.session)}
              onDrop={r.live ? undefined : () => setPinned((p) => p.filter((s) => s !== r.session))}
            />
          ))}
          {terminalChips.map((e) => (
            <span key={`t${e.key}`} className="session-chip" data-ink="working" data-selected={termPick === e.key || undefined}>
              <button
                type="button"
                role="tab"
                aria-selected={termPick === e.key}
                className="chip-pick"
                title={e.spec.title}
                onClick={() => {
                  if (e.spec.sessionUuid !== undefined) pick(e.spec.sessionUuid);
                  else {
                    setTermPick(e.key);
                    terminals.select(e.key);
                  }
                }}
              >
                <span className="chip-name">{e.spec.title}</span>
              </button>
            </span>
          ))}
        </div>
        <div className="more-sessions-anchor">
          <button type="button" className="bar-button" aria-expanded={more} aria-haspopup="dialog" onClick={() => setMore(!more)}>
            More sessions{liveMore.length > 0 ? ` (${liveMore.length} live)` : ""} ▾
          </button>
          {more && (
            <MoreSessions
              live={liveMore}
              stale={stale}
              groups={ended.groups}
              older={ended.older}
              cards={cards}
              places={places}
              name={nameFor}
              truncated={listing.kind === "loaded" && listing.value.truncated}
              onFurther={() => setPages((n) => n + MAX_PAGES)}
              onPick={(r) => {
                // An ended session, or a live one not seen for 7 days, takes a chip only once picked.
                if (!r.live || stale.includes(r)) setPinned((p) => (p.includes(r.session) ? p : [...p, r.session]));
                pick(r.session);
                setMore(false);
              }}
              onClose={() => setMore(false)}
            />
          )}
        </div>
        <span className="spacer" />
        <button type="button" className="bar-button" onClick={refresh}>
          Refresh
        </button>
      </header>
      {ending !== undefined && (
        <ConfirmEnd
          title={ending.title}
          detail={ending.detail}
          keepLabel={ending.keep}
          endLabel={ending.end}
          onKeep={() => setEnding(undefined)}
          onEnd={() => {
            const { session, key } = ending;
            setEnding(undefined);
            void endSession(session, key);
          }}
        />
      )}
      {(needs.problem !== undefined || prompts.kind === "failed" || endNotice !== undefined) && (
        <div className="sessions-notices">
          {endNotice !== undefined && (
            <p className="design-notice" role="status">
              {endNotice}
            </p>
          )}
          {needs.problem !== undefined && (
            <p className="design-notice" role="status">
              {needs.problem}
            </p>
          )}
          {prompts.kind === "failed" && (
            <p className="design-notice" role="status">
              Cannot list the designs&apos; prompts: {prompts.message}
            </p>
          )}
        </div>
      )}
      <section className="session-main" aria-label="Session">
        {/* The header's and the sub-tab row's slots are there whether or not a session is: the
            terminal's height never changes. */}
        <div className="session-header-slot">
          {row !== undefined && (
            <SessionHeader
              row={row}
              card={card}
              name={nameFor(row)}
              need={needOf(row.notify, 0)}
              count={rail?.count ?? 0}
              onRole={() => nav.openSession(row.session, { sub: "agents" })}
              {...(shellRoot === undefined ? {} : { onShell: () => shellAt(shellRoot) })}
              {...(owner === undefined ? {} : { onEnd: () => askEnd(row, owner.key) })}
              onRename={(name) => rename(row.session, name)}
            />
          )}
          {row === undefined && pickedTerminal !== undefined && (
            <TerminalHeader
              entry={pickedTerminal}
              onEnd={() => {
                setEndNotice(undefined);
                setEnding({ session: "", key: pickedTerminal.key, ...endConfirm(pickedTerminal.spec.title, "It is a Claude session this app started.") });
              }}
            />
          )}
        </div>
        <div className="session-subtabs-slot">
          {row !== undefined && <SubTabRow sub={sub} badges={badges} onPick={(t) => showSub(row.session, t)} />}
        </div>
        <div className="session-body">
          <div className="session-stage">
            {/* Always mounted while the tab is: each session's screen is put in it once and never moved.
                Everything else in this area covers it — the other sub-tabs included — and nothing here
                unmounts it. */}
            <TerminalPane />
            {row === undefined && termPick === undefined && (
              <div className="sessions-list stage-cover">
                {listing.kind === "failed" ? (
                  <p className="muted plan-hint">Cannot list sessions: {listing.message}</p>
                ) : listing.kind === "loading" ? (
                  <p className="muted plan-hint">Loading sessions…</p>
                ) : (
                  <p className="muted plan-hint">No live sessions. More sessions lists the ended ones.</p>
                )}
              </div>
            )}
            {row !== undefined && (
              <TerminalArea
                key={row.session}
                row={row}
                card={card}
                prompt={row.prompt}
                requests={sessionRequests}
                shown={shown}
                name={nameFor(row)}
                onTask={openWorkTask}
                onCheckAgain={() => checkSession(row.session)}
              />
            )}
          </div>
          {/* The rail: a fixed width whatever it holds, so the terminal's size never depends on it. */}
          <aside className="needs-rail" aria-label="Needs you">
            {row === undefined || rail === undefined ? (
              <p className="muted rail-empty">Nothing needs you</p>
            ) : (
              <NeedsRail
                session={row.session}
                rail={rail}
                onReview={(id) => setOverlay({ kind: "review", id })}
                onOutput={(id) => setOverlay({ kind: "output", id })}
                onTask={openWorkTask}
                onSession={(s) => {
                  pick(s);
                  setPinned((p) => (p.includes(s) ? p : [...p, s]));
                }}
              />
            )}
          </aside>
          {page !== undefined && (
            <div className="subtab-page" role="tabpanel" id={`session-sub-${page}`} aria-label={SUB_TAB_LABEL[page]}>
              {row !== undefined && page === "work" && (
                <WorkPage
                  card={card}
                  selected={workTask}
                  onSelect={openWorkTask}
                  onDesign={(uid) => void openTask(uid)}
                  onTimeline={(uid) => nav.openTimeline("task", uid)}
                />
              )}
              {page === "history" &&
                (row !== undefined && other === undefined ? (
                  <SessionHistoryPanel
                    key={row.session}
                    session={row.session}
                    naming={{ name: nameFor(row), card }}
                    onJump={onHistoryJump}
                  />
                ) : (
                  <div className="history-other">
                    {row !== undefined && (
                      <p className="history-other-bar">
                        <button type="button" className="work-link" onClick={() => nav.openSession(row.session, { sub: "history" })}>
                          This session&apos;s history
                        </button>
                      </p>
                    )}
                    {other !== undefined && (
                      <TimelinePane
                        key={`${other.scope}:${other.id}`}
                        show={other}
                        shown={shown}
                        naming={(s) => ({ name: names.get(s), card: cards.get(s) })}
                        onRun={(id) => setOverlay({ kind: "output", id })}
                      />
                    )}
                  </div>
                ))}
              {row !== undefined && page === "agents" && (
                <div className="agents-page">
                  <AgentsRules card={card} onTask={openWorkTask} />
                </div>
              )}
            </div>
          )}
          {overlay !== undefined && (
            <div className="session-overlay" role="dialog" aria-label={overlay.kind === "review" ? "Review & run" : "Output"}>
              {overlay.kind === "review" &&
                (reviewed === undefined ? (
                  <div className="overlay-body">
                    <p className="muted">That request is no longer waiting.</p>
                    <button type="button" className="bar-button" onClick={() => setOverlay(undefined)}>
                      Close
                    </button>
                  </div>
                ) : (
                  // Keyed by the request: another request's review starts from nothing.
                  <ReviewRun
                    key={reviewKey(overlay)}
                    request={reviewed}
                    onClose={() => setOverlay(undefined)}
                    onStarted={(id) => setOverlay(afterRun(id))}
                    onDeclined={(v) => setOverlay(afterDecline(v))}
                  />
                ))}
              {overlay.kind === "output" && <OutputView key={reviewKey(overlay)} id={overlay.id} onClose={() => setOverlay(undefined)} />}
            </div>
          )}
        </div>
      </section>
    </div>
  );
}

/** The sub-tab row: Terminal · Work · History · Agents & rules, each with its count or dot. */
export function SubTabRow({
  sub,
  badges,
  onPick,
}: {
  readonly sub: SubTab;
  readonly badges: Partial<Record<SubTab, Badge>>;
  readonly onPick: (tab: SubTab) => void;
}): React.JSX.Element {
  return (
    <div className="session-subtabs" role="tablist" aria-label="Session">
      {SUB_TABS.map((t) => {
        const b = badges[t];
        return (
          <button
            key={t}
            type="button"
            role="tab"
            aria-selected={sub === t}
            aria-controls={t === "terminal" ? undefined : `session-sub-${t}`}
            className="subtab"
            data-active={sub === t || undefined}
            onClick={() => onPick(t)}
          >
            {SUB_TAB_LABEL[t]}
            {b !== undefined && (
              <Explained text={badgeWords(t, b)} focusable={false}>
                {b.kind === "count" ? (
                  <span className="subtab-count" data-alert={b.alert || undefined}>
                    {b.n}
                  </span>
                ) : (
                  <span className="needs-dot" aria-label="something new" />
                )}
              </Explained>
            )}
          </button>
        );
      })}
    </div>
  );
}

/**
 * The one fixed header line: name · role summary · branch · "N need you" in the alert colour, then
 * the `⋯` menu (*Rename*, *Shell here*, *Copy id*, *End session…*). Its height never changes, so it
 * can never change the terminal's rows from one session to the next. The branch is only what the
 * session's checkout says; without one, how many branches its tasks are on.
 */
export function SessionHeader({
  row,
  card,
  name,
  need,
  count,
  onRole,
  onShell,
  onEnd,
  onRename,
}: {
  readonly row: SessionRow;
  readonly card: SessionCard | undefined;
  readonly name: string;
  /** A need the terminal itself shows (its input, a permission prompt), said in words. */
  readonly need: ReturnType<typeof needOf>;
  /** How many things need the operator: what the rail holds. */
  readonly count: number;
  readonly onRole: () => void;
  /** *Shell here*: a login shell in the Shells tab, in the session's checkout; absent until it is read. */
  readonly onShell?: () => void;
  /**
   * *End session…*: ask, naming the session and what it is doing, then end the app's terminal running
   * it; absent when the app runs none.
   */
  readonly onEnd?: () => void;
  /** *Rename…*: `session.rename`; resolves to why it was refused, or `undefined` once renamed. */
  readonly onRename?: (name: string) => Promise<string | undefined>;
}): React.JSX.Element {
  const [menu, setMenu] = useState(false);
  const [copied, setCopied] = useState(false);
  // The inline editor: the operator's name so far, or null while the name is shown.
  const [draft, setDraft] = useState<string | null>(null);
  const [renameError, setRenameError] = useState<string | undefined>(undefined);
  useEffect(() => {
    setCopied(false);
    setMenu(false);
    setDraft(null);
    setRenameError(undefined);
  }, [row.session]);
  const branch = card === undefined ? undefined : branchWords(card);
  const save = (text: string): void => {
    if (onRename === undefined) return;
    void onRename(text.trim()).then((refused) => {
      setRenameError(refused);
      if (refused === undefined) setDraft(null);
    });
  };
  return (
    <header className="session-header">
      <div className="session-header-line">
        {draft === null ? (
          <h2>
            {card === undefined ? (
              <span className="session-name">{name}</span>
            ) : (
              <Explained text={`${nameSource(card.name)} Session id: ${row.session}`}>
                <span className="session-name">{name}</span>
              </Explained>
            )}
          </h2>
        ) : (
          <input
            className="session-rename"
            aria-label="Session name"
            value={draft}
            placeholder={name}
            title={renameError ?? "Enter to keep this name, Escape to leave it as it was. An empty name goes back to the name it would have had."}
            aria-invalid={renameError !== undefined}
            autoFocus
            onChange={(e) => setDraft(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") save(draft);
              if (e.key === "Escape") {
                setDraft(null);
                setRenameError(undefined);
              }
            }}
          />
        )}
        {renameError !== undefined && draft !== null && <span className="needs-text">{renameError}</span>}
        <span className="sep">·</span>
        <button type="button" className="work-link" onClick={onRole}>
          {card === undefined ? "…" : roleSummary(card)}
        </button>
        {branch !== undefined && card !== undefined && (
          <>
            <span className="sep">·</span>
            {card.branch !== null ? <code className="session-branch">{branch}</code> : <Explained text={EXPLAIN.branches}>{branch}</Explained>}
          </>
        )}
        {count > 0 && (
          <>
            <span className="sep">·</span>
            <span className="needs-text">
              <Explained text={EXPLAIN.need}>{count} need you</Explained>
            </span>
          </>
        )}
        {need !== undefined && need.kind !== "requests" && <span className="needs-text">{needWords(need)}</span>}
        <span className="spacer" />
        <div className="session-menu-anchor">
          <button type="button" className="bar-button" aria-haspopup="menu" aria-expanded={menu} aria-label="Session menu" onClick={() => setMenu(!menu)}>
            ⋯
          </button>
          {menu && (
            <div className="session-menu" role="menu" onKeyDown={(e) => e.key === "Escape" && setMenu(false)}>
              <button
                type="button"
                role="menuitem"
                disabled={onRename === undefined || card === undefined}
                title="Give this session a name of your own, over the one it is given"
                onClick={() => {
                  setMenu(false);
                  setRenameError(undefined);
                  setDraft(card?.name.rung === "operator" ? card.name.name : "");
                }}
              >
                Rename…
              </button>
              <button
                type="button"
                role="menuitem"
                disabled={onShell === undefined}
                title="A login shell in the container, in this session's checkout, in the Shells tab"
                onClick={() => {
                  setMenu(false);
                  onShell?.();
                }}
              >
                Shell here
              </button>
              <button
                type="button"
                role="menuitem"
                title={row.session}
                onClick={() =>
                  void navigator.clipboard.writeText(row.session).then(
                    () => setCopied(true),
                    () => undefined,
                  )
                }
              >
                {copied ? "Copied" : "Copy id"}
              </button>
              <button
                type="button"
                role="menuitem"
                disabled={onEnd === undefined}
                title={onEnd === undefined ? "This app runs no terminal for this session" : "Stop this session's Claude process, after asking"}
                onClick={() => {
                  setMenu(false);
                  onEnd?.();
                }}
              >
                End session…
              </button>
            </div>
          )}
        </div>
      </div>
    </header>
  );
}

/**
 * The header of a pane terminal no registry row names (*Contribute*): its title, and the `⋯` menu with
 * *End session…* while its program may run. A session's own header (`SessionHeader`) is the one the
 * registry names; this is the same line with only what the terminal knows.
 */
export function TerminalHeader({ entry, onEnd }: { readonly entry: TerminalEntry; readonly onEnd: () => void }): React.JSX.Element {
  const [menu, setMenu] = useState(false);
  const live = mayBeLive(entry.status);
  return (
    <header className="session-header">
      <div className="session-header-line">
        <h2 title={entry.spec.title}>{entry.spec.title}</h2>
        <span className="spacer" />
        <div className="session-menu-anchor">
          <button type="button" className="bar-button" aria-haspopup="menu" aria-expanded={menu} aria-label="Session menu" onClick={() => setMenu(!menu)}>
            ⋯
          </button>
          {menu && (
            <div className="session-menu" role="menu" onKeyDown={(e) => e.key === "Escape" && setMenu(false)}>
              <button
                type="button"
                role="menuitem"
                disabled={!live}
                title={live ? "Stop this session's Claude process, after asking" : "Its program has ended"}
                onClick={() => {
                  setMenu(false);
                  onEnd();
                }}
              >
                End session…
              </button>
            </div>
          )}
        </div>
      </div>
    </header>
  );
}

/**
 * A session the app launched that the registry does not list yet, from the terminal running it: live,
 * where its terminal started, and nothing else known.
 */
function launchedRow(e: TerminalEntry): SessionRow | undefined {
  const session = e.spec.sessionUuid;
  if (session === undefined) return undefined;
  return { session, live: true, holders: [], cwd: e.spec.cwd, startedAt: null, seenAt: null, endedAt: null, endReason: null, notify: null, needsInput: false, prompt: null };
}

/** One chip: the session's name and, when it needs the operator, the red dot; its state as ink weight. */
export function Chip({
  row,
  name,
  selected,
  ink,
  dot,
  onPick,
  onDrop,
}: {
  readonly row: SessionRow;
  readonly name: string;
  readonly selected: boolean;
  readonly ink: ReturnType<typeof inkOf>;
  readonly dot: boolean;
  readonly onPick: () => void;
  /** An ended chip's ×: drops the chip, and does nothing to its session. */
  readonly onDrop: (() => void) | undefined;
}): React.JSX.Element {
  return (
    <span className="session-chip" data-ink={ink.kind} data-selected={selected || undefined}>
      <button type="button" role="tab" aria-selected={selected} className="chip-pick" onClick={onPick} title={`${name}\n${row.session}`}>
        {dot && <span className="needs-dot" aria-label="needs you" />}
        <span className="chip-name">{name}</span>
        {ink.kind === "stalled" && <span className="chip-stalled">{ink.text}</span>}
      </button>
      {onDrop !== undefined && (
        <button type="button" className="chip-drop" aria-label={`Drop ${name} from the strip`} title="Drop the chip; the session is left as it is" onClick={onDrop}>
          ×
        </button>
      )}
    </span>
  );
}

/**
 * *More sessions*: floats over the terminal and never resizes it. A search box over task title,
 * design, branch and what the session did; the live sessions past the strip; the live ones not seen
 * for 7 days, under *Not seen since* with the date each was last seen (not ended: nothing proves it);
 * the sessions that ended in the last 7 days, by day; and *Older than 7 days*, which reads further
 * back. A session whose directory is gone is greyed: it cannot be resumed.
 */
export function MoreSessions({
  live,
  stale,
  groups,
  older,
  cards,
  places,
  name,
  truncated,
  onFurther,
  onPick,
  onClose,
}: {
  readonly live: readonly SessionRow[];
  readonly stale: readonly SessionRow[];
  readonly groups: readonly { readonly label: string; readonly rows: readonly SessionRow[] }[];
  readonly older: readonly SessionRow[];
  readonly cards: ReadonlyMap<string, SessionCard>;
  readonly places: ReadonlyMap<string, PlaceRead>;
  readonly name: (r: SessionRow) => string;
  readonly truncated: boolean;
  readonly onFurther: () => void;
  readonly onPick: (r: SessionRow) => void;
  readonly onClose: () => void;
}): React.JSX.Element {
  const [query, setQuery] = useState("");
  const [showOlder, setShowOlder] = useState(false);
  const fields = (r: SessionRow): (string | null | undefined)[] => {
    const c = cards.get(r.session);
    return [
      name(r),
      c?.branch,
      c?.prompt,
      r.prompt?.title,
      r.prompt?.design,
      c?.name.rung === "prompt" ? c.name.design_title : undefined,
      ...(c?.holds.map((h) => h.title) ?? []),
      whatItDid(c?.holds ?? []),
    ];
  };
  const hit = (r: SessionRow): boolean => matchesSearch(query, fields(r));
  const Row = ({ r }: { readonly r: SessionRow }): React.JSX.Element => {
    const c = cards.get(r.session);
    const place = places.get(r.cwd);
    const gone = place !== undefined && !place.ok && place.gone;
    const did = whatItDid(c?.holds ?? []);
    return (
      <li data-gone={gone || undefined}>
        <button type="button" className="more-row" onClick={() => onPick(r)} title={r.session}>
          <span className="more-name">{name(r)}</span>
          <span className="muted">
            {r.live
              ? stale.includes(r) && r.seenAt !== null
                ? `not seen since ${new Date(r.seenAt).toLocaleDateString()}`
                : "live"
              : `${r.endedAt === null ? "" : clock(r.endedAt)} ${endedWhy(r.endReason)}`}
            {c?.branch !== null && c?.branch !== undefined && ` · ${c.branch}`}
            {gone && " · directory gone: cannot be resumed"}
          </span>
          {did !== undefined && <span className="more-did">{did}</span>}
        </button>
      </li>
    );
  };
  return (
    <div className="more-sessions" role="dialog" aria-label="More sessions" onKeyDown={(e) => e.key === "Escape" && onClose()}>
      <input
        className="more-search"
        type="search"
        placeholder="Search task, design, branch, what it did"
        aria-label="Search sessions"
        value={query}
        onChange={(e) => setQuery(e.target.value)}
      />
      <div className="more-body">
        {live.filter(hit).length > 0 && (
          <>
            <h3>Live</h3>
            <ul>
              {live.filter(hit).map((r) => (
                <Row key={r.session} r={r} />
              ))}
            </ul>
          </>
        )}
        {stale.filter(hit).length > 0 && (
          <>
            <h3 title="The registry still holds these live, but they have not been seen for 7 days: nothing proves them ended">Not seen since…</h3>
            <ul aria-label="Not seen for 7 days">
              {stale.filter(hit).map((r) => (
                <Row key={r.session} r={r} />
              ))}
            </ul>
          </>
        )}
        {groups.map((g) => {
          const rows = g.rows.filter(hit);
          return rows.length === 0 ? null : (
            <div key={g.label}>
              <h3>{g.label}</h3>
              <ul>
                {rows.map((r) => (
                  <Row key={r.session} r={r} />
                ))}
              </ul>
            </div>
          );
        })}
        <button type="button" className="bar-button" aria-expanded={showOlder} onClick={() => setShowOlder(!showOlder)}>
          Older than 7 days
        </button>
        {showOlder && (
          <>
            <ul>
              {older.filter(hit).map((r) => (
                <Row key={r.session} r={r} />
              ))}
            </ul>
            {truncated && (
              <button type="button" className="bar-button" onClick={onFurther}>
                Read further back
              </button>
            )}
          </>
        )}
      </div>
    </div>
  );
}
