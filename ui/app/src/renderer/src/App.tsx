import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore, type KeyboardEvent as ReactKeyboardEvent } from "react";

import { DaemonStatus } from "./DaemonStatus";
import { ExplainCard } from "./ExplainCard";
import { Explained } from "./Explained";
import { EXPLAIN } from "./explain";
import { RequestsProvider, useRequests } from "./executions/RequestsProvider";
import {
  BackHistory,
  NavigationContext,
  backTitle,
  isBackKey,
  opensSubTab,
  type DesignAt,
  type DesignRequest,
  type Navigation,
  type SessionAt,
  type SessionRequest,
  type TimelineRequest,
  type TimelineScope,
} from "./navigation";
import { NeedsInputProvider, useNeedsInput } from "./sessions/NeedsInputProvider";
import { restoreOf } from "./sessions/work";
import { dottedSessions } from "./sessions/workspace";
import { DEFAULT_TAB, TABS, isTabId, tabForKey, type TabId } from "./tabs";
import type { Placement } from "./terminal/state";
import { TerminalProvider } from "./terminal/TerminalProvider";
import { ContainerTab } from "./tabs/ContainerTab";
import { DesignTab } from "./tabs/DesignTab";
import { SessionsTab } from "./tabs/SessionsTab";
import { ShellsTab } from "./tabs/ShellsTab";
import { WorkflowsTab } from "./tabs/WorkflowsTab";

/** The last tab, a per-window convenience: the only kind of state the app keeps itself (D53.1). */
const LAST_TAB_KEY = "jkb.app.lastTab";

function loadLastTab(): TabId {
  try {
    const stored = window.localStorage.getItem(LAST_TAB_KEY);
    return isTabId(stored) ? stored : DEFAULT_TAB;
  } catch {
    return DEFAULT_TAB;
  }
}

function saveLastTab(tab: TabId): void {
  try {
    window.localStorage.setItem(LAST_TAB_KEY, tab);
  } catch {
    // Storage unavailable: the app opens on the default tab next time, which is fine.
  }
}

const PANES: Record<TabId, () => React.JSX.Element> = {
  design: DesignTab,
  workflows: WorkflowsTab,
  container: ContainerTab,
  sessions: SessionsTab,
  shells: ShellsTab,
};

export function App(): React.JSX.Element {
  // The tab on screen lives above the terminals, so opening or selecting a session's terminal in
  // the Sessions pane (or a shell in the Shells tab) brings that tab forward from wherever it was asked for (*Play* in the Design
  // tab, *Contribute* in Workflows), with no caller having to remember it.
  const [active, setActive] = useState<TabId>(loadLastTab);
  // Read by the jumps, which may run before a render has passed the new tab down.
  const activeNow = useRef(active);
  const show = useCallback((tab: TabId) => {
    activeNow.current = tab;
    setActive(tab);
    saveLastTab(tab);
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
  // The app's one hover card sits at the root, outside every pane: nothing scrolled or clipped can
  // cut it off (the shell design, "A link and an explanation look different").
  return (
    <>
      <TerminalProvider onShow={showTerminal}>
        <NeedsInputProvider>
          <RequestsProvider>
            <Shell active={active} show={show} jump={jump} history={history} />
          </RequestsProvider>
        </NeedsInputProvider>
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

/**
 * The red dot on the Sessions tab: every session whose chip carries one (a run request waiting, a
 * notification awaiting the operator's input or permission, a failed run not yet opened). Hidden
 * from the tab's name, so the tab is still called "Sessions", and read as its description instead.
 */
function TabDot({ tab, dotted }: { readonly tab: TabId; readonly dotted: ReadonlySet<string> }): React.JSX.Element | null {
  if (tab !== "sessions" || dotted.size === 0) return null;
  const said = dotted.size === 1 ? "1 session needs you" : `${dotted.size} sessions need you`;
  return (
    <Explained text={EXPLAIN.app.tabDot(dotted.size)} focusable={false} mark>
      <span id={dotId(tab)} className="needs-dot" aria-hidden="true" aria-label={said} />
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
  /** Show a tab, recording nothing: a tab click, ⌘1…5, and *Back* itself. */
  readonly show: (tab: TabId) => void;
  /** Show a tab as a jump: recorded for *Back* when it leaves the tab on screen. */
  readonly jump: (tab: TabId, within?: boolean) => void;
  readonly history: BackHistory;
}): React.JSX.Element {
  const [designRequest, setDesignRequest] = useState<DesignRequest | undefined>(undefined);
  const [timelineRequest, setTimelineRequest] = useState<TimelineRequest | undefined>(undefined);
  const [sessionRequest, setSessionRequest] = useState<SessionRequest | undefined>(undefined);
  const { records } = useNeedsInput();
  const requests = useRequests();
  const dotted = useMemo(
    () => dottedSessions(records, requests.pendingSessions, requests.unseenSessions),
    [records, requests.pendingSessions, requests.unseenSessions],
  );
  const tabRefs = useRef(new Map<TabId, HTMLButtonElement>());

  const select = useCallback(
    (tab: TabId, focus: boolean) => {
      show(tab);
      if (focus) tabRefs.current.get(tab)?.focus();
    },
    [show],
  );

  // The three requests a jump (or *Back*) makes of a tab; showing the tab is the caller's.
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
    show(place.tab);
  }, [history, askDesign, askSession, askTimeline, show]);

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
      here: (place, exists) => history.report(place, exists),
      back,
    }),
    [active, jump, askDesign, askTimeline, askSession, designRequest, timelineRequest, sessionRequest, history, back],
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

  // Cmd/Ctrl+1…5 from anywhere in the window.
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
                aria-describedby={t.id === "sessions" && dotted.size > 0 ? dotId(t.id) : undefined}
                tabIndex={active === t.id ? 0 : -1}
                onClick={() => select(t.id, false)}
              >
                {t.label}
                <TabDot tab={t.id} dotted={dotted} />
              </button>
            ))}
          </div>
          <BackButton history={history} onBack={back} />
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
    </NavigationContext.Provider>
  );
}
