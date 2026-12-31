//! The Work floor's words and layout, pure: what a stage, a verdict and a lane's counts are called,
//! which lanes a view draws, and in what order. `WorkFloor.tsx` draws them.

import { FLOOR_STAGES, laneCards, type Floor, type FloorCard, type FloorLane, type FloorStage, type FloorVerdict, type FloorWorker, type RepoFloor } from "@jkb/core";

import { shortSpan } from "../sessions/workspace";

/** What each stage's column is called. */
export const STAGE_WORDS: Readonly<Record<FloorStage, string>> = {
  design: "Design",
  waiting: "Waiting",
  building: "Building",
  review: "Review",
  ready: "Ready",
  landing: "Landing",
};

/** What a worker's verdict says, in the words beside its sprite. */
export const VERDICT_WORDS: Readonly<Record<FloorVerdict, string>> = {
  working: "working",
  waiting_on_you: "waiting on you",
  quiet: "quiet",
  stuck: "stuck?",
  stopped: "stopped",
  abandoned: "abandoned",
  held_idle: "held, nobody on it",
};

/** Who a worker is, in a word: its role, else its agent type, else the session itself. */
export function workerWho(w: Pick<FloorWorker, "role" | "agent_type" | "agent_id">): string {
  return w.role ?? w.agent_type ?? (w.agent_id === null ? "session" : "agent");
}

/** A worker's chip text: who, what it is doing, and since when. */
export function workerWords(w: FloorWorker, now: number): string {
  const since = w.since_ms === null ? "" : ` ${shortSpan(Math.max(0, now - w.since_ms))}`;
  return `${workerWho(w)} · ${VERDICT_WORDS[w.verdict]}${since}`;
}

/** A lane's finished counts: "3 landed in 24 h", with the cancelled beside it; empty when none. */
export function finishedWords(lane: Pick<FloorLane, "landed_24h" | "cancelled_24h">): string {
  const parts: string[] = [];
  if (lane.landed_24h > 0) parts.push(`${lane.landed_24h} landed in 24 h`);
  if (lane.cancelled_24h > 0) parts.push(`${lane.cancelled_24h} cancelled`);
  return parts.join(" · ");
}

/** Where a lane's work goes next: the lane it lands on, or the repository's trunk. */
export function ontoWords(lane: Pick<FloorLane, "repo" | "onto_lane">): string {
  if (lane.onto_lane === null) return "trunk";
  return lane.onto_lane.repo === lane.repo ? lane.onto_lane.branch : `${lane.onto_lane.repo} · ${lane.onto_lane.branch}`;
}

/** How many open cards a lane holds. */
export function laneSize(lane: FloorLane): number {
  return laneCards(lane).length;
}

/** The stages a lane draws: every stage that holds a card, in order; all six for an empty lane. */
export function drawnStages(lane: FloorLane): readonly FloorStage[] {
  const held = FLOOR_STAGES.filter((s) => lane.stages[s].length > 0);
  return held.length === 0 ? FLOOR_STAGES : held;
}

/** Whether the floor has nothing open at all. */
export function floorEmpty(floor: Pick<Floor, "repos">): boolean {
  return floor.repos.every((r) => r.unbranched.length === 0 && r.released.length === 0 && r.retired.length === 0 && r.lanes.every((l) => laneSize(l) === 0 && l.landed_24h === 0 && l.cancelled_24h === 0));
}

/** The worker a card shows first: the one most in need of a look (stuck, waiting, abandoned) first. */
const URGENCY: Readonly<Record<FloorVerdict, number>> = { waiting_on_you: 0, stuck: 1, abandoned: 2, working: 3, quiet: 4, held_idle: 5, stopped: 6 };

/** A card's workers, most urgent first. */
export function workersInOrder(card: Pick<FloorCard, "workers">): readonly FloorWorker[] {
  return [...card.workers].sort((a, b) => URGENCY[a.verdict] - URGENCY[b.verdict]);
}

/** A repository's lanes, newest activity first, with the lanes another lane lands on after it. */
export function lanesInOrder(repo: RepoFloor): readonly FloorLane[] {
  return [...repo.lanes].sort((a, b) => (b.newest_ms ?? 0) - (a.newest_ms ?? 0) || a.branch.localeCompare(b.branch));
}

/** A card's age line: how long it has been at its stage. */
export function stageAge(card: Pick<FloorCard, "stage_since_ms">, now: number): string | undefined {
  return card.stage_since_ms === null ? undefined : `${shortSpan(Math.max(0, now - card.stage_since_ms))} here`;
}
