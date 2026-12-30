import { createContext, useContext } from "react";

import type { SubTab } from "./sessions/work";
import { SETUP_SECTIONS, TABS, type SetupSection, type TabId } from "./tabs";

/**
 * Moving between tabs from inside one (D53.9's *Jump to context*): show a tab, or open a design in
 * the Design tab. A request carries a fresh `seq`, so asking for the same design twice still moves.
 */
export interface DesignRequest {
  readonly uid: string;
  readonly seq: number;
  /** Reveal this passage (a span uid) in the Document view. */
  readonly span?: string;
  /** Open this task in the design's Tasks view. */
  readonly task?: string;
  /** @deprecated Ignored: the way back is the top bar's *Back* (`BackHistory`), for every jump. */
  readonly back?: string;
}

/** Where in a design a jump lands. */
export interface DesignAt {
  readonly span?: string;
  readonly task?: string;
  /** @deprecated Ignored: the way back is the top bar's *Back* (`BackHistory`), for every jump. */
  readonly back?: string;
}

/** What a session's History sub-tab shows: its history, or a task's or a plan's (opened from links). */
export type TimelineScope = "session" | "task" | "plan";

/** A request to show the timeline of one thing, from another tab; `seq` as for a design. */
export interface TimelineRequest {
  readonly scope: TimelineScope;
  /** The session id, task uid or plan uid. */
  readonly id: string;
  readonly seq: number;
}

/** Where in a session a jump lands: the sub-tab that shows it, and the task it is about. */
export interface SessionAt {
  readonly sub?: SubTab;
  readonly task?: string;
  /** The task's or plan's timeline its History shows; none means the session's own history. */
  readonly timeline?: { readonly scope: TimelineScope; readonly id: string };
  /**
   * A run request's review or output to open in its own sub-tab, which is shown (*Review & run*,
   * *Output*). A place restores the tab by `sub` alone: a tab that has closed is a place that is gone.
   */
  readonly request?: { readonly kind: "review" | "output"; readonly id: string } | { readonly kind: "design"; readonly id: string; readonly title?: string };
}

/**
 * Whether showing a session `at` this opens one of its sub-tabs — a named sub-tab, or a request's
 * tab — and so is recorded for *Back* even from inside the Sessions tab (`openSession`).
 */
export function opensSubTab(at: SessionAt | undefined): boolean {
  return at?.sub !== undefined || at?.request !== undefined;
}

/** A request to show one session in the Sessions tab; `seq` as for a design. */
export interface SessionRequest extends SessionAt {
  readonly session: string;
  readonly seq: number;
}

/**
 * Where in the Code tab a review's jump lands (the Code tab design, "Reached from a review"): the
 * request's directory, against the base the review used, with the changed files shown — and one
 * changed path's diff open, when `path` names one.
 */
export interface CodeAt {
  /** The directory the review's diff was read in (its repository's top), in either side's spelling. */
  readonly dir: string;
  /** The commit the review's diff was taken against: a full commit id. */
  readonly base: string;
  /** A changed path, relative to `dir`, whose diff opens. */
  readonly path?: string;
  /** The request the review is of: the banner checks its pin, and *Back to exec-N* opens its review. */
  readonly review: { readonly id: string; readonly session: string };
}

/** A request to show a review's change in the Code tab; `seq` as for a design. */
export interface CodeRequest extends CodeAt {
  readonly seq: number;
}

/**
 * A request to show one of the Setup tab's sections (the shell design, "Jumps land in their
 * section"): what opened the Workflows or the Container tab opens Setup there. `seq` as for a design.
 */
export interface SetupRequest {
  readonly section: SetupSection;
  readonly seq: number;
}

// ---- Back --------------------------------------------------------------------------------------
//
// The shell design, "Back is one button for the whole app, in the top bar": every jump to another
// place records where the operator was — the tab and its selection — and *Back* returns there and
// drops the record. Moving around within a tab records nothing, except a jump that opens a session's
// sub-tab (the Sessions tab design: "A jump to a session's task, run or event opens the sub-tab that
// shows it, and is recorded for the app-wide Back"). At most `BACK_MAX` places, in the
// window's memory only; a place that no longer exists is skipped. Every jump goes through
// `BackHistory.jump`, so the rule is here and nowhere else.

