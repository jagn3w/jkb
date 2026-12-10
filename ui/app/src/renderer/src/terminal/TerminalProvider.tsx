import { createContext, useCallback, useContext, useEffect, useMemo, useReducer, useRef, useState } from "react";

import {
  DEFAULT_TARGET,
  defaultCwd,
  type TerminalRoots,
  type TerminalSpec,
  type TerminalTarget,
} from "../../../shared/terminal";
import { Bay } from "./geometry";
import { TerminalEventRouter } from "./router";
import { TerminalSession, themeFromTokens } from "./session";
import { INITIAL_STATE, planOpen, reduce, visibleIn, type Placement, type TerminalsState } from "./state";

/** What opening a terminal may say beyond its spec and placement. */
export interface OpenOptions {
  /** It runs its program this one time, with no Restart (`canRerun`): the Container tab's actions. */
  readonly once?: boolean;
  /**
   * Default true: the person asked for it, so it is selected, shown (a pane terminal brings the
   * Sessions tab forward) and focused. `false` (a re-attach, which nobody clicked) selects it in its
   * placement and leaves the tab and the focus where they are.
   */
  readonly focus?: boolean;
}

/**
 * The integrated terminal, as every tab sees it (D53.10). A caller builds a `TerminalSpec` (from
 * CLI output, usually) and opens it in the Sessions pane (a Claude session) or the drawer (a shell);
 * the terminal knows nothing of Claude or jkb.
 */
export interface TerminalsApi {
  readonly state: TerminalsState;
  /** Where terminals run, once main has said; `undefined` until then. */
  readonly roots: TerminalRoots | undefined;
  /**
   * Open a terminal from `spec` in `placement`. A spec naming a `sessionUuid` that an open terminal
   * is still running shows that terminal instead of starting a second; one whose program has ended
   * runs `spec` in that terminal (`planOpen`). Returns the terminal's key.
   */
  open(spec: TerminalSpec, placement: Placement, options?: OpenOptions): number;
  /** Open the target's login shell in its default directory (the drawer's "+"). */
  openShell(target?: TerminalTarget): void;
  /**
   * Close the terminal. A running program is ended first and the tab goes once that is confirmed;
   * if it is not, the tab stays, saying the program may still be running, and closing it again
   * forgets it.
   */
  close(key: number): void;
  /**
   * The person selects a terminal: it comes to the front of its placement and takes the focus (and a
   * pane terminal brings the Sessions tab forward). With `{ focus: false }`, which nobody clicked, it
   * only comes to the front of its placement: the focus and the tab stay where they are.
   */
  select(key: number, options?: { readonly focus?: boolean }): void;
  /**
   * Watch `el`, the area `placement` draws its terminals in: its size, once settled, is every one
   * of their sizes (`geometry.ts`). Answers the function that stops watching.
   */
  observe(placement: Placement, el: HTMLElement): () => void;
  setDrawer(open: boolean): void;
  toggleDrawer(): void;
  /** Run the terminal's spec again (after it exited, say). */
  restart(key: number): void;
  /**
   * Run `spec` in the terminal `key` from now on (a session re-attached after a container rebuild,
   * D53.9). `false` when that terminal is gone.
   */
  relaunch(key: number, spec: TerminalSpec): boolean;
  session(key: number): TerminalSession | undefined;
}

const TerminalsContext = createContext<TerminalsApi | undefined>(undefined);

export function useTerminals(): TerminalsApi {
  const api = useContext(TerminalsContext);
  if (api === undefined) throw new Error("useTerminals outside <TerminalProvider>");
  return api;
}

/** Whether `e` is the drawer's shortcut, Ctrl+` (VS Code's, and free on macOS where Cmd+` is not). */
export function isDrawerShortcut(e: { key: string; ctrlKey: boolean; metaKey: boolean; altKey: boolean; shiftKey: boolean }): boolean {
  return e.key === "`" && e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey;
}

