import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore, type KeyboardEvent as ReactKeyboardEvent } from "react";

import type { NotifyRecord } from "@jkb/core";

import { AppearanceDialog } from "./appearance/AppearanceDialog";
import { DaemonStatus } from "./DaemonStatus";
import { ExplainCard } from "./ExplainCard";
import { Explained } from "./Explained";
import { EXPLAIN } from "./explain";
import { PageFindBar } from "./find/FindBar";
import { FindProvider } from "./find/FindProvider";
import { CheckoutSessionsProvider } from "./code/CheckoutSessions";
import { RecentRepoProvider } from "./sessions/RecentRepo";
import { RequestsProvider, useRequests } from "./executions/RequestsProvider";
import {
  BackHistory,
  NavigationContext,
  backTitle,
  isBackKey,
  opensSubTab,
  type CodeRequest,
  type DesignAt,
  type DesignRequest,
  type Navigation,
  type SessionAt,
  type SessionRequest,
  type SetupRequest,
  type TimelineRequest,
  type TimelineScope,
} from "./navigation";
import { NeedsInputProvider, useNeedsInput } from "./sessions/NeedsInputProvider";
import { restoreOf } from "./sessions/work";
import { dottedSessions } from "./sessions/workspace";
import { ContainerNeedsContext, useContainerNeeds, type ContainerNeed, type ContainerNeeds } from "./setup/containerNeeds";
import { NeedDot } from "./setup/NeedDot";
import { DEFAULT_TAB, TABS, tabForKey, type SetupSection, type TabId } from "./tabs";
import type { Placement } from "./terminal/state";
import { TerminalProvider } from "./terminal/TerminalProvider";
import { CodeTab } from "./tabs/CodeTab";
import { DesignTab } from "./tabs/DesignTab";
import { TasksTab } from "./tabs/TasksTab";
import { SessionsTab } from "./tabs/SessionsTab";
import { SetupTab } from "./tabs/SetupTab";
import { ShellsTab } from "./tabs/ShellsTab";

const PANES: Record<TabId, () => React.JSX.Element> = {
  sessions: SessionsTab,
  tasks: TasksTab,
  design: DesignTab,
  code: CodeTab,
  shells: ShellsTab,
  setup: SetupTab,
};

export function App(): React.JSX.Element {
  // The tab on screen lives above the terminals, so opening or selecting a session's terminal in
  // the Sessions pane (or a shell in the Shells tab) brings that tab forward from wherever it was asked for (*Play* in the Design
  // tab, *Contribute* in Setup's Workflows), with no caller having to remember it. Every window
  // opens on Sessions (the shell design, "Five tabs, in order of use, and Setup"): the tab a
  // previous window last showed is not kept.
  const [active, setActive] = useState<TabId>(DEFAULT_TAB);
  // Read by the jumps, which may run before a render has passed the new tab down.
  const activeNow = useRef(active);
  const show = useCallback((tab: TabId) => {
    activeNow.current = tab;
    setActive(tab);
  }, []);
  // *Back*'s history, the window's only: every jump below goes through `jump`, which records where
  // the operator was when it leaves their tab (navigation.ts).
  const [history] = useState(() => new BackHistory());
  const jump = useCallback(
    (tab: TabId, within = false) => {
      history.jump(activeNow.current, tab, within);
      show(tab);
    },
    [history, show],
  );
  // A launch or resume that brings the Sessions tab forward is a jump like any other, and so is a
  // shell opened from elsewhere (*Shell here*) bringing the Shells tab forward.
  const showTerminal = useCallback((placement: Placement) => jump(placement === "pane" ? "sessions" : "shells"), [jump]);
  // What about the container needs the operator, as Setup's Container section last read it: the
  // Setup tab's dot and its Container section's dot both draw it (setup/containerNeeds.ts).
  const [need, setNeed] = useState<ContainerNeed | undefined>(undefined);
  const containerNeeds = useMemo<ContainerNeeds>(() => ({ need, report: setNeed }), [need]);
  // *jkb ▸ Appearance…* (Cmd/Ctrl+,): main asks the window in front to open the dialog.
  const [appearance, setAppearance] = useState(false);
  useEffect(() => window.jkb.appearance.onOpen(() => setAppearance(true)), []);
  const closeAppearance = useCallback(() => setAppearance(false), []);
  // The app's one hover card sits at the root, outside every pane: nothing scrolled or clipped can
  // cut it off (the shell design, "A link and an explanation look different").
  return (
    <>
      <TerminalProvider onShow={showTerminal}>
        <NeedsInputProvider>
          <RequestsProvider>
            <ContainerNeedsContext.Provider value={containerNeeds}>
              <RecentRepoProvider>
                <CheckoutSessionsProvider>
                  <Shell active={active} show={show} jump={jump} history={history} />
                </CheckoutSessionsProvider>
              </RecentRepoProvider>
            </ContainerNeedsContext.Provider>
          </RequestsProvider>
        </NeedsInputProvider>
        {appearance && <AppearanceDialog onClose={closeAppearance} />}
      </TerminalProvider>
      <ExplainCard />
    </>
  );
}