/** Where the operator was: a tab, and what it had selected. */
export interface Place {
  readonly tab: TabId;
  /** The Design tab's design, and the passage or task it was revealing. */
  readonly design?: string;
  readonly span?: string;
  /** The Design tab's task, or the task a session's Work sub-tab shows. */
  readonly task?: string;
  /** The Sessions tab's session. */
  readonly session?: string;
  /** The session's sub-tab. */
  readonly sub?: SubTab;
  /** The task's or plan's timeline the History sub-tab shows, when it shows one. */
  readonly timeline?: { readonly scope: TimelineScope; readonly id: string };
  /** The Setup tab's section. */
  readonly section?: SetupSection;
  /** What *Back*'s tooltip calls it ("Back to *Fix argv root*"); the tab's name when unset. */
  readonly label?: string;
}

/** The most places *Back* remembers; the oldest go first. */
export const BACK_MAX = 50;

/** Whether `a` and `b` are the same place (the label is how it is named, not where it is). */
export function samePlace(a: Place, b: Place): boolean {
  return (
    a.tab === b.tab &&
    a.design === b.design &&
    a.span === b.span &&
    a.task === b.task &&
    a.session === b.session &&
    a.sub === b.sub &&
    a.timeline?.scope === b.timeline?.scope &&
    a.timeline?.id === b.timeline?.id &&
    a.section === b.section
  );
}

/**
 * The history after a jump from `here` to tab `to`: `here` recorded when the jump leaves its tab, and
 * nothing when it stays in it (a move within a tab) — unless it is a jump `within` the tab that opens
 * another of its places (a session's sub-tab, from its rail). The same place twice in a row is kept
 * once, and at most `max` are kept. Returns `stack` itself when nothing was recorded.
 */
export function recordJump(stack: readonly Place[], here: Place, to: TabId, max: number = BACK_MAX, within = false): readonly Place[] {
  if (here.tab === to && !within) return stack;
  const top = stack[stack.length - 1];
  const next = top !== undefined && samePlace(top, here) ? [...stack.slice(0, -1), here] : [...stack, here];
  return next.slice(-Math.max(1, max));
}

/**
 * Where *Back* goes: the newest recorded place that still `exists`, and the history once it is
 * dropped along with every vanished place above it. `place` is `undefined` when none is left.
 */
export function backTarget(stack: readonly Place[], exists: (p: Place) => boolean): { readonly place: Place | undefined; readonly rest: readonly Place[] } {
  for (let i = stack.length - 1; i >= 0; i--) {
    const p = stack[i] as Place;
    if (exists(p)) return { place: p, rest: stack.slice(0, i) };
  }
  return { place: undefined, rest: [] };
}

/** How a place is named: its label, or its tab's name (and its section's, for one of Setup's). */
export function placeName(p: Place): string {
  if (p.label !== undefined) return p.label;
  const tab = TABS.find((t) => t.id === p.tab)?.label ?? p.tab;
  const section = SETUP_SECTIONS.find((s) => s.id === p.section)?.label;
  return section === undefined ? tab : `${tab} · ${section}`;
}

/** *Back*'s tooltip: the place it returns to, or that there is none. */
export function backTitle(place: Place | undefined): string {
  return place === undefined ? "Nothing to go back to" : `Back to ${placeName(place)} (⌘[)`;
}

/** Whether a key press is *Back*'s shortcut, ⌘[. Ctrl+[ is left alone: it is Escape in a terminal. */
export function isBackKey(e: { key: string; metaKey: boolean; ctrlKey: boolean; altKey: boolean; shiftKey: boolean }): boolean {
  return e.key === "[" && e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey;
}

/** How a tab says whether one of its recorded places still exists. */
export type PlaceExists = (p: Place) => boolean;

/**
 * The window's *Back* history: what each tab has selected now (`report`), the places jumps left
 * (`jump`), and *Back* (`back`). No React, so the rule is tested without a window; the top bar's
 * button reads it through `subscribe`/`snapshot`.
 */
export class BackHistory {
  private stack: readonly Place[] = [];
  private readonly here = new Map<TabId, { readonly place: Place; readonly exists: PlaceExists | undefined }>();
  private readonly listeners = new Set<() => void>();

  constructor(private readonly max: number = BACK_MAX) {}

  /** Tab `place.tab` has `place` selected now; `exists` says whether one of its places still does. */
  report(place: Place, exists?: PlaceExists): void {
    this.here.set(place.tab, { place, exists });
    this.emit();
  }

