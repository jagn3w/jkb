//! The integrated terminal's window state, as a reducer: which terminals are open, where each is
//! shown (the Shells tab, or the Sessions pane), which one is in front in each, which one the person
//! last selected, and how each one stands.
//
// Pure (no React, no DOM, no bridge), so the placement rules are tested without a window. The
// PTYs are main's and the xterm instances are `session.ts`'s; this only says what to draw.

import type { TerminalSpec } from "../../../shared/terminal";

/**
 * Where a terminal is shown, fixed when it opens. The Sessions tab's **pane** holds every session
 * the app launches (*Play*, *Discuss*, *Resume*, *New prompt*, *Contribute*, re-attach); the
 * **Shells** tab holds the login shells (*New terminal*, *Shell here*, its "+"). The integrated
 * terminal design, "The drawer is gone: shells have their own tab, and Container actions run
 * headless": there is no drawer, so no tab's layout changes height at the bottom. Nothing moves a
 * terminal between the two, so its host element is never re-parented once placed.
 */
export type Placement = "shells" | "pane";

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
   * When its current program was started (Unix ms, the renderer's clock): the open, or the last
   * restart. Ending a session from the app records the end of the registry holds that started since
   * (`sessions/end.ts`), and no other process's.
   */
  readonly startedAt: number;
}

export interface TerminalsState {
  readonly entries: readonly TerminalEntry[];
  /** The Shells tab's front terminal. */
  readonly shell: number | undefined;
  /** The Sessions pane's selected terminal. */
  readonly pane: number | undefined;
  /**
   * The terminal the person last selected, with a count that moves on every selection, so selecting
   * the same one again focuses it again. Focus moves only on this: a terminal never takes it on its
   * own (by opening, attaching or being shown), and nothing a session does moves it.
   */
  readonly focus: { readonly key: number; readonly seq: number } | undefined;
}

export const INITIAL_STATE: TerminalsState = { entries: [], shell: undefined, pane: undefined, focus: undefined };

export type TerminalAction =
  /**
   * `focus` (default true): the person asked for it, so it is selected and takes the focus. `false`
   * (a re-attach after a rebuild, which nobody clicked) selects it in its placement and leaves the
   * focus where it is. `at`: when its program starts.
   */
  | {
      readonly type: "open";
      readonly key: number;
      readonly spec: TerminalSpec;
      readonly placement: Placement;
      readonly at: number;
      readonly focus?: boolean;
    }
  | { readonly type: "status"; readonly key: number; readonly status: TerminalStatus }
  /** The terminal starts again from `spec` (a Restart, a relaunch, a re-attach), at `at`. */
  | { readonly type: "restart"; readonly key: number; readonly spec: TerminalSpec; readonly at: number }
  | { readonly type: "close"; readonly key: number }
  /**
   * A terminal comes to the front of its placement. `focus` (default true): the person selected it,
   * so it takes the focus. `false` (the Sessions tab keeping its Here state on the session's own
   * terminal, which nobody clicked) leaves the focus where it is.
   */
  | { readonly type: "select"; readonly key: number; readonly focus?: boolean };

/** Which of the state's fields holds each placement's front terminal. */
const FRONT = { shells: "shell", pane: "pane" } as const satisfies Record<Placement, keyof TerminalsState>;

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
        startedAt: action.at,
      };
      const focus = action.focus === false ? state.focus : focusOn(state, action.key);
      return { ...state, entries: [...state.entries, entry], [FRONT[action.placement]]: action.key, focus };
    }
    case "status":
      return { ...state, entries: state.entries.map((e) => (e.key === action.key ? { ...e, status: action.status } : e)) };
    case "restart": {
      // A terminal that is gone is not restarted, and the state comes back unchanged -- the same
      // object, which is how the provider knows not to start its program (`rerun`).
      if (!state.entries.some((e) => e.key === action.key)) return state;
      return {
        ...state,
        entries: state.entries.map((e) =>
          e.key === action.key ? { ...e, spec: action.spec, status: { kind: "starting" }, startedAt: action.at } : e,
        ),
      };
    }
    case "close": {
      const entry = state.entries.find((e) => e.key === action.key);
      if (entry === undefined) return state;
      const entries = state.entries.filter((e) => e.key !== action.key);
      const focus = state.focus?.key === action.key ? undefined : state.focus;
      const front = FRONT[entry.placement];
      const next = state[front] === action.key ? neighbour(state.entries, entries, entry.placement, action.key) : state[front];
      return { ...state, entries, [front]: next, focus };
    }
    case "select": {
      const entry = state.entries.find((e) => e.key === action.key);
      if (entry === undefined) return state;
      const focus = action.focus === false ? state.focus : focusOn(state, action.key);
      return { ...state, [FRONT[entry.placement]]: action.key, focus };
    }
  }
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

/** The Shells tab's terminals, in tab order. */
export function shellEntries(state: TerminalsState): TerminalEntry[] {
  return state.entries.filter((e) => e.placement === "shells");
}

/** The Sessions pane's terminals, in the order they opened. */
export function paneEntries(state: TerminalsState): TerminalEntry[] {
  return state.entries.filter((e) => e.placement === "pane");
}

/** The terminal in front in `placement`: the pane's selected one, or the Shells tab's. */
export function visibleIn(state: TerminalsState, placement: Placement): number | undefined {
  return state[FRONT[placement]];
}

/**
 * What a shell's × does (the integrated terminal design, "Ending a working session is never one
 * click"): a shell idle at its prompt, or one whose program has already ended, closes at once; one
 * with a program running in it asks first, naming that program. `foreground` is main's answer
 * (`TerminalHost.foreground`): the program in the foreground, `null` when the shell itself is (idle
 * at its prompt), `undefined` when it could not be told — which asks, since closing ends whatever
 * runs.
 */
export type ClosePlan = { readonly kind: "close" } | { readonly kind: "ask"; readonly program: string | undefined };

export function closePlan(entry: Pick<TerminalEntry, "status">, foreground: string | null | undefined): ClosePlan {
  if (entry.status.kind !== "running") return { kind: "close" };
  if (foreground === null) return { kind: "close" };
  return { kind: "ask", program: foreground };
}

/** The question a shell's × asks when a program runs in it (`closePlan`). */
export function closeShellWords(title: string, program: string | undefined): string {
  return program === undefined
    ? `Close ${title}? A program may be running in it, and closing ends it.`
    : `Close ${title}? ${program} is running in it, and closing ends it.`;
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
