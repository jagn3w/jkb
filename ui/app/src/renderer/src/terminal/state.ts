//! The integrated terminal's window state, as a reducer: which terminals are open, where each is
//! shown (the drawer, or the Sessions pane), which one is in front in each, which one the person
//! last selected, and how each one stands.
//
// Pure (no React, no DOM, no bridge), so the placement rules are tested without a window. The
// PTYs are main's and the xterm instances are `session.ts`'s; this only says what to draw.

import type { TerminalSpec } from "../../../shared/terminal";

/**
 * Where a terminal is shown, fixed when it opens. The Sessions tab's **pane** holds every session
 * the app launches (*Play*, *Discuss*, *Resume*, *New prompt*, *Contribute*, re-attach); the bottom
 * **drawer** holds the login shells (*New terminal*, *Shell here*) and the Container tab's `run.sh`
 * actions (the integrated terminal design, "Claude sessions live in the Sessions pane; the drawer
 * is for shells"). Nothing moves a terminal between the two, so its host element is never
 * re-parented once placed.
 */
export type Placement = "drawer" | "pane";

/** How a terminal stands. */
export type TerminalStatus =
  | { readonly kind: "starting" }
  | { readonly kind: "running" }
  /** Its tab was closed and its program is being ended; the tab goes once that is confirmed. */
  | { readonly kind: "closing" }
  | { readonly kind: "exited"; readonly exitCode: number; readonly signal?: number }
  /**
   * `mayBeRunning`: its program's end was not confirmed (a close, or a start refused because of
   * one), so it may still be running.
   */
  | { readonly kind: "failed"; readonly error: string; readonly mayBeRunning?: boolean };

export interface TerminalEntry {
  /** The renderer's id for this terminal; it outlives restarts (each of which is a new PTY). */
  readonly key: number;
  readonly spec: TerminalSpec;
  readonly placement: Placement;
  readonly status: TerminalStatus;
  /**
   * Run once, for its caller: no Restart and no relaunch (`canRerun`). The Container tab's buttons
   * open these: a rerun of `run.sh --rm` would skip the tab's confirmation and its status read.
   */
  readonly once?: boolean;
}

export interface TerminalsState {
  readonly entries: readonly TerminalEntry[];
  /** The drawer's front terminal. */
  readonly active: number | undefined;
  /** The Sessions pane's selected terminal. */
  readonly pane: number | undefined;
  /**
   * Opened only by the person: a drawer terminal they asked for (its "+", *Shell here*, a Container
   * action), a click on a drawer tab, the toggle. Nothing that opens in the pane opens it.
   */
  readonly drawerOpen: boolean;
  /**
   * The terminal the person last selected, with a count that moves on every selection, so selecting
   * the same one again focuses it again. Focus moves only on this: a terminal never takes it on its
   * own (by opening, attaching or being shown), and nothing a session does moves it.
   */
  readonly focus: { readonly key: number; readonly seq: number } | undefined;
}

export const INITIAL_STATE: TerminalsState = { entries: [], active: undefined, pane: undefined, drawerOpen: false, focus: undefined };

export type TerminalAction =
  /**
   * `focus` (default true): the person asked for it, so it is selected and takes the focus. `false`
   * (a re-attach after a rebuild, which nobody clicked) selects it in its placement and leaves the
   * focus where it is.
   */
  | {
      readonly type: "open";
      readonly key: number;
      readonly spec: TerminalSpec;
      readonly placement: Placement;
      readonly once?: boolean;
      readonly focus?: boolean;
    }
  | { readonly type: "status"; readonly key: number; readonly status: TerminalStatus }
  /** The terminal starts again from `spec` (a Restart, a relaunch, a re-attach). */
  | { readonly type: "restart"; readonly key: number; readonly spec: TerminalSpec }
  | { readonly type: "close"; readonly key: number }
  /**
   * A terminal comes to the front of its placement. `focus` (default true): the person selected it,
   * so it takes the focus. `false` (the Sessions tab keeping its Here state on the session's own
   * terminal, which nobody clicked) leaves the focus where it is.
   */
  | { readonly type: "select"; readonly key: number; readonly focus?: boolean }
  | { readonly type: "drawer"; readonly open: boolean }
  | { readonly type: "toggleDrawer" };

function keysIn(entries: readonly TerminalEntry[], placement: Placement): number[] {
  return entries.filter((e) => e.placement === placement).map((e) => e.key);
}

/** Who takes the front when `key` closes, as closing an editor tab does: the one after, else before. */
function neighbour(before: readonly TerminalEntry[], after: readonly TerminalEntry[], placement: Placement, key: number): number | undefined {
  const index = keysIn(before, placement).indexOf(key);
  const remaining = keysIn(after, placement);
  return remaining[Math.min(index, remaining.length - 1)] ?? undefined;
}

function focusOn(state: TerminalsState, key: number): TerminalsState["focus"] {
  return { key, seq: (state.focus?.seq ?? 0) + 1 };
}