/** *Back*, in the top bar beside the daemon's status: disabled with nothing to go back to. */
function BackButton({ history, onBack }: { readonly history: BackHistory; readonly onBack: () => void }): React.JSX.Element {
  // The tooltip, or "" with nothing to go back to: a string, so it re-renders only when it changes.
  const title = useSyncExternalStore(history.subscribe, history.snapshot, history.snapshot);
  return (
    <button
      type="button"
      className="back-button"
      onClick={onBack}
      disabled={title === ""}
      title={title === "" ? backTitle(undefined) : title}
      aria-label={title === "" ? "Back" : title}
    >
      ← Back
    </button>
  );
}

/** The id of a tab's dot, which describes the tab (its name stays the tab's label). */
const dotId = (tab: TabId): string => `tab-${tab}-needs`;

/** What a tab's needs-you mark reads: the sessions that carry one, and what about the container needs you. */
export interface Dots {
  readonly dotted: ReadonlySet<string>;
  readonly need: ContainerNeed | undefined;
  /** Every dotted session's mark is a failed run not yet opened: nothing waits on the operator. */
  readonly failedOnly?: boolean;
}

/**
 * The tabs' marks from what needs the operator: the sessions dotted by a notification, a waiting run
 * request or a failed run not yet opened (`unseen`), and the container's need. `failedOnly` when
 * every dotted session is dotted only by an unseen failure, so the Sessions mark is red.
 */
export function tabDots(
  records: readonly NotifyRecord[],
  pending: ReadonlyMap<string, number>,
  unseen: ReadonlySet<string>,
  need: ContainerNeed | undefined,
): Dots {
  const dotted = dottedSessions(records, pending, unseen);
  const waiting = dottedSessions(records, pending, new Set<string>());
  return { dotted, need, failedOnly: dotted.size > 0 && waiting.size === 0 };
}

/** Whether `tab` carries a needs-you mark now. */
export function hasDot(tab: TabId, { dotted, need }: Dots): boolean {
  return (tab === "sessions" && dotted.size > 0) || (tab === "setup" && need !== undefined);
}

/**
 * A tab's needs-you mark (a yellow square; red when all it marks is a failed run: a session's not yet
 * opened, or the container's last Build or Verify),
 * hidden from the tab's name (the tab is still called "Sessions" or "Setup") and read as its
 * description instead. Sessions: every session whose chip carries one (a run request
 * waiting, a notification awaiting the operator's input or permission, a failed run not yet opened).
 * Setup: the container needs the operator (it does not run, or its last Verify failed), which the
 * Container tab used to show by being a tab of its own (the shell design, "A dot when the container
 * needs you").
 */
