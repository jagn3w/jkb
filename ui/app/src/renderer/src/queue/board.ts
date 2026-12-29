//! The work manager's Board and List views, as pure rules: the columns of an answer, what a drop on
//! a column would do, and what a card waits on. Nothing here sorts, filters or decides a move: the
//! order, the filters and the moves are jkb's (`task.board`), and a move is a `workflow.fire` whose
//! verdict is the strategy's. This only reads the answer the way the views draw it.

import { laneKey, sameLane, type Board, type BoardLane, type Card, type MoveOption } from "@jkb/core";

import { phaseBar, phaseWords, waitingOnYou, type PhaseBar } from "../sessions/work";

/** One column: a phase and its cards, in the answer's order. */
export interface Column {
  readonly phase: string;
  readonly cards: readonly Card[];
}

/** The answer as the views draw it: the phase columns, the settled strip and the unreadable strip. */
export interface Columns {
  readonly columns: readonly Column[];
  /** The landed and cancelled cards asked for, most recently settled first. */
  readonly settled: readonly Card[];
  readonly unreadable: readonly Card[];
}

/** The settled columns: one folded strip after the phase columns. */
export const SETTLED: readonly string[] = ["landed", "cancelled"];

/**
 * The columns in the answer's order, each with its cards in the answer's order (never re-sorted), then
 * the settled cards, then the unreadable ones. The List view's groups are these same columns.
 */
export function columnsOf(board: Board): Columns {
  return {
    columns: board.columns.map((phase) => ({ phase, cards: board.cards.filter((c) => c.column === phase) })),
    settled: board.cards.filter((c) => SETTLED.includes(c.column)),
    unreadable: board.unreadable,
  };
}

/** What dropping `card` on `column` would do, decided before anything is sent. */
export type DropVerdict =
  /** Its own column: nothing to do. */
  | { readonly kind: "same" }
  /** One move the caller may make lands there: confirm it, then fire it. */
  | { readonly kind: "fire"; readonly move: MoveOption }
  /** Two or more allowed moves land there: the confirm asks which. Never guessed. */
  | { readonly kind: "choose"; readonly moves: readonly MoveOption[] }
  /** A move lands there, but the caller's role may not make it: why, naming who may. */
  | { readonly kind: "role"; readonly move: MoveOption; readonly why: string }
  /** No move goes from the card's phase to that column: the moves it does have. */
  | { readonly kind: "no_edge"; readonly from: string; readonly to: string; readonly moves: readonly MoveOption[] };

/**
 * The verdict of a drop, from the card's own moves (`workflow::moves`, as jkb previewed them for the
 * caller). Only a `fire` or a `choose` sends anything, and only after the confirm: jkb decides again
 * when it fires.
 */
export function dropVerdict(card: Card, column: string): DropVerdict {
  if (column === card.column) return { kind: "same" };
  const there = card.moves.filter((m) => m.to === column);
  const allowed = there.filter((m) => m.allowed);
  const [first] = allowed;
  if (first !== undefined) return allowed.length === 1 ? { kind: "fire", move: first } : { kind: "choose", moves: allowed };
  const refused = there[0];
  if (refused !== undefined) return { kind: "role", move: refused, why: refused.refusal ?? "" };
  return { kind: "no_edge", from: readPhase(card) ?? card.column, to: column, moves: card.moves };
}

/**
 * The stage a card was read in: what its fire names as `from`, and the only "from" the confirm and a
 * refused drop ever name — never its column, which for a task marked done or cancelled is the
 * finished strip while its stage may still read, say, `design`. `undefined` for an unreadable one.
 */
export function readPhase(card: Card): string | undefined {
  return card.hold.phase ?? undefined;
}

/**
 * **The one rule** for the stage a card is shown at: for a settled card (in the finished strip) its
 * column, `landed` or `cancelled` — a task marked done whose workflow still reads `design` is shown
 * done, never "designing" — else its stage as read, else its status. The words, the hover and the
 * phase bar of every view are drawn from this one value, so no view can prefer a stale stage.
 *
 * Not the fire's `from` ([`readPhase`]): a move is sent from the stage jkb holds. The two agree on
 * every card that has a move, because a settled card's only move, `reopen`, is offered only from a
 * settled stage (`board::card_moves`).
 */
export function displayStage(card: Card): string {
  if (SETTLED.includes(card.column)) return card.column;
  return card.hold.phase ?? card.hold.status ?? "none";
}

/** A List row's facts, in board terms: none of a session's (who builds it in this session, "you resume"). */
export interface BoardRowFacts {
  /** ● someone holds its claim; ○ no one does. */
  readonly glyph: "●" | "○";
  /** "claimed by <owner>" or "unclaimed": what the glyph says to a screen reader. */
  readonly claimLabel: string;
  /** Its stage in plain words, from [`displayStage`]: never a guess at whether anyone has started. */
  readonly phase: string;
  /** That stage, raw, for the explanation. */
  readonly rawPhase: string;
  /** The phase bar, drawn at that same stage. */
  readonly bar: PhaseBar;
}