export function reduce(state: TerminalsState, action: TerminalAction): TerminalsState {
  switch (action.type) {
    case "open": {
      const entry: TerminalEntry = {
        key: action.key,
        spec: action.spec,
        placement: action.placement,
        status: { kind: "starting" },
        ...(action.once === true ? { once: true } : {}),
      };
      const entries = [...state.entries, entry];
      const focus = action.focus === false ? state.focus : focusOn(state, action.key);
      if (action.placement === "pane") return { ...state, entries, pane: action.key, focus };
      // A drawer terminal opens only on the person's own act, so the drawer shows it.
      return { ...state, entries, active: action.key, drawerOpen: true, focus };
    }
    case "status":
      return { ...state, entries: state.entries.map((e) => (e.key === action.key ? { ...e, status: action.status } : e)) };
    case "restart": {
      // THE RULE, in one place: a terminal opened to run once, or one that is gone, is not restarted,
      // and the state comes back unchanged -- the same object, which is how the provider knows not
      // to start its program (`rerun`). Restart and every relaunch come through here.
      const entry = state.entries.find((e) => e.key === action.key);
      if (entry === undefined || !canRerun(entry)) return state;
      return {
        ...state,
        entries: state.entries.map((e) => (e.key === action.key ? { ...e, spec: action.spec, status: { kind: "starting" } } : e)),
      };
    }
    case "close": {
      const entry = state.entries.find((e) => e.key === action.key);
      if (entry === undefined) return state;
      const entries = state.entries.filter((e) => e.key !== action.key);
      const focus = state.focus?.key === action.key ? undefined : state.focus;
      if (entry.placement === "pane") {
        const pane = state.pane === action.key ? neighbour(state.entries, entries, "pane", action.key) : state.pane;
        return { ...state, entries, pane, focus };
      }
      return {
        ...state,
        entries,
        focus,
        active: state.active === action.key ? neighbour(state.entries, entries, "drawer", action.key) : state.active,
        drawerOpen: state.drawerOpen && keysIn(entries, "drawer").length > 0,
      };
    }

    case "select": {
      const entry = state.entries.find((e) => e.key === action.key);
      if (entry === undefined) return state;
      const focus = action.focus === false ? state.focus : focusOn(state, action.key);
      if (entry.placement === "pane") return { ...state, pane: action.key, focus };
      return { ...state, active: action.key, drawerOpen: true, focus };
    }
    case "drawer":
      return { ...state, drawerOpen: action.open };
    case "toggleDrawer":
      return { ...state, drawerOpen: !state.drawerOpen };
  }
}

/**
 * Whether the terminal may run its program again, by Restart or a relaunch: every
 * terminal but one opened to run once. The reducer's `restart` enforces it; the chrome asks it only
 * to hide the buttons.
 */
export function canRerun(entry: TerminalEntry): boolean {
  return entry.once !== true;
}

/** The open terminal already running `sessionUuid`, so a second open shows it instead of starting another. */
export function findSession(state: TerminalsState, sessionUuid: string | undefined): TerminalEntry | undefined {
  if (sessionUuid === undefined) return undefined;
  return state.entries.find((e) => e.spec.sessionUuid === sessionUuid);
}

/**
 * What opening `spec` does (D53.10). A terminal with the same `sessionUuid` that is still starting
 * or running is shown, so a double-clicked *Play* does not start a second Claude on one session. One
 * whose program has ended (exited, or failed to start) is started again from `spec` — the new ask
 * (a *Resume*, say) rather than whatever it first ran — in the same tab. Anything else is new.
 */
export type OpenPlan =
  | { readonly kind: "show"; readonly entry: TerminalEntry }
  | { readonly kind: "relaunch"; readonly entry: TerminalEntry }
  | { readonly kind: "new" };

/**
 * Whether a terminal's program may be running: starting, running, being ended, or ended without
 * confirmation. The one statement of it — what `planOpen` shows rather than relaunches and what
 * re-attach (D53.9) leaves alone — so nothing starts a second program beside one that may run.
 */
export function mayBeLive(status: TerminalStatus): boolean {
  switch (status.kind) {
    case "starting":
    case "running":
    case "closing":
      return true;
    case "failed":
      return status.mayBeRunning === true;
    case "exited":
      return false;
  }
}

export function planOpen(state: TerminalsState, spec: TerminalSpec): OpenPlan {
  const entry = findSession(state, spec.sessionUuid);
  if (entry === undefined) return { kind: "new" };
  // Only an explicit Restart starts beside a program that may still be running.
  return { kind: mayBeLive(entry.status) ? "show" : "relaunch", entry };
}

/** The drawer's terminals, in tab order. */
export function drawerEntries(state: TerminalsState): TerminalEntry[] {
  return state.entries.filter((e) => e.placement === "drawer");
}

/** The Sessions pane's terminals, in the order they opened. */
export function paneEntries(state: TerminalsState): TerminalEntry[] {
  return state.entries.filter((e) => e.placement === "pane");
}

/** The terminal on screen in `placement`: the pane's selected one, or the drawer's front one while it is open. */
export function visibleIn(state: TerminalsState, placement: Placement): number | undefined {
  if (placement === "pane") return state.pane;
  return state.drawerOpen ? state.active : undefined;
}

/** A tab's status suffix: nothing while it runs, else why it stopped. */
export function statusLabel(status: TerminalStatus): string {
  switch (status.kind) {
    case "starting":
      return "starting";
    case "running":
      return "";
    case "closing":
      return "ending";
    case "exited":
      return status.signal ? `signal ${status.signal}` : `exit ${status.exitCode}`;
    case "failed":
      return status.mayBeRunning === true ? "may still run" : "failed";
  }
}

/** The drawer's height bounds, in pixels, and its default. */
export const DRAWER_HEIGHT = { min: 120, default: 280, maxFraction: 0.8 } as const;

/** `height` clamped to what fits a window `windowHeight` tall. */
export function clampHeight(height: number, windowHeight: number): number {
  const max = Number.isFinite(windowHeight)
    ? Math.max(DRAWER_HEIGHT.min, Math.floor(windowHeight * DRAWER_HEIGHT.maxFraction))
    : Number.POSITIVE_INFINITY;
  if (!Number.isFinite(height)) return Math.min(DRAWER_HEIGHT.default, max);
  return Math.min(Math.max(Math.round(height), DRAWER_HEIGHT.min), max);
}
