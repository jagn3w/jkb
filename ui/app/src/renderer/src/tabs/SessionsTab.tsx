import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import {
  decodeExecRequest,
  decodeSessionSummaries,
  execChainId,
  execOps,
  joinSessions,
  sessionRenameOp,
  sessionSummaryOp,
  strategyLabel,
  type ExecView,
  type RowLink,
  type SessionCard,
  type SessionRow,
  type Strategies,
  type Strategy,
} from "@jkb/core";

import { ChainReview, NeedsRail, OutputView, ReviewRun } from "../executions/RequestsPane";
import { useRequests, useSessionRuns } from "../executions/RequestsProvider";
import { FINISHED_SHOWN, showMore } from "../executions/shown";
import { afterDecline, afterRun, requestTabEnded, reviewKey, reviewTarget, type ReviewOverlay } from "../executions/review";
import { SessionHistoryPanel, TimelinePane, useHistoryJump } from "../executions/TimelinePane";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { useNavigation } from "../navigation";
import { ConfirmEnd } from "../ConfirmEnd";
import { AgentsPage } from "../sessions/AgentsPage";
import { DecisionsPage, SECTION_APPROVED, SECTION_OTHER_RULES } from "../sessions/DecisionsPage";
import { DesignDecision } from "../sessions/DesignDecision";
import { SettingsPage } from "../sessions/SettingsPage";
import { unseenCount, useSeen } from "../sessions/approvalsSeen";
import { activityWords, endConfirm, withAppEnded, type AppEnded } from "../sessions/end";
import { autonomyWords } from "../sessions/autonomy";
import { MAX_PAGES, loadHolders, loadPrompts, promptName, type Holders, type Prompts } from "../sessions/data";
import { useJump } from "../sessions/jump";
import { usePublishCheckoutSessions } from "../code/CheckoutSessions";
import { recentRepo, usePublishRecentRepo } from "../sessions/RecentRepo";
import { checkoutSessions, sessionTask } from "../code/model";
import { useNeedsInput } from "../sessions/NeedsInputProvider";
import { owningTerminals } from "../sessions/resume";
import { containerPathOf } from "../../../shared/terminal";
import { spanAgo } from "../sessions/span";
import { checkAgain, registryReread } from "../sessions/sweep";
import { hintOf, PlaceReader, PLACE_REREAD_MS, placeOf, SUMMARY_REREAD_MS, SummaryCoalescer, summaryTargets, type PlaceRead, type SummaryAsk, type SummaryTrigger } from "../sessions/places";
import { TerminalArea } from "../sessions/TerminalArea";
import { WorkPage } from "../sessions/WorkPage";
import { readStrategies } from "../sessions/pageData";
import { useWaitingDesigns } from "../sessions/waiting";
import {
  branchWords,
  landsOnWords,
  EMPTY_VIEW,
  fromWords,
  afterSessionAsk,
  afterTimelineAsk,
  closeRequestTab,
  coveredInert,
  sessionPlaceExists,
  pageOf,
  railOf,
  railOpened,
  railPicked,
  railPickedIn,
  requestIdOf,
  sessionWork,
  requestKey,
  requestTabsOf,
  sessionPlace,
  settleRequestTabs,
  showSubTab,
  subTabBadges,
  subTabFor,
  subTabLabel,
  subTabOf,
  subTabsOf,
  sessionOfRequest,
  terminalTakesFocus,
  withRequestTab,
  type Badge,
  type PageView,
  type Rail,
  type RailPosition,
  type RailPositions,
  type RequestTab,
  type SubTab,
} from "../sessions/work";
import { mayBeLive, type TerminalEntry } from "../terminal/state";
import { TerminalFacts } from "../terminal/TerminalChrome";
import { TerminalPane } from "../terminal/TerminalPane";
import { useTerminals } from "../terminal/TerminalProvider";
import {
  distinctNames,
  endedGroups,
  endedWhy,
  inkOf,
  matchesSearch,
  nameOf,
  needOf,
  needWords,
  otherRulesWords,
  ownStrategy,
  paneStep,
  lastActivity,
  mainAgent,
  roleWords,
  runningAgents,
  runningList,
  runningWords,
  sessionIdentity,
  strategyDiffers,
  stripOf,
  whatItDid,
} from "../sessions/workspace";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

type Loaded<T> = { readonly kind: "loading" } | { readonly kind: "loaded"; readonly value: T } | { readonly kind: "failed"; readonly message: string };

/** The session last picked, a per-window convenience (D53.1). */
const SELECTED_KEY = "jkb.app.sessions.selected";


const clock = (ms: number): string => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

/**
 * The Sessions tab: the session workspace (the Sessions tab design; the Executions tab folded in here
 * on 2026-12-09). A one-row **strip** of chips picks the session, live ones in start order, each
 * named by its work, with the needs-you mark when it needs the operator; *More sessions* floats over the
 * terminal with every other session, ended ones of the last 7 days grouped by day.
 *
 * A selected session is a **page of sub-tabs** ("A session is a page of sub-tabs, and a rail keeps
 * what needs you beside the terminal"): one fixed header line naming it, its role, its branch and how
 * many things need the operator, with the `⋯` menu; under it the sub-tab row, **Terminal · Work ·
 * History · Decisions · Agents · Settings**, each with a count or dot when something there is new or waiting. The
 * terminal pane is mounted under every sub-tab and covered by the others, never unmounted or
 * resized: its size depends on the window alone. Beside it a fixed-width **needs-you rail** holds
 * only what needs the operator now, and keeps its width when it holds nothing. Each session
 * remembers its sub-tab in the window; a jump to a session's task, run or event opens the sub-tab
 * that shows it, through `navigation.ts`, recorded for *Back*. A request's review or a run's output
 * opens in a **request tab** of its own after Settings ("A run request opened for review is a
 * sub-tab of its own"), a page like the others: nothing is drawn over the sub-tab row or the pages.
 * Nothing takes keyboard focus on its own: a new request or a state change only moves a dot.
 *
 * The registry is re-read on Refresh and whenever a notification moves, as before; the requests are
 * live by `exec/requests` (`RequestsProvider`).
 */
