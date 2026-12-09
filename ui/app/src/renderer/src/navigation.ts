import { createContext, useContext } from "react";

import type { TabId } from "./tabs";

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
  /** The session the jump came from: the Design tab offers *← Back to session* while it is set. */
  readonly back?: string;
}

/** Where in a design a jump lands, and the session it came from. */
export interface DesignAt {
  readonly span?: string;
  readonly task?: string;
  readonly back?: string;
}

/** What the timeline shows: the sessions overview, or one session, task or plan. */
export type TimelineScope = "sessions" | "session" | "task" | "plan";

/** A request to show the timeline of one thing, from another tab; `seq` as for a design. */
export interface TimelineRequest {
  readonly scope: TimelineScope;
  /** The session id, task uid or plan uid; empty for the overview. */
  readonly id: string;
  readonly seq: number;
}

/** A request to show one session in the Sessions tab; `seq` as for a design. */
export interface SessionRequest {
  readonly session: string;
  readonly seq: number;
}

export interface Navigation {
  /** The tab on screen: a pane stays mounted when hidden, so one that re-reads on show asks this. */
  readonly active: TabId | undefined;
  goTo(tab: TabId): void;
  /** Show the Design tab with this design open, at a passage or a task when `at` names one. */
  openDesign(uid: string, at?: DesignAt): void;
  /** The last design asked for, which the Design tab opens once it can. */
  readonly designRequest: DesignRequest | undefined;
  /**
   * Show the timeline of this session, task or plan: the Sessions tab's *Timeline* overlay (the
   * Executions tab folded into the Sessions tab, and its timeline stays reachable by this link).
   */
  openTimeline(scope: TimelineScope, id: string): void;
  /** The last timeline asked for, which the Sessions tab's Timeline overlay shows. */
  readonly timelineRequest: TimelineRequest | undefined;
  /** Show the Sessions tab with this session picked (*← Back to session*). */
  openSession(session: string): void;
  /** The last session asked for, which the Sessions tab picks. */
  readonly sessionRequest: SessionRequest | undefined;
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
});

export function useNavigation(): Navigation {
  return useContext(NavigationContext);
}