/**
 * `onShowPane`: bring the Sessions tab forward, called whenever the person opens or selects a pane
 * terminal, so every launch path shows its session without each caller remembering to.
 */
export function TerminalProvider({
  children,
  onShowPane,
}: {
  readonly children: React.ReactNode;
  readonly onShowPane?: () => void;
}): React.JSX.Element {
  const [state, dispatch] = useReducer(reduce, INITIAL_STATE);
  const [roots, setRoots] = useState<TerminalRoots | undefined>(undefined);
  const stateRef = useRef(state);
  stateRef.current = state;
  const sessions = useRef(new Map<number, TerminalSession>());
  /** Each session's placement, recorded with the session itself, so a placement's members never wait on a render. */
  const placements = useRef(new Map<number, Placement>());
  const router = useRef<TerminalEventRouter | undefined>(undefined);
  const nextKey = useRef(1);
  const showPane = useRef(onShowPane);
  showPane.current = onShowPane;

  // One size per placement, shared by its terminals: measured from the visible one, given to the
  // rest (`geometry.ts`).
  const bays = useRef<Record<Placement, Bay<TerminalSession>> | undefined>(undefined);
  if (bays.current === undefined) {
    const bay = (placement: Placement): Bay<TerminalSession> =>
      new Bay(
        () => [...sessions.current].filter(([key]) => placements.current.get(key) === placement).map(([, s]) => s),
        () => {
          const key = visibleIn(stateRef.current, placement);
          return key === undefined ? undefined : sessions.current.get(key);
        },
      );
    bays.current = { drawer: bay("drawer"), pane: bay("pane") };
  }

  // Focus moves only when the person selects a terminal (`state.focus`), after the render that
  // shows it: a hidden element cannot take the focus.
  const focused = useRef(state.focus);
  useEffect(() => {
    const want = state.focus;
    if (want === undefined || want === focused.current) return;
    focused.current = want;
    for (const [key, session] of sessions.current) if (key !== want.key) session.focus(false);
    sessions.current.get(want.key)?.focus();
  }, [state.focus]);

  // The bridge is reached only from effects and handlers, never during render.
  useEffect(() => {
    const r = new TerminalEventRouter(
      (listener) => window.jkb.terminal.onEvent(listener),
      (id, chars) => window.jkb.terminal.ack(id, chars),
    );
    router.current = r;
    let live = true;
    window.jkb.info().then(
      (info) => {
        if (live) setRoots(info.terminal);
      },
      () => undefined,
    );
    const all = sessions.current;
    const areas = bays.current;
    return () => {
      live = false;
      for (const s of all.values()) s.dispose();
      all.clear();
      if (areas !== undefined) for (const b of Object.values(areas)) b.dispose();
      r.dispose();
      router.current = undefined;
    };
  }, []);

  // The terminal follows the app between light and dark.
  useEffect(() => {
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = (): void => {
      const theme = themeFromTokens();
      for (const s of sessions.current.values()) s.setTheme(theme);
    };
    media.addEventListener("change", onChange);
    return () => media.removeEventListener("change", onChange);
  }, []);

  /**
   * The ONE way a terminal's program starts again: the reducer's `restart` decides, and the program
   * starts only when it changed the state (a run-once terminal's restart changes nothing). Restart,
   * relaunch and `open`'s relaunch of an ended session all come through here. `override`: the
   * person's explicit act, which starts even beside a program that may still be running.
   */
  const rerun = useCallback((key: number, spec: TerminalSpec, override = false): boolean => {
    const session = sessions.current.get(key);
    const action = { type: "restart", key, spec } as const;
    if (session === undefined || reduce(stateRef.current, action) === stateRef.current) return false;
    dispatch(action);
    void session.start(spec, override ? { override: true } : undefined);
    return true;
  }, []);

  /** The person selects `key`: to the front of its placement, focused, and a pane's tab shown. */
  const select = useCallback((key: number, options: { readonly focus?: boolean } = {}): void => {
    const entry = stateRef.current.entries.find((e) => e.key === key);
    if (entry === undefined) return;
    const asked = options.focus !== false;
    dispatch({ type: "select", key, focus: asked });
    if (entry.placement === "pane" && asked) showPane.current?.();
  }, []);

  const open = useCallback((spec: TerminalSpec, placement: Placement, options: OpenOptions = {}): number => {
    const asked = options.focus !== false;
    const plan = planOpen(stateRef.current, spec);
    if (plan.kind === "show" || plan.kind === "relaunch") {
      const { key } = plan.entry;
      if (plan.kind === "relaunch") rerun(key, spec);
      if (asked) select(key);
      return key;
    }
    const r = router.current;
    const bay = bays.current?.[placement];
    if (r === undefined || bay === undefined) throw new Error("the terminal is not ready");
    const key = nextKey.current++;
    const session = new TerminalSession(r, (status) => dispatch({ type: "status", key, status }), {
      size: () => bay.whenKnown(),
      opened: () => bay.opened(),
    });
    // A placement already measured gives the new terminal its size before it is ever drawn.
    if (bay.current !== undefined) session.resize(bay.current);
    sessions.current.set(key, session);
    placements.current.set(key, placement);
    dispatch({ type: "open", key, spec, placement, once: options.once === true, focus: asked });
    if (placement === "pane" && asked) showPane.current?.();
    void session.start(spec);
    return key;
  }, [rerun, select]);

  const observe = useCallback((placement: Placement, el: HTMLElement): (() => void) => {
    const bay = bays.current?.[placement];
    if (bay === undefined) return () => undefined;
    const observer = new ResizeObserver(() => bay.changed());
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  const openShell = useCallback(
    (target: TerminalTarget = DEFAULT_TARGET): void => {
      if (roots === undefined) return;
      // Titled for what it runs, not where: the badge says where.
      open({ target, cwd: defaultCwd(target, roots), argv: [], title: "shell" }, "drawer");
    },
    [open, roots],
  );

  const close = useCallback((key: number): void => {
    const entry = stateRef.current.entries.find((e) => e.key === key);
    const session = sessions.current.get(key);
    const forget = (): void => {
      void session?.dispose();
      sessions.current.delete(key);
      placements.current.delete(key);
      dispatch({ type: "close", key });
    };
    if (entry === undefined || session === undefined) return forget();
    if (entry.status.kind === "closing") return; // Its end is on its way.
    if (entry.status.kind !== "running" && entry.status.kind !== "starting") return forget();
    // A running program is ended first; the tab is the record of an end that was not confirmed.
    dispatch({ type: "status", key, status: { kind: "closing" } });
    void session.end().then((end) => {
      if (end === undefined || end.confirmed) return forget();
      dispatch({ type: "status", key, status: { kind: "failed", error: end.detail, mayBeRunning: true } });
    });
  }, []);

  const restart = useCallback(
    (key: number): void => {
      const entry = stateRef.current.entries.find((e) => e.key === key);
      if (entry !== undefined) rerun(key, entry.spec, true);
    },
    [rerun],
  );

  const relaunch = useCallback((key: number, spec: TerminalSpec): boolean => rerun(key, spec), [rerun]);

  const toggleDrawer = useCallback(() => dispatch({ type: "toggleDrawer" }), []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent): void => {
      if (isDrawerShortcut(e)) {
        e.preventDefault();
        toggleDrawer();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [toggleDrawer]);

  const api = useMemo<TerminalsApi>(
    () => ({
      state,
      roots,
      open,
      openShell,
      close,
      select,
      observe,
      setDrawer: (o) => dispatch({ type: "drawer", open: o }),
      toggleDrawer,
      restart,
      relaunch,
      session: (key) => sessions.current.get(key),
    }),
    [state, roots, open, openShell, close, select, observe, toggleDrawer, restart, relaunch],
  );

  return <TerminalsContext.Provider value={api}>{children}</TerminalsContext.Provider>;
}