  /**
   * The operator jumps from tab `from` to tab `to`: where they were in `from` is recorded if it leaves
   * it, or if the jump is `within` it to another of its places.
   */
  jump(from: TabId, to: TabId, within = false): void {
    const here = this.here.get(from)?.place ?? { tab: from };
    const next = recordJump(this.stack, here, to, this.max, within);
    if (next === this.stack) return;
    this.stack = next;
    this.emit();
  }

  /** Whether `p` still exists, as its tab last said. A tab that never said keeps its places. */
  exists(p: Place): boolean {
    return this.here.get(p.tab)?.exists?.(p) ?? true;
  }

  /** Where *Back* would go now, or `undefined` when nothing is left. */
  target(): Place | undefined {
    return backTarget(this.stack, (p) => this.exists(p)).place;
  }

  /** *Back*: the place to return to, dropped from the history with every vanished place above it. */
  back(): Place | undefined {
    const { place, rest } = backTarget(this.stack, (p) => this.exists(p));
    if (rest.length !== this.stack.length) {
      this.stack = rest;
      this.emit();
    }
    return place;
  }

  /** How many places are recorded (vanished ones included until *Back* passes them). */
  get size(): number {
    return this.stack.length;
  }

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  /** What the button draws, as one string: it changes exactly when the button would. */
  snapshot = (): string => {
    const t = this.target();
    return t === undefined ? "" : backTitle(t);
  };

  private emit(): void {
    for (const l of this.listeners) l();
  }
}

// ---- the context -------------------------------------------------------------------------------

export interface Navigation {
  /** The tab on screen: a pane stays mounted when hidden, so one that re-reads on show asks this. */
  readonly active: TabId | undefined;
  /** Show `tab`: a jump, recorded for *Back* when it leaves the tab on screen. */
  goTo(tab: TabId): void;
  /** Show the Design tab with this design open, at a passage or a task when `at` names one. */
  openDesign(uid: string, at?: DesignAt): void;
  /** The last design asked for, which the Design tab opens once it can. */
  readonly designRequest: DesignRequest | undefined;
  /**
   * Show the timeline of this session, task or plan: a session's History sub-tab (the Executions tab
   * folded into the Sessions tab, and its timeline stays reachable by this link).
   */
  openTimeline(scope: TimelineScope, id: string): void;
  /** The last timeline asked for, which the Sessions tab's History sub-tab shows. */
  readonly timelineRequest: TimelineRequest | undefined;
  /**
   * Show the Sessions tab with this session picked, on the sub-tab `at` names (with its task): a jump,
   * recorded for *Back* even from inside the Sessions tab when it opens a sub-tab.
   */
  openSession(session: string, at?: SessionAt): void;
  /** The last session asked for, which the Sessions tab picks. */
  readonly sessionRequest: SessionRequest | undefined;
  /**
   * Show the Setup tab at this section: a jump, recorded for *Back* when it leaves the tab on screen.
   * Whatever would have opened the Workflows or the Container tab, before they became Setup's
   * sections, opens Setup here.
   */
  openSetup(section: SetupSection): void;
  /** The last section asked for, which the Setup tab shows. */
  readonly setupRequest: SetupRequest | undefined;
  /**
   * Show a review's change in the Code tab: a jump, recorded for *Back*. Its own *Back to exec-N*
   * returns to the review's tab.
   */
  openCode(at: CodeAt): void;
  /** The last review change asked for, which the Code tab opens. */
  readonly codeRequest: CodeRequest | undefined;
  /**
   * A tab says what it has selected now, and how to tell whether one of its places still exists:
   * what a jump away from it records, and what *Back* skips.
   */
  here(place: Place, exists?: PlaceExists): void;
  /** *Back*: return to the place the last jump left, and drop it. */
  back(): void;
}

export const NavigationContext = createContext<Navigation>({
  active: undefined,
  goTo: () => undefined,
  openDesign: () => undefined,
  designRequest: undefined,
  openTimeline: () => undefined,
  timelineRequest: undefined,
  openSession: () => undefined,
  sessionRequest: undefined,
  openSetup: () => undefined,
  setupRequest: undefined,
  openCode: () => undefined,
  codeRequest: undefined,
  here: () => undefined,
  back: () => undefined,
});

export function useNavigation(): Navigation {
  return useContext(NavigationContext);
}