export function SessionsTab(): React.JSX.Element {
  const needs = useNeedsInput();
  const requests = useRequests();
  const nav = useNavigation();
  const terminals = useTerminals();
  // Which designs approved without the operator it has seen: the header's count clears as they are.
  const seenApprovals = useSeen();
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
  /**
   * Each session's sub-tab, the task each one's Work shows, the timeline History shows, and each
   * session's request tabs: one state, moved only by `work.ts`'s pure steps (`afterSessionAsk`,
   * `afterTimelineAsk`, `showSubTab`, `withRequestTab`, `closeRequestTab`, `settleRequestTabs`).
   */
  const [view, setView] = useState<PageView>(EMPTY_VIEW);
  const { subs, tasks: workTasks, other } = view;
  const viewRef = useRef(view);
  viewRef.current = view;
  const [more, setMore] = useState(false);
  /** The sessions this window ended, shown ended at once (`withAppEnded`). */
  const [appEnded, setAppEnded] = useState<AppEnded>(new Map());
  /** The session whose *End session…* is asking: its terminal, and the confirm's words. */
  const [ending, setEnding] = useState<{ readonly session: string; readonly key: number; readonly title: string; readonly detail: string; readonly keep: string; readonly end: string } | undefined>(undefined);
  /** What an end left to say: it was not confirmed, or the registry was not told. */
  const [endNotice, setEndNotice] = useState<string | undefined>(undefined);
  /** Why a run's tab could not be opened: its session could not be learned. */
  const [requestNotice, setRequestNotice] = useState<string | undefined>(undefined);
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
   * The pane terminal running `session` (if the app runs it) comes forward in the pane, and takes the
   * keyboard only when the page `next` shows for it is the Terminal sub-tab (`terminalTakesFocus`):
   * never under a request's page, Work, History, Decisions, Agents or Settings. Nothing else moves the focus.
   */
  const bringTerminal = useCallback(
    (session: string, next: PageView) => {
      const owner = paneRef.current.find((e) => e.spec.sessionUuid === session && (e.status.kind === "starting" || e.status.kind === "running"));
      if (owner !== undefined) selectTerminal(owner.key, { focus: terminalTakesFocus(next, session) });
    },
    [selectTerminal],
  );
  /**
   * The person picks a session, or a jump or *Back* asks for one: it is shown, on the page `step`
   * leaves it on (by default the sub-tab it was left on, History's timeline cleared), and its terminal
   * comes forward (`bringTerminal`).
   */
  const pick = useCallback(
    (session: string, step: (v: PageView) => PageView = (v) => (v.other === undefined ? v : { ...v, other: undefined })) => {
      setSelected(session);
      setTermPick(undefined);
      setView(step);
      bringTerminal(session, step(viewRef.current));
      try {
        window.localStorage.setItem(SELECTED_KEY, session);
      } catch {
        // Storage unavailable: kept for this window only.
      }
    },
    [bringTerminal],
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

  // Each session's checkout, read again by directory (one read in flight per directory): its branch
  // and repo for `session.summary`. A checkout that switches branches is followed (`places.ts`).
  const reader = useRef<PlaceReader | undefined>(undefined);
  reader.current ??= new PlaceReader((cwd) => window.jkb.sessions.place(cwd));
  /** The newest summary asked for each session: an older answer never replaces a newer one. */
  const askedFor = useRef(new Map<string, number>());
  /** `rows` summarized, their checkouts read again first (`reread`) or only when never read. */
  const summarizeRows = useCallback(async (rows: readonly SessionRow[], reread: boolean) => {
    if (rows.length === 0) return;
    const r = reader.current as PlaceReader;
    const dirs = rows.map((x) => x.cwd).filter((c) => c !== "" && (reread || !r.places.has(c)));
    const read = dirs.length === 0 ? r.places : await r.reread(dirs);
    setPlaces(read);
    const mine = ++summaryGeneration.current;
    for (const x of rows) askedFor.current.set(x.session, mine);
    const answer = decodeSessionSummaries(await op(sessionSummaryOp(rows.map((x) => hintOf(x, read.get(x.cwd))))));
    if (!answer.ok) return;
    setCards((was) => {
      const next = new Map(was);
      for (const c of answer.value) if ((askedFor.current.get(c.summary.session) ?? 0) <= mine) next.set(c.summary.session, c);
      return next;
    });
  }, []);

  // The sessions on screen: the strip's, the one shown, and More sessions' while it is open. Only
  // these are summarized (`summaryTargets`), so History's read never queues behind every session's.
  const screen = useMemo(() => {
    const out: SessionRow[] = [...strip];
    if (row !== undefined && !out.includes(row)) out.push(row);
    if (more) for (const r of [...liveMore, ...stale, ...ended.groups.flatMap((g) => g.rows)]) if (!out.includes(r)) out.push(r);
    return out;
  }, [strip, row, more, liveMore, stale, ended]);
  const screenRef = useRef(screen);
  screenRef.current = screen;
  const rowRef = useRef(row);
  rowRef.current = row;
  /** One summary in flight at a time: a trigger meanwhile joins the next one (`SummaryCoalescer`). */
  const coalescer = useRef(new SummaryCoalescer());
  const summarize = useCallback(
    async (trigger: SummaryTrigger, reread: boolean) => {
      const ask = coalescer.current.ask(summaryTargets(trigger, screenRef.current.map((r) => r.session), rowRef.current?.session), reread);
      if (ask === "wait") return;
      let next: SummaryAsk | undefined = ask.send;
      while (next !== undefined) {
        const want = new Set(next.targets);
        const rows = screenRef.current.filter((r) => want.has(r.session));
        try {
          await summarizeRows(rows, next.reread);
        } catch {
          // A failed summary leaves the cards as they were; the pending ones are still sent.
        }
        next = coalescer.current.done();
      }
    },
    [summarizeRows],
  );
  const screenKey = screen.map((r) => r.session).join(" ");
  const shownKey = row?.session;
  // A session joins the screen, More sessions opens, or another session is selected: read them again.
  useEffect(() => {
    void summarize("screen", true);
  }, [screenKey, shownKey, summarize]);
  // A request moved: the shown session's card (its rail, its Work) and its checkout.
  const firstVersion = useRef(true);
  useEffect(() => {
    if (firstVersion.current) {
      firstVersion.current = false;
      return;
    }
    void summarize("request", true);
  }, [requests.version, summarize]);
  // The shown live session's checkout every 30 s, and every session on screen every 60 s.
  const shownLive = row?.live === true;
  useEffect(() => {
    if (!shownLive) return;
    const t = window.setInterval(() => void summarize("request", true), PLACE_REREAD_MS);
    return () => window.clearInterval(t);
  }, [shownLive, shownKey, summarize]);
  useEffect(() => {
    const t = window.setInterval(() => void summarize("screen", false), SUMMARY_REREAD_MS);
    return () => window.clearInterval(t);
  }, [summarize]);
  const [strategies, setStrategies] = useState<Strategies | undefined>(undefined);
  const defaultStrategy = strategies?.default.replace(/^default:/, "");
  useEffect(() => {
    let live = true;
    void readStrategies().then((d) => {
      if (live) setStrategies(d);
    });
    return () => {
      live = false;
    };
  }, []);

  // The Code tab's checkout picker names a checkout by the task a session in it works on: published
  // from what this tab already read, so Code reads nothing of its own for it.
  const publishCheckouts = usePublishCheckoutSessions();
  const checkoutRoots = terminals.roots;
  useEffect(() => {
    if (checkoutRoots === undefined) return;
    publishCheckouts(checkoutSessions(named.map((r) => ({ cwd: r.cwd, live: r.live, task: sessionTask(cards.get(r.session)) })), checkoutRoots));
  }, [named, cards, checkoutRoots, publishCheckouts]);
  // The Tasks tab's Repository picker opens on the most recently active session's repository.
  const publishRepo = usePublishRecentRepo();
  useEffect(() => publishRepo(recentRepo(named, cards)), [named, cards, publishRepo]);

  // *Rename…*: the operator's name for a session, then the names read again so every surface shows it.
  const rename = useCallback(
    async (session: string, name: string): Promise<string | undefined> => {
      const done = await op(sessionRenameOp(session, name));
      if (!done.ok) return done.error.message;
      await summarize("screen", false);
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
  const showSub = useCallback(
    (session: string, tab: SubTab) => {
      setView((v) => showSubTab(v, session, tab));
      // The Terminal sub-tab gives its terminal the keyboard; any other leaves it where it is.
      const next = showSubTab(viewRef.current, session, tab);
      if (terminalTakesFocus(next, session)) bringTerminal(session, next);
    },
    [bringTerminal],
  );
  /** The shown session's request tabs, oldest first. */
  const reqTabs = requestTabsOf(view, shownSession);

  // Where the tab is, for the top bar's *Back*: the session shown, its sub-tab, and the task or the
  // timeline that sub-tab shows. A session the tab can no longer show (gone from the registry, no
  // terminal running it) is a place that is gone.
  const shownName = row === undefined ? undefined : nameFor(row);
  // The page over the terminal: a sub-tab, or — with no session — a timeline a link asked for.
  const page = pageOf(row !== undefined, sub, other);
  // What the page covers is inert while it is covered (`coveredInert`).
  const covered = coveredInert(page);
  const { here } = nav;
  // Until the registry has been read, nothing is known to be gone.
  const listed = listing.kind === "loaded";
  useEffect(() => {
    // A request tab that has closed is a place that is gone, as is a session no longer known.
    const exists = (p: { readonly session?: string; readonly sub?: SubTab }): boolean =>
      sessionPlaceExists(
        viewRef.current,
        p,
        (s) => !listed || rows.some((r) => r.session === s) || paneRef.current.some((e) => e.spec.sessionUuid === s),
      );
    here(sessionPlace({ session: shownSession, sub, page, task: workTask, other, name: shownName, tabs: reqTabs }), exists);
  }, [here, shownSession, shownName, sub, page, workTask, other, rows, listed, reqTabs]);

  // *Back*, and a session another tab (or this tab's rail) asked for: picked, on the sub-tab named.
  const sessionAsked = useRef(0);
  useEffect(() => {
    const req = nav.sessionRequest;
    if (req === undefined || req.seq === sessionAsked.current) return;
    sessionAsked.current = req.seq;
    // The sub-tab, task and History's timeline are the request's, and no timeline when it names
    // none: *Back* to a session's History shows its own history again.
    pick(req.session, (v) => afterSessionAsk(v, req));
    setPinned((p) => (p.includes(req.session) ? p : [...p, req.session]));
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
      pick(session, () => step.view);
      setPinned((p) => (p.includes(session) ? p : [...p, session]));
    } else setView(step.view);
  }, [nav.timelineRequest, pick, shownSession]);

  // A request tab closes itself once its request has ended and that has been on screen, as soon as it
  // is no longer on screen (`settleRequestTabs`). A request is known ended once the ended list has it,
  // or the open list was read whole and no longer has it.
  const { open: openRequests, ended: endedRequests, openCut } = requests;
  const onScreenSub = shown && shownSession !== undefined ? sub : undefined;
  useEffect(() => {
    if (openRequests === undefined) return;
    // A design tab is over once its session's card no longer holds the task in design review.
    const ended = (id: string, tab: RequestTab, session: string): boolean =>
      requestTabEnded(id, openRequests, endedRequests, openCut, tab.kind === "design" ? { holds: cards.get(session)?.holds } : undefined);
    setView((v) => settleRequestTabs(v, shownSession === undefined || onScreenSub === undefined ? undefined : { session: shownSession, sub: onScreenSub }, ended));
  }, [openRequests, endedRequests, openCut, shownSession, onScreenSub, cards]);

  // Bumped by Refresh: the Work tab reads its staging branches again, past main's cache.
  const [branchRefresh, setBranchRefresh] = useState(0);
  const refresh = (): void => {
    setBranchRefresh((n) => n + 1);
    needs.refresh();
    requests.reload();
    void load();
    void loadDesignPrompts();
    void summarize("screen", true);
  };

  const pendingOf = (session: string): number => requests.pendingSessions.get(session) ?? 0;
  const card = row === undefined ? undefined : cards.get(row.session);
  const sessionRequests: readonly ExecView[] = row === undefined ? [] : (requests.open ?? []).filter((v) => v.session === row.session);
  const { openTask } = useJump(row?.session);
  const historyJump = useHistoryJump();
  /**
   * *Review & run* or *Output*: the request opens in its own tab of the session shown — with none
   * shown, of the request's own session when the window knows it — a jump recorded for *Back*.
   */
  const openRequest = (kind: "review" | "output", id: string): void => {
    setRequestNotice(undefined);
    if (row !== undefined) {
      nav.openSession(row.session, { request: { kind, id } });
      return;
    }
    const status = async (rid: string) => {
      const r = await op(execOps.status(rid));
      return r.ok ? decodeExecRequest(r.value) : r;
    };
    void sessionOfRequest(id, [...(requests.open ?? []), ...requests.ended], status).then((found) => {
      if (found.ok) nav.openSession(found.session, { request: { kind, id } });
      else setRequestNotice(found.why);
    });
  };
  /** *Read & decide*: a task's design waiting on you opens in its own tab of the session shown, a jump recorded for *Back*. */
  const openDesign = (uid: string, title: string): void => {
    if (row !== undefined) nav.openSession(row.session, { request: { kind: "design", id: uid, title } });
  };
  const onHistoryJump = (link: RowLink): void => (link.kind === "run" ? openRequest("output", link.id) : historyJump(link));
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
   * The confirm said end: the app's terminal ends the program through main's one exit path, which
   * records the hold that terminal ran as ended here (`main/sessionEnds.ts`), so the session shows
   * *Ended* with *Resume here* at once — before the re-read, too (`withAppEnded`).
   */
  const endSession = async (session: string, key: number): Promise<void> => {
    if (!(await terminals.close(key))) {
      setEndNotice("The session's end was not confirmed: it may still be running. Its terminal says why.");
      return;
    }
    // A terminal no registry row names (*Contribute*) has nothing to show ended.
    if (session === "") return;
    setAppEnded((was) => new Map(was).set(session, Date.now()));
    void load();
  };
  // The rail's recent finished rows: five, and twenty more for each *Show N more*, per session shown.
  const [railLimit, setRailLimit] = useState(FINISHED_SHOWN);
  const railSession = row?.session;
  useEffect(() => setRailLimit(FINISHED_SHOWN), [railSession]);
  const runs = useSessionRuns(railSession, railLimit);
  const rail: Rail | undefined =
    row === undefined
      ? undefined
      : railOf({ session: row.session, open: requests.open ?? [], ended: requests.ended, unseen: requests.unseen, card, finished: runs.rows, limit: railLimit, unread: runs.unread });
  // Every design waiting on you, for the rail's Read & decide: read with the shown session's card
  // (its re-reads and the request-triggered ones) and when the exec feed moves, and only while the
  // Sessions tab is on screen.
  const waiting = useWaitingDesigns(card, requests.version, shown);
  // The switch's position, per window (`RailPositions`): the one last picked; a session not visited
  // in this window opens where something waits, and keeps that until the operator picks.
  const [railPositions, setRailPositions] = useState<RailPositions>(new Map());
  const onRailOpened = useCallback((s: string, p: RailPosition): void => setRailPositions((was) => railOpened(was, s, p)), []);
  const sessionName = (s: string): string => {
    const r = named.find((x) => x.session === s);
    return r === undefined ? s.slice(0, 8) : nameFor(r);
  };
  // The Settings page's draft has unsaved changes: a dot on its sub-tab while it is on screen.
  const [settingsDirty, setSettingsDirty] = useState(false);
  const approvedUnseen = row === undefined || card === undefined ? 0 : unseenCount(seenApprovals, row.session, card.approved);
  const badges = rail === undefined ? {} : subTabBadges(rail, { approvedUnseen, settingsDirty });
  // A jump to one of this session's tasks: the Work sub-tab with its detail open, recorded for *Back*.
  const openWorkTask = (uid: string): void => {
    if (row !== undefined) nav.openSession(row.session, { sub: subTabFor("task"), task: uid });
  };
  const owner = row === undefined ? undefined : owningTerminals(terminals.state.entries).get(row.session);
  // The pane's terminal on screen, when it is this session's: the header carries its status, badge,
  // Restart and × (the pane has no bar of its own).
  const shownTerminal =
    row === undefined ? undefined : terminals.state.entries.find((e) => e.key === terminals.state.pane && e.spec.sessionUuid === row.session);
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
              failed={needOf(r.notify, pendingOf(r.session)) === undefined && requests.unseenSessions.has(r.session)}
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
                onClick={() => {
                  if (e.spec.sessionUuid !== undefined) pick(e.spec.sessionUuid);
                  else {
                    setTermPick(e.key);
                    terminals.select(e.key);
                  }
                }}
              >
                <Explained text={EXPLAIN.full.name(e.spec.title)} focusable={false} className="chip-name">
                  {e.spec.title}
                </Explained>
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
      {(needs.problem !== undefined || prompts.kind === "failed" || endNotice !== undefined || requestNotice !== undefined) && (
        <div className="sessions-notices">
          {requestNotice !== undefined && (
            <p className="design-notice" role="status">
              {requestNotice}
            </p>
          )}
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
              onSettings={() => nav.openSession(row.session, { sub: "settings" })}
              onOtherRules={() => {
                nav.openSession(row.session, { sub: "decisions" });
                // Once the page is drawn, at its *Tasks on other rules* section.
                window.requestAnimationFrame(() => window.requestAnimationFrame(() => document.getElementById(SECTION_OTHER_RULES)?.scrollIntoView({ block: "start" })));
              }}
              approvedUnseen={approvedUnseen}
              onApproved={() => {
                nav.openSession(row.session, { sub: "decisions" });
                // The same path as the other-rules count, at *Approved without you*.
                window.requestAnimationFrame(() => window.requestAnimationFrame(() => document.getElementById(SECTION_APPROVED)?.scrollIntoView({ block: "start" })));
              }}
              {...(strategies === undefined ? {} : { listed: strategies.strategies })}
              {...(shellRoot === undefined ? {} : { onShell: () => shellAt(shellRoot) })}
              {...(owner === undefined ? {} : { onEnd: () => askEnd(row, owner.key) })}
              onRename={(name) => rename(row.session, name)}
              {...(shownTerminal === undefined ? {} : { terminal: shownTerminal })}
              {...(place === undefined ? {} : { place })}
              {...(defaultStrategy === undefined ? {} : { defaultStrategy })}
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
          {row !== undefined && (
            <SubTabRow
              sub={sub}
              subs={subTabsOf(view, row.session)}
              tabs={reqTabs}
              badges={badges}
              onPick={(t) => showSub(row.session, t)}
              onClose={(id) => setView((v) => closeRequestTab(v, row.session, id))}
            />
          )}
        </div>
        <div className="session-body">
          <div className="session-stage" inert={covered}>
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
                onDesign={openDesign}
                onCheckAgain={() => checkSession(row.session)}
              />
            )}
          </div>
          {/* The rail: a fixed width whatever it holds, so the terminal's size never depends on it. */}
          <aside className="needs-rail" aria-label="Needs you" inert={covered}>
            {row === undefined || rail === undefined ? (
              <p className="muted rail-empty">No pending requests</p>
            ) : (
              <NeedsRail
                session={row.session}
                rail={rail}
                onReview={(id) => openRequest("review", id)}
                onOutput={(id) => openRequest("output", id)}
                onTask={openWorkTask}
                onDesign={openDesign}
                onSession={(s) => {
                  pick(s);
                  setPinned((p) => (p.includes(s) ? p : [...p, s]));
                }}
                onMore={() => setRailLimit(showMore)}
                waiting={waiting}
                kinds={strategies?.operator_kinds}
                picked={railPicked(railPositions, row.session)}
                onPick={(p) => setRailPositions((was) => railPickedIn(was, row.session, p))}
                onOpened={(p) => onRailOpened(row.session, p)}
                ready={card !== undefined}
                sessionName={sessionName}
                onReviewIn={(s, id) => {
                  setPinned((p) => (p.includes(s) ? p : [...p, s]));
                  nav.openSession(s, { request: { kind: "review", id } });
                }}
              />
            )}
          </aside>
          {page !== undefined && requestIdOf(page) === undefined && (
            <div className="subtab-page" role="tabpanel" id={`session-sub-${page}`} aria-label={subTabLabel(page)}>
              {row !== undefined && page === "work" && (
                <WorkPage
                  card={card}
                  root={shellRoot}
                  requests={sessionRequests}
                  refresh={branchRefresh}
                  onRequest={(id) => openRequest("review", id)}
                  selected={workTask}
                  onSelect={openWorkTask}
                  onDesign={(uid) => void openTask(uid)}
                  onDecide={openDesign}
                  onTimeline={(uid) => nav.openTimeline("task", uid)}
                  landings={requests.open ?? []}
                />
              )}
              {page === "history" &&
                (row !== undefined && other === undefined ? (
                  <SessionHistoryPanel
                    key={row.session}
                    session={row.session}
                    naming={{ name: nameFor(row), card }}
                    onJump={onHistoryJump}
                    headed={false}
                  />
                ) : (
                  <div className="history-other">
                    {row !== undefined && (
                      <p className="history-other-bar">
                        <button type="button" className="link" onClick={() => nav.openSession(row.session, { sub: "history" })}>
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
                        onRun={(id) => openRequest("output", id)}
                      />
                    )}
                  </div>
                ))}
              {row !== undefined && page === "decisions" && (
                <div className="agents-page">
                  <DecisionsPage
                    key={row.session}
                    card={card}
                    onTask={openWorkTask}
                    onDesign={openDesign}
                    onChanged={() => summarize("request", false)}
                    onSettings={() => nav.openSession(row.session, { sub: "settings" })}
                    {...(strategies === undefined ? {} : { strategies })}
                  />
                </div>
              )}
              {row !== undefined && page === "agents" && (
                <div className="agents-page">
                  <CheckoutLine card={card} place={place} />
                  <AgentsPage key={row.session} card={card} onTask={openWorkTask} />
                </div>
              )}
              {row !== undefined && page === "settings" && (
                <div className="agents-page">
                  <SettingsPage
                    key={row.session}
                    card={card}
                    name={nameFor(row)}
                    onChanged={() => summarize("request", false)}
                    onDirty={setSettingsDirty}
                    {...(strategies === undefined ? {} : { strategies })}
                  />
                </div>
              )}
            </div>
          )}
          {/* The shown session's request tabs: pages like the others, each kept mounted while its
              session is shown (a review keeps its preview and its note across a look at the
              Terminal), and hidden unless it is the sub-tab shown. */}
          {row !== undefined &&
            reqTabs.map((tab) => (
              <RequestPage
                key={tab.id}
                tab={tab}
                // Hidden too while another tab is on screen: a review the operator comes back to (from
                // the Code tab, say) re-checks its preview before Run is enabled again.
                hidden={page !== requestKey(tab.id) || !shown}
                open={requests.open}
                version={designVersion(card, tab.id, branchRefresh)}
                onClose={() => setView((v) => closeRequestTab(v, row.session, tab.id))}
                onShows={(shows) => setView((v) => withRequestTab(v, row.session, shows))}
              />
            ))}
        </div>
      </section>
    </div>
  );
}

/**
 * The sub-tab row: Terminal · Work · History · Decisions · Agents · Settings, each with its count or dot, then the
 * session's request tabs ("exec-312 · review"), each with its × — a framed button beside its tab,
 * never inside it.
 */
export function SubTabRow({
  sub,
  subs,
  tabs,
  badges,
  onPick,
  onClose,
}: {
  readonly sub: SubTab;
  /** The session's sub-tabs in row order (`subTabsOf`): the fixed six, then its request tabs. */
  readonly subs: readonly SubTab[];
  readonly tabs: readonly RequestTab[];
  readonly badges: Partial<Record<SubTab, Badge>>;
  readonly onPick: (tab: SubTab) => void;
  /** A request tab's ×: closes it. */
  readonly onClose: (id: string) => void;
}): React.JSX.Element {
  return (
    <div className="session-subtabs" role="tablist" aria-label="Session">
      {subs.map((t) => {
        const b = badges[t];
        const id = requestIdOf(t);
        const label = subTabLabel(t, tabs);
        const button = (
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
            {id !== undefined ? (
              <Explained text={EXPLAIN.sessions.tabOf(tabs.find((x) => x.id === id)?.kind ?? "request")} focusable={false}>
                {label}
              </Explained>
            ) : EXPLAIN.sessions.subTab[t] !== undefined ? (
              <Explained text={EXPLAIN.sessions.subTab[t]} focusable={false}>
                {label}
              </Explained>
            ) : (
              label
            )}
            {b !== undefined && (
              <Explained text={EXPLAIN.sessions.badge(t, b)} focusable={false} mark={b.kind === "dot"}>
                {b.kind === "count" ? (
                  <span className="subtab-count" data-alert={b.alert || undefined}>
                    {b.n}
                  </span>
                ) : (
                  <span className="needs-dot" data-tone={t === "settings" ? undefined : "failed"} aria-label="something new" />
                )}
              </Explained>
            )}
          </button>
        );
        return id === undefined ? (
          button
        ) : (
          <span key={t} className="subtab-request">
            {button}
            <button
              type="button"
              className="bar-button subtab-close"
              aria-label={`Close ${label}`}
              aria-description={EXPLAIN.sessions.requestTabClose}
              onClick={() => onClose(id)}
            >
              ×
            </button>
          </span>
        );
      })}
    </div>
  );
}

/**
 * What re-reads a design tab's design: the session card's facts of the task (its phase and its last
 * change) and the page's Refresh — every change of the feed the Work page listens to.
 */
export function designVersion(card: SessionCard | undefined, uid: string, refresh: number): string {
  const hold = card?.holds.find((h) => h.uid === uid);
  return `${hold?.phase ?? ""}:${hold?.touched_ms ?? ""}:${refresh}`;
}

/**
 * A request tab's page (the Sessions tab design, "A run request opened for review is a sub-tab of its
 * own"): the request's review, or its run's output — keyed by the request, so another request's
 * review starts from nothing (`reviewKey`). Run takes the nonce of the preview on screen, as before:
 * only where the review is drawn has changed. `onShows`: the tab shows something else (a run began:
 * its output; a decline went through: the request held as declined).
 */
export function RequestPage({
  tab,
  hidden,
  open,
  version = "",
  onClose,
  onShows,
}: {
  readonly tab: RequestTab;
  readonly hidden: boolean;
  readonly open: readonly ExecView[] | undefined;
  /** For a design tab: what re-reads the design (`designVersion`). */
  readonly version?: string;
  readonly onClose: () => void;
  readonly onShows: (shows: ReviewOverlay) => void;
}): React.JSX.Element {
  const key = requestKey(tab.id);
  if (tab.kind === "design") {
    return (
      <div className="subtab-page request-page" role="tabpanel" id={`session-sub-${key}`} aria-label={subTabLabel(key, [tab])} hidden={hidden}>
        <DesignDecision uid={tab.id} title={tab.title ?? tab.id} version={version} onClose={onClose} />
      </div>
    );
  }
  const chain = execChainId(tab.id);
  // A chain's id names no request, so it has no target here: its tab is the chain's own review.
  const reviewed = tab.kind === "review" ? reviewTarget(open, tab) : undefined;
  return (
    <div className="subtab-page request-page" role="tabpanel" id={`session-sub-${key}`} aria-label={subTabLabel(key, [tab])} hidden={hidden}>
      {/* A chain's tab is its one review, which shows its steps' output once it ran. */}
      {chain !== undefined && <ChainReview key={reviewKey(tab)} id={chain} shown={!hidden} onClose={onClose} />}
      {chain === undefined &&
        tab.kind === "review" &&
        (reviewed === undefined ? (
          <div className="overlay-body">
            <p className="muted">That request is no longer waiting.</p>
            <button type="button" className="bar-button" onClick={onClose}>
              Close
            </button>
          </div>
        ) : (
          <ReviewRun
            key={reviewKey(tab)}
            request={reviewed}
            shown={!hidden}
            onClose={onClose}
            onStarted={(id) => onShows(afterRun(id))}
            onDeclined={(v) => onShows(afterDecline(v))}
          />
        ))}
      {chain === undefined && tab.kind === "output" && <OutputView key={reviewKey(tab)} id={tab.id} onClose={onClose} />}
    </div>
  );
}

/**
 * The session's checkout, on Agents & rules: the branch its checkout is on as read (with when), else
 * how many branches its claimed tasks are on. The header says where the work lands instead.
 */
function CheckoutLine({ card, place }: { readonly card: SessionCard | undefined; readonly place: PlaceRead | undefined }): React.JSX.Element | null {
  const branch = card === undefined ? undefined : branchWords(card);
  if (branch === undefined || card === undefined) return null;
  const seen = placeOf(place);
  return (
    <p className="agents-checkout">
      <Explained text={EXPLAIN.sessions.checkout}>Checkout</Explained>:{" "}
      {card.branch !== null ? (
        <Explained text={EXPLAIN.sessions.branchSeen(seen)}>
          <code className="session-branch">{branch}</code>
          {seen !== undefined && !seen.current && <span className="muted"> (last seen)</span>}
        </Explained>
      ) : (
        <Explained text={EXPLAIN.sessions.branches}>{branch}</Explained>
      )}
    </p>
  );
}

/**
 * The one fixed header line: name · role summary · where its work lands · "N need you" in the alert colour, then
 * the `⋯` menu (*Rename*, *Shell here*, *Copy id*, *Settings…*, *End session…*), with the
 * autonomy switch's state on the line while it is on. The strategy's label opens Settings, the role
 * summary Agents, and the other-rules and approved counts Decisions, at their sections. Its height never changes, so it
 * can never change the terminal's rows from one session to the next. Where the work lands is the
 * staging branch its open tasks were started onto; the checkout's own branch is on Agents & rules.
 */
export function SessionHeader({
  row,
  card,
  name,
  need,
  count,
  onRole,
  onSettings,
  onOtherRules,
  approvedUnseen = 0,
  onApproved,
  onShell,
  onEnd,
  onRename,
  terminal,
  defaultStrategy,
  listed,
}: {
  readonly row: SessionRow;
  /** This session's terminal on screen in the pane, if any: its status, badge, Restart and ×. */
  readonly terminal?: TerminalEntry;
  /** Its checkout's latest reading: when the branch was read, and whether that read failed. */
  readonly place?: PlaceRead;
  /** The app default strategy's name: the session's own when it chose none. */
  readonly defaultStrategy?: string;
  /** The strategies listing: each one's newest version, which a task's version is compared with. */
  readonly listed?: readonly Strategy[];
  /** Open *Decisions* at *Tasks on other rules*. */
  readonly onOtherRules?: () => void;
  /** How many designs this session approved without you that you have not seen (`approvalsSeen`). */
  readonly approvedUnseen?: number;
  /** Open *Decisions* at *Approved without you*. */
  readonly onApproved?: () => void;
  readonly card: SessionCard | undefined;
  readonly name: string;
  /** A need the terminal itself shows (its input, a permission prompt), said in words. */
  readonly need: ReturnType<typeof needOf>;
  /** How many things need the operator: what the rail holds. */
  readonly count: number;
  /** Open *Agents*: what the session acts as, and its agents. */
  readonly onRole: () => void;
  /** Open *Settings*: the session's strategy, landing check and autonomy; absent, the label is plain. */
  readonly onSettings?: () => void;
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
  const watch = card?.autonomy ?? null;
  // Where the session's work lands, not the branch its checkout is on: that is under Agents & rules.
  const landsOn = card === undefined ? undefined : landsOnWords(card);
  const now = Date.now();
  const running = card === undefined ? [] : runningList(card);
  const lastAt = card === undefined ? null : lastActivity(card);
  const differ = card === undefined ? [] : strategyDiffers(card, defaultStrategy, listed);
  const ownLabel = card === undefined ? "" : strategyLabel(sessionIdentity(card, defaultStrategy, listed) ?? ownStrategy(card, defaultStrategy));
  // Each differing task, what it runs and why, for the count's description.
  const differRuns = differ.map((h) => ({
    title: h.title,
    runs: h.strategy === null ? null : strategyLabel(h.strategy.name),
    why: h.strategy === null ? (h.unreadable ?? "unknown") : h.strategy.from === "default" ? "the app default when it was claimed" : fromWords(h.strategy, row.session),
  }));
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
          <h2 data-morph-land={`session:${row.session}`}>
            {card === undefined ? (
              <span className="session-name">{name}</span>
            ) : (
              <Explained text={EXPLAIN.sessions.name(card.name, name, sessionWork(card).landings.filter((l) => l.landed > 0))} className="session-name">
                {name}
              </Explained>
            )}
          </h2>
        ) : (
          <input
            className="session-rename"
            aria-label="Session name"
            value={draft}
            placeholder={name}
            aria-description={EXPLAIN.sessions.renameField}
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
        {renameError !== undefined && draft !== null && <span className="alert-text">{renameError}</span>}
        <span className="sep">·</span>
        <button type="button" className="link" aria-description={EXPLAIN.sessions.role} onClick={onRole}>
          {card === undefined ? (
            "…"
          ) : running.length === 0 ? (
            roleWords(card)
          ) : (
            <>
              {mainAgent(card.agents)?.role ?? "no role"},{" "}
              <Explained text={EXPLAIN.sessions.running(running, now)} focusable={false}>
                {runningWords(runningAgents(card.agents))}
              </Explained>
            </>
          )}
        </button>
        {lastAt !== null && (
          <>
            <span className="sep">·</span>
            <Explained text={EXPLAIN.sessions.lastActivity} className="muted">{`last activity ${spanAgo(now - lastAt)}`}</Explained>
          </>
        )}
        {card !== undefined && (
          <>
            <span className="sep">·</span>
            {onSettings === undefined ? (
              <Explained text={EXPLAIN.sessions.ownStrategy}>{ownLabel}</Explained>
            ) : (
              <button type="button" className="link" data-own-strategy="true" aria-description={EXPLAIN.sessions.ownStrategy} onClick={onSettings}>
                {ownLabel}
              </button>
            )}
            {differ.length > 0 && (
              <>
                <span className="sep">·</span>
                <button
                  type="button"
                  className="link"
                  data-other-rules={differ.length}
                  aria-description={EXPLAIN.sessions.strategy(ownLabel, differRuns)}
                  onClick={onOtherRules ?? onRole}
                >
                  {otherRulesWords(differ.length)}
                </button>
              </>
            )}
          </>
        )}
        {landsOn !== undefined && (
          <>
            <span className="sep">·</span>
            {"branch" in landsOn ? (
              <Explained text={EXPLAIN.sessions.landsOn(landsOn.repo, landsOn.branch)}>
                lands on{" "}
                <code className="session-lands-on">
                  {landsOn.repo === null ? "" : `${landsOn.repo} · `}
                  {landsOn.branch}
                </code>
              </Explained>
            ) : (
              <Explained text={EXPLAIN.sessions.landsOnMany(landsOn.branches)}>lands on {landsOn.branches} branches</Explained>
            )}
          </>
        )}
        {approvedUnseen > 0 && (
          <>
            <span className="sep">·</span>
            <button type="button" className="link" data-approved={approvedUnseen} aria-description={EXPLAIN.sessions.approved} onClick={onApproved ?? onRole}>
              {approvedUnseen} approved without you
            </button>
          </>
        )}
        {count > 0 && (
          <>
            <span className="sep">·</span>
            <span className="needs-text">
              <Explained text={EXPLAIN.sessions.need}>{count} need you</Explained>
            </span>
          </>
        )}
        {need !== undefined && need.kind !== "requests" && (
          <span className="needs-text">
            <Explained text={EXPLAIN.sessions.needWords}>{needWords(need)}</Explained>
          </span>
        )}
        {watch !== null && watch.on && (
          <>
            <span className="sep">·</span>
            <span className="session-autonomy" data-autonomy={watch.state}>
              <Explained text={EXPLAIN.sessions.autonomyState(watch.state, watch.why)}>{autonomyWords(watch, Date.now())}</Explained>
            </span>
          </>
        )}
        {terminal !== undefined && <TerminalFacts entry={terminal} />}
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
                aria-description={EXPLAIN.sessions.rename}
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
                aria-description={EXPLAIN.sessions.shellHere}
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
                aria-description={EXPLAIN.sessions.copyId}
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
                disabled={onSettings === undefined}
                aria-description={EXPLAIN.sessions.openSettings}
                onClick={() => {
                  setMenu(false);
                  onSettings?.();
                }}
              >
                Settings…
              </button>
              <button
                type="button"
                role="menuitem"
                disabled={onEnd === undefined}
                aria-description={onEnd === undefined ? EXPLAIN.sessions.endNoTerminal : EXPLAIN.sessions.endSession}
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
        <h2>
          <Explained text={EXPLAIN.full.name(entry.spec.title)}>{entry.spec.title}</Explained>
        </h2>
        <TerminalFacts entry={entry} />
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
                aria-description={live ? EXPLAIN.sessions.endSession : EXPLAIN.sessions.endEnded}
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

/**
 * One chip: the session's name and, when it needs the operator, the waiting-for-you mark (red when all
 * it marks is a failed run not yet opened); its state as ink weight.
 */
export function Chip({
  row,
  name,
  selected,
  ink,
  dot,
  failed,
  onPick,
  onDrop,
}: {
  readonly row: SessionRow;
  readonly name: string;
  readonly selected: boolean;
  readonly ink: ReturnType<typeof inkOf>;
  readonly dot: boolean;
  /** The mark is for a failed run not yet opened, and nothing waits on the operator. */
  readonly failed?: boolean;
  readonly onPick: () => void;
  /** An ended chip's ×: drops the chip, and does nothing to its session. */
  readonly onDrop: (() => void) | undefined;
}): React.JSX.Element {
  return (
    <span className="session-chip" data-ink={ink.kind} data-selected={selected || undefined}>
      <button type="button" role="tab" aria-selected={selected} className="chip-pick" onClick={onPick}>
        {dot && (
          <Explained text={EXPLAIN.sessions.chipDot} focusable={false} mark>
            <span className="needs-dot" data-tone={failed ? "failed" : undefined} aria-label="needs you" />
          </Explained>
        )}
        <Explained text={EXPLAIN.full.name(name)} focusable={false} className="chip-name" data={{ "data-morph-land": `session:${row.session}` }}>
          {name}
        </Explained>
        {ink.kind === "stalled" && (
          <Explained text={EXPLAIN.sessions.chipStalled} focusable={false}>
            <span className="chip-stalled">{ink.text}</span>
          </Explained>
        )}
      </button>
      {onDrop !== undefined && (
        <button type="button" className="chip-drop" aria-label={`Drop ${name} from the strip`} aria-description={EXPLAIN.sessions.chipDrop} onClick={onDrop}>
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
        <button type="button" className="more-row" onClick={() => onPick(r)}>
          <span className="more-name">{name(r)}</span>
          <span className="muted">
            {r.live
              ? stale.includes(r) && r.seenAt !== null
                ? `not seen since ${new Date(r.seenAt).toLocaleDateString()}`
                : "live"
              : (
                <>
                  {r.endedAt === null ? "" : clock(r.endedAt)}{" "}
                  <Explained text={EXPLAIN.sessions.ended} focusable={false}>
                    {endedWhy(r.endReason)}
                  </Explained>
                </>
              )}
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
            <h3>
              <Explained text={EXPLAIN.sessions.moreLive}>Live</Explained>
            </h3>
            <ul>
              {live.filter(hit).map((r) => (
                <Row key={r.session} r={r} />
              ))}
            </ul>
          </>
        )}
        {stale.filter(hit).length > 0 && (
          <>
            <h3>
              <Explained text={EXPLAIN.sessions.notSeenSince}>Not seen since…</Explained>
            </h3>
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