/** A card as a List row's facts. */
export function boardRow(card: Card): BoardRowFacts {
  const stage = displayStage(card);
  return {
    glyph: card.claimed_by === null ? "○" : "●",
    claimLabel: card.claimed_by === null ? "unclaimed" : `claimed by ${card.claimed_by}`,
    phase: phaseWords(stage, null),
    rawPhase: stage,
    bar: phaseBar(card.hold.strategy?.phases, stage),
  };
}

/** What a card waits on, in order: you, else its open dependencies, else who acts next. */
export type CardWaits =
  | { readonly kind: "you"; readonly what: string }
  | { readonly kind: "deps"; readonly first: string; readonly more: number }
  | { readonly kind: "next"; readonly role: string }
  | { readonly kind: "none" };

/**
 * The card's "waits on" slot, by the Work tab's rules: a decision only the operator can make
 * (`waitingOnYou`); else the dependencies it waits on (the Work tab's waits-on line); else the role
 * that acts next, as jkb says. A settled or unreadable card waits on nothing.
 */
export function cardWaits(card: Card): CardWaits {
  if (SETTLED.includes(card.column) || card.hold.strategy === null) return { kind: "none" };
  const you = waitingOnYou(card.hold);
  if (you !== undefined) return { kind: "you", what: you };
  const [dep, ...rest] = card.hold.waits_on;
  if (dep !== undefined) return { kind: "deps", first: dep.title, more: rest.length };
  return card.next_role === "" ? { kind: "none" } : { kind: "next", role: card.next_role };
}

/** The words of a `deps` wait: "waits on <task>" or "waits on <task> +N". */
export function depsWords(w: { readonly first: string; readonly more: number }): string {
  return w.more === 0 ? `waits on ${w.first}` : `waits on ${w.first} +${w.more}`;
}

/** A role as a card names it. */
export function roleWords(role: string): string {
  return role.replaceAll("_", " ");
}

/** Whether a card's strategy is worth naming on it: only when it is not the app default. */
export function strategyMark(card: Card): string | undefined {
  const s = card.hold.strategy;
  return s === null || s.from === "default" ? undefined : s.name;
}

/** "Plan › step" under a card, or the plan alone; `undefined` when the filter names its plan already. */
export function placeWords(card: Card, filteredPlan: string | null | undefined): string | undefined {
  // A step with no words is no step to name: the row draws no empty place line (a lone "…").
  const step = card.step === null || card.step.text.trim() === "" ? null : card.step;
  const words = (): string | undefined => {
    if (card.plan === null) return card.design?.title;
    if (filteredPlan === card.plan.uid) return step === null ? undefined : `${step.number}. ${step.text}`;
    return step === null ? card.plan.title : `${card.plan.title} › ${step.number}. ${step.text}`;
  };
  const w = words()?.trim();
  return w === undefined || w === "" ? undefined : w;
}

/** One lane of the board grouped by plan step, as the views draw it. */
export interface LaneView {
  readonly lane: BoardLane;
  readonly key: string;
  /** "Ship the queue › sprint 2. Build it", "Open work", "No milestone". */
  readonly title: string;
  /** Its cards in jkb's count (the lane facet), however many this answer carries. */
  readonly count: number;
  /** The cards this answer carries for it, in the answer's order. */
  readonly cards: readonly Card[];
  /** Folded until opened: No plan always, and a lane with nothing in it. */
  readonly folded: boolean;
}

/**
 * The lanes of an answer, in jkb's order: each step of each plan in the outline (queue order, then
 * step number; a step with no card too), a step only the cards name after them, then Open work, then
 * No plan. The lane of each card is jkb's (`Card.lane`), never derived here.
 */
export function lanesOf(board: Board): readonly LaneView[] {
  const count = (l: BoardLane, fallback: number): number => board.facets.lanes.find((f) => sameLane(f.lane, l))?.count ?? fallback;
  const out: LaneView[] = [];
  const add = (lane: BoardLane, title: string): void => {
    const cards = board.cards.filter((c) => sameLane(c.lane, lane));
    const n = count(lane, cards.length);
    out.push({ lane, key: laneKey(lane), title, count: n, cards, folded: lane.kind === "no_plan" || n === 0 });
  };
  for (const p of board.plans) for (const s of p.steps) add({ kind: "step", plan: p.uid, step: s.uid }, `${p.title} › sprint ${s.number}. ${s.text}`);
  for (const c of board.cards) {
    if (c.lane.kind === "step" && !out.some((l) => sameLane(l.lane, c.lane))) {
      add(c.lane, c.plan !== null && c.step !== null ? `${c.plan.title} › sprint ${c.step.number}. ${c.step.text}` : "A sprint");
    }
  }
  add({ kind: "open_work" }, "Open work");
  add({ kind: "no_plan" }, "No milestone");
  return out;
}

/** How many of a lane's unsettled cards are shown: where the next page of it starts. */
export function laneOffset(cards: readonly Card[]): number {
  return cards.filter((c) => !SETTLED.includes(c.column)).length;
}