export function TabDot({ tab, dots }: { readonly tab: TabId; readonly dots: Dots }): React.JSX.Element | null {
  if (!hasDot(tab, dots)) return null;
  const { dotted, need } = dots;
  if (tab === "setup" && need !== undefined) {
    return (
      <Explained text={EXPLAIN.app.setupDot(need)} focusable={false} mark>
        <NeedDot id={dotId(tab)} need={need} />
      </Explained>
    );
  }
  const said = dotted.size === 1 ? "1 session needs you" : `${dotted.size} sessions need you`;
  return (
    <Explained text={EXPLAIN.app.tabDot(dotted.size)} focusable={false} mark>
      <span id={dotId(tab)} className="needs-dot" data-tone={dots.failedOnly ? "failed" : undefined} aria-hidden="true" aria-label={said} />
    </Explained>
  );
}

function Shell({
  active,
  show,
  jump,
  history,
}: {
  readonly active: TabId;
  /** Show a tab, recording nothing: a tab click, ⌘1…n, and *Back* itself. */
  readonly show: (tab: TabId) => void;
  /** Show a tab as a jump: recorded for *Back* when it leaves the tab on screen. */
  readonly jump: (tab: TabId, within?: boolean) => void;
  readonly history: BackHistory;
}): React.JSX.Element {
  const [designRequest, setDesignRequest] = useState<DesignRequest | undefined>(undefined);
  const [timelineRequest, setTimelineRequest] = useState<TimelineRequest | undefined>(undefined);
  const [sessionRequest, setSessionRequest] = useState<SessionRequest | undefined>(undefined);
  const [setupRequest, setSetupRequest] = useState<SetupRequest | undefined>(undefined);
  const [codeRequest, setCodeRequest] = useState<CodeRequest | undefined>(undefined);
  const { records } = useNeedsInput();
  const { need } = useContainerNeeds();
  const requests = useRequests();
  const dots = useMemo(
    () => tabDots(records, requests.pendingSessions, requests.unseenSessions, need),
    [records, requests.pendingSessions, requests.unseenSessions, need],
  );
  const tabRefs = useRef(new Map<TabId, HTMLButtonElement>());

  const select = useCallback(
    (tab: TabId, focus: boolean) => {
      show(tab);
      if (focus) tabRefs.current.get(tab)?.focus();
    },
    [show],
  );

  // The four requests a jump (or *Back*) makes of a tab; showing the tab is the caller's.
  const askDesign = useCallback((uid: string, at: DesignAt | undefined) => {
    const where = { ...(at?.span === undefined ? {} : { span: at.span }), ...(at?.task === undefined ? {} : { task: at.task }) };
    setDesignRequest((r) => ({ uid, seq: (r?.seq ?? 0) + 1, ...where }));
  }, []);
  const askTimeline = useCallback((scope: TimelineScope, id: string) => {
    setTimelineRequest((r) => ({ scope, id, seq: (r?.seq ?? 0) + 1 }));
  }, []);
  const askSession = useCallback((session: string, at: SessionAt | undefined) => {
    const where = {
      ...(at?.sub === undefined ? {} : { sub: at.sub }),
      ...(at?.task === undefined ? {} : { task: at.task }),
      ...(at?.timeline === undefined ? {} : { timeline: at.timeline }),
      ...(at?.request === undefined ? {} : { request: at.request }),
    };
    setSessionRequest((r) => ({ session, seq: (r?.seq ?? 0) + 1, ...where }));
  }, []);
  const askSetup = useCallback((section: SetupSection) => {
    setSetupRequest((r) => ({ section, seq: (r?.seq ?? 0) + 1 }));
  }, []);

  /** *Back*: the place the last jump left, restored as it was, recording nothing. */
  const back = useCallback(() => {
    const place = history.back();
    if (place === undefined) return;
    if (place.tab === "design" && place.design !== undefined) askDesign(place.design, place);
    // A session's place is restored as one request, its timeline included or not (`restoreOf`): what
    // History showed when the jump left is what it shows again. With no session, the timeline alone.
    if (place.tab === "sessions") {
      const ask = restoreOf(place);
      if (ask.kind === "session") askSession(ask.session, ask.at);
      if (ask.kind === "timeline") askTimeline(ask.scope, ask.id);
    }
    // Setup's place is its section: *Back* lands in the section the jump left.
    if (place.tab === "setup" && place.section !== undefined) askSetup(place.section);
    show(place.tab);
  }, [history, askDesign, askSession, askTimeline, askSetup, show]);

  const navigation = useMemo<Navigation>(
    () => ({
      active,
      goTo: jump,
      openDesign: (uid, at) => {
        askDesign(uid, at);
        jump("design");
      },
      designRequest,
      openTimeline: (scope, id) => {
        askTimeline(scope, id);
        jump("sessions", true);
      },
      timelineRequest,
      openSession: (session, at) => {
        askSession(session, at);
        const within = opensSubTab(at);
        jump("sessions", within);
      },
      sessionRequest,
      openSetup: (section) => {
        askSetup(section);
        jump("setup");
      },
      setupRequest,
      openCode: (at) => {
        setCodeRequest((r) => ({ ...at, seq: (r?.seq ?? 0) + 1 }));
        jump("code");
      },
      codeRequest,
      here: (place, exists) => history.report(place, exists),
      back,
    }),
    [active, jump, askDesign, askTimeline, askSession, askSetup, designRequest, timelineRequest, sessionRequest, setupRequest, codeRequest, history, back],
  );

  // ⌘[ from anywhere in the window, ahead of any field or terminal that would take the key.
  useEffect(() => {
    const onKey = (e: KeyboardEvent): void => {
      if (!isBackKey(e)) return;
      e.preventDefault();
      e.stopPropagation();
      back();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [back]);

  // Cmd/Ctrl+1…n from anywhere in the window, in the tabs' order: Sessions is Cmd+1.
  useEffect(() => {
    const onKey = (e: KeyboardEvent): void => {
      if (!(e.metaKey || e.ctrlKey) || e.altKey || e.shiftKey) return;
      const tab = tabForKey(active, e.key, { mod: true });
      if (tab !== undefined) {
        e.preventDefault();
        select(tab, false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [active, select]);

  const onTabKey = (e: ReactKeyboardEvent<HTMLDivElement>): void => {
    const tab = tabForKey(active, e.key);
    if (tab !== undefined) {
      e.preventDefault();
      select(tab, true);
    }
  };

  return (
    <NavigationContext.Provider value={navigation}>
      {/* Find in page: one bar for the window, in the top bar, and its keys (find/keys.ts). */}
      <FindProvider>
        <div className="shell">
          <header className="topbar">
            <span className="wordmark">Code Factory</span>
            <div className="tablist" role="tablist" aria-label="Sections" onKeyDown={onTabKey}>
              {TABS.map((t) => (
                <button
                  key={t.id}
                  ref={(el) => {
                    if (el) tabRefs.current.set(t.id, el);
                    else tabRefs.current.delete(t.id);
                  }}
                  type="button"
                  role="tab"
                  id={`tab-${t.id}`}
                  className="tab"
                  aria-selected={active === t.id}
                  aria-controls={`pane-${t.id}`}
                  aria-describedby={hasDot(t.id, dots) ? dotId(t.id) : undefined}
                  tabIndex={active === t.id ? 0 : -1}
                  onClick={() => select(t.id, false)}
                >
                  {t.label}
                  <TabDot tab={t.id} dots={dots} />
                </button>
              ))}
            </div>
            <BackButton history={history} onBack={back} />
            <PageFindBar />
            <DaemonStatus />
          </header>
          <main className="panes">
            {TABS.map((t) => {
              const Pane = PANES[t.id];
              // Every pane stays mounted and only the active one is shown, so a pane keeps its state
              // (an open document, a scrolled list) across tab switches.
              return (
                <section
                  key={t.id}
                  id={`pane-${t.id}`}
                  className="pane"
                  role="tabpanel"
                  aria-labelledby={`tab-${t.id}`}
                  data-tab={t.id}
                  hidden={active !== t.id}
                >
                  <Pane />
                </section>
              );
            })}
          </main>
        </div>
      </FindProvider>
    </NavigationContext.Provider>
  );
}
