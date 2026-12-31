//! The Work floor's words and layout, pure: what a stage, a verdict and a lane's counts are called,
//! which lanes a view draws, and in what order. `WorkFloor.tsx` draws them.

import { describeArgv, FLOOR_STAGES, laneCards, waitsOnOperator, type BranchFacts, type ExecView, type Floor, type FloorCard, type FloorLane, type FloorStage, type FloorVerdict, type FloorWorker, type RepoFloor } from "@jkb/core";

import { requestBranch } from "../sessions/work";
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

/** The verdicts of an agent moving a task now. `stopped`, `abandoned` and `held_idle` are nobody moving it. */
const LIVE: ReadonlySet<FloorVerdict> = new Set<FloorVerdict>(["working", "quiet", "waiting_on_you", "stuck"]);

/** Whether a worker is moving its task now. */
export function isLive(w: Pick<FloorWorker, "verdict">): boolean {
  return LIVE.has(w.verdict);
}

/** Whether a card has an agent on it now. */
export function cardLive(card: Pick<FloorCard, "workers">): boolean {
  return card.workers.some(isLive);
}

/** How long a card or lane with nobody on it may sit before it folds under "Older than 3 days". */
export const OLDER_AFTER_MS = 3 * 24 * 60 * 60_000;

/** How long a claim may sit with nobody on it before the card is flagged and offers to let it go. */
export const STALE_CLAIM_MS = 24 * 60 * 60_000;

const byUrgencyThenNewest = (a: FloorWorker, b: FloorWorker): number => URGENCY[a.verdict] - URGENCY[b.verdict] || (b.since_ms ?? 0) - (a.since_ms ?? 0);

/** A card's workers, most urgent first. */
export function workersInOrder(card: Pick<FloorCard, "workers">): readonly FloorWorker[] {
  return [...card.workers].sort((a, b) => URGENCY[a.verdict] - URGENCY[b.verdict]);
}

/**
 * The one worker a card shows, and the rest behind "+N earlier": the most urgent live worker; with
 * none, the claim's chip (held, or abandoned); else the stopped worker seen last. The rest in urgency
 * order, newest first within it.
 */
export function shownWorkers(card: Pick<FloorCard, "workers">): { readonly shown: FloorWorker | undefined; readonly earlier: readonly FloorWorker[] } {
  const live = card.workers.filter(isLive).sort(byUrgencyThenNewest);
  const claim = card.workers.find((w) => w.verdict === "held_idle" || w.verdict === "abandoned");
  const stopped = card.workers.filter((w) => w.verdict === "stopped").sort((a, b) => (b.since_ms ?? 0) - (a.since_ms ?? 0));
  const shown = live[0] ?? claim ?? stopped[0];
  return { shown, earlier: card.workers.filter((w) => w !== shown).sort(byUrgencyThenNewest) };
}

/** The chips a card draws: the shown one, and with "+N earlier" open (never when compact) the rest after it. */
export function drawnChips(card: Pick<FloorCard, "workers">, open: boolean, compact: boolean): readonly FloorWorker[] {
  const { shown, earlier } = shownWorkers(card);
  if (shown === undefined) return [];
  return open && !compact ? [shown, ...earlier] : [shown];
}

/** When a card last moved: the newest of its stage's start and its workers' evidence; `null` when none is known. */
export function cardActivity(card: Pick<FloorCard, "stage_since_ms" | "workers">): number | null {
  const times = [card.stage_since_ms, ...card.workers.map((w) => w.since_ms)].filter((t): t is number => t !== null);
  return times.length === 0 ? null : Math.max(...times);
}

/** Whether a card is history: nobody on it, and nothing moved for three days (or ever, that jkb knows). */
export function cardOld(card: Pick<FloorCard, "stage_since_ms" | "workers">, now: number): boolean {
  if (cardLive(card)) return false;
  const at = cardActivity(card);
  return at === null || now - at > OLDER_AFTER_MS;
}

/** When a card last moved by a live hand: its stage's start and its live workers' evidence. */
function liveActivity(card: Pick<FloorCard, "stage_since_ms" | "workers">): number {
  return Math.max(card.stage_since_ms ?? 0, ...card.workers.filter(isLive).map((w) => w.since_ms ?? 0));
}

/** The branches a session's pending run requests (a push, a landing queue) wait on the operator for. */
export function pendingBranches(requests: readonly ExecView[]): ReadonlySet<string> {
  const out = new Set<string>();
  for (const v of requests) {
    if (!waitsOnOperator(v)) continue;
    const b = requestBranch(v)?.branch;
    if (b !== undefined) out.add(b);
  }
  return out;
}

/** Whether a lane is history: every card old, nothing finished on it in 24 h, and no request waiting on it. */
export function laneOld(lane: FloorLane, now: number, pending: ReadonlySet<string> = new Set()): boolean {
  return laneCards(lane).every((c) => cardOld(c, now)) && lane.landed_24h + lane.cancelled_24h === 0 && !pending.has(lane.branch);
}

/** A repository's lanes with a live card first, then by the newest live move, then by name. A stopped worker never makes a lane recent. */
export function lanesInOrder(repo: Pick<RepoFloor, "lanes">): readonly FloorLane[] {
  const keyed = repo.lanes.map((l) => {
    const cards = laneCards(l);
    return { l, live: cards.some(cardLive), newest: Math.max(0, ...cards.map(liveActivity)) };
  });
  keyed.sort((a, b) => Number(b.live) - Number(a.live) || b.newest - a.newest || a.l.branch.localeCompare(b.l.branch));
  return keyed.map((k) => k.l);
}

/** A repository split into what is moving and what is history (`OLDER_AFTER_MS`). */
export interface SplitRepo {
  readonly live: { readonly lanes: readonly FloorLane[]; readonly unbranched: readonly FloorCard[]; readonly released: readonly FloorCard[] };
  readonly older: { readonly lanes: readonly FloorLane[]; readonly unbranched: readonly FloorCard[]; readonly released: readonly FloorCard[] };
}

/** `repo`'s lanes and loose cards, live first (lanes in `lanesInOrder`), the rest under older. */
export function splitOlder(repo: Pick<RepoFloor, "lanes" | "unbranched" | "released">, now: number, pending: ReadonlySet<string> = new Set()): SplitRepo {
  const lanes = lanesInOrder(repo);
  const old = (c: FloorCard): boolean => cardOld(c, now);
  return {
    live: { lanes: lanes.filter((l) => !laneOld(l, now, pending)), unbranched: repo.unbranched.filter((c) => !old(c)), released: repo.released.filter((c) => !old(c)) },
    older: { lanes: lanes.filter((l) => laneOld(l, now, pending)), unbranched: repo.unbranched.filter(old), released: repo.released.filter(old) },
  };
}

/** How many branches and tasks an Older fold holds: "2 branches · 19 tasks". */
export function olderWords(older: SplitRepo["older"]): string {
  const tasks = older.lanes.reduce((n, l) => n + laneSize(l), 0) + older.unbranched.length + older.released.length;
  const parts: string[] = [];
  if (older.lanes.length > 0) parts.push(`${older.lanes.length} ${older.lanes.length === 1 ? "branch" : "branches"}`);
  parts.push(`${tasks} ${tasks === 1 ? "task" : "tasks"}`);
  return parts.join(" · ");
}

/** One line of the Now strip: an agent moving a card, or a run request waiting on the operator. */
export type NowItem =
  | { readonly kind: "worker"; readonly card: FloorCard; readonly worker: FloorWorker; readonly repo: string; readonly lane: string | null }
  | { readonly kind: "request"; readonly request: ExecView };

/** Every card a repository draws, with the lane it is on (`null` off every lane). */
function cardsOf(repo: RepoFloor): readonly { readonly card: FloorCard; readonly lane: string | null }[] {
  return [...repo.lanes.flatMap((l) => laneCards(l).map((card) => ({ card, lane: l.branch }))), ...[...repo.unbranched, ...repo.released].map((card) => ({ card, lane: null }))];
}

/**
 * The Now strip: one line per card with an agent moving it (its most urgent live agent), most urgent
 * first; then the run requests waiting on the operator. Never a stopped, held or abandoned card.
 */
export function nowItems(floor: Pick<Floor, "repos">, requests: readonly ExecView[] = []): readonly NowItem[] {
  const workers: (NowItem & { readonly kind: "worker" })[] = [];
  for (const r of floor.repos)
    for (const { card, lane } of cardsOf(r)) {
      const shown = shownWorkers(card).shown;
      if (shown !== undefined && isLive(shown)) workers.push({ kind: "worker", card, worker: shown, repo: r.repo, lane });
    }
  workers.sort((a, b) => byUrgencyThenNewest(a.worker, b.worker));
  return [...workers, ...requests.filter(waitsOnOperator).map((request) => ({ kind: "request" as const, request }))];
}

/** A repository's newest move: its lanes' newest and its cards' activity. */
function repoNewest(repo: RepoFloor): number {
  return Math.max(0, ...repo.lanes.map((l) => l.newest_ms ?? 0), ...cardsOf(repo).map(({ card }) => cardActivity(card) ?? 0));
}

/** The repositories in drawing order: those with an agent moving a card first, then the newest, then by name; "no repository" last. */
export function reposInOrder(floor: Pick<Floor, "repos">): readonly RepoFloor[] {
  const keyed = floor.repos.map((r) => ({ r, none: r.repo === "", live: cardsOf(r).some(({ card }) => cardLive(card)), newest: repoNewest(r) }));
  keyed.sort((a, b) => Number(a.none) - Number(b.none) || Number(b.live) - Number(a.live) || b.newest - a.newest || a.r.repo.localeCompare(b.r.repo));
  return keyed.map((k) => k.r);
}

/** A run request as one line: what it does, in words when a grammar knows it. */
export function requestWords(v: Pick<ExecView, "argv">): string {
  return describeArgv(v.argv)?.text ?? v.argv.join(" ");
}

/** A flag on a card whose bookkeeping drifted, with the action that settles it. */
export type CardFlag =
  | { readonly kind: "stale_claim"; readonly words: string; readonly owner: string | null }
  | { readonly kind: "merged"; readonly words: string; readonly pr: number | null; readonly commit: string | null };

const BUILT: ReadonlySet<FloorStage> = new Set<FloorStage>(["review", "ready", "landing"]);

/**
 * A card's flags: a claim nobody has moved for over 24 h (its chip is the claim's, and nothing on the
 * card moved since: its activity, never the claim's own age, so a claim an agent let go of ten minutes
 * ago is not stale), and built work whose own branch git says is already in trunk (`merge_commit` or
 * `content`), never while an agent is on it. `facts` is what the repository said of the card's branch;
 * `trunk` names trunk.
 */
export function cardFlags(card: FloorCard, now: number, facts: BranchFacts | undefined, trunk: string | null = null): readonly CardFlag[] {
  const flags: CardFlag[] = [];
  const shown = shownWorkers(card).shown;
  const moved = cardActivity(card);
  if (shown !== undefined && (shown.verdict === "held_idle" || shown.verdict === "abandoned") && moved !== null && now - moved > STALE_CLAIM_MS)
    flags.push({ kind: "stale_claim", words: `idle ${shortSpan(now - moved)}`, owner: card.claimant });
  const ev = facts?.merged.evidence;
  if (facts !== undefined && (ev === "merge_commit" || ev === "content") && BUILT.has(card.stage) && !cardLive(card)) {
    const forgePr = facts.pr?.state === "merged" ? facts.pr.number : null;
    flags.push({ kind: "merged", words: `its work is already in ${trunk ?? "main"}`, pr: facts.merged.pr ?? forgePr, commit: facts.merged.commit });
  }
  return flags;
}

/**
 * What "Let it go" says once `task.release` answered: the failure's message, that the claim had
 * already moved (the owner no longer held it, so nothing was released), or nothing when it was released.
 */
export function releaseWords(r: { readonly ok: true; readonly value: { readonly [field: string]: unknown } } | { readonly ok: false; readonly error: { readonly message: string } }): string | undefined {
  if (!r.ok) return r.error.message;
  return r.value["released"] === false ? "The claim had already moved: this session no longer held it, so nothing was released." : undefined;
}

/** A card's age line: how long it has been at its stage. */
export function stageAge(card: Pick<FloorCard, "stage_since_ms">, now: number): string | undefined {
  return card.stage_since_ms === null ? undefined : `${shortSpan(Math.max(0, now - card.stage_since_ms))} here`;
}

/** The uids of a lane's cards. */
export function laneCardUids(lane: FloorLane): readonly string[] {
  return laneCards(lane).map((c) => c.uid);
}

/** A fold's state: whether it is open, and whether the selected task was in it when last drawn. */
export interface FoldState {
  readonly open: boolean;
  readonly revealed: boolean;
}

/**
 * A fold's state once the selected task is (`reveal`) or is not in it: a selection moving into it
 * opens it; a selection leaving it changes nothing, so a fold the operator opened stays open and one
 * they closed stays closed. The same state back when nothing changed.
 */
export function foldFollows(state: FoldState, reveal: boolean): FoldState {
  if (reveal === state.revealed) return state;
  return { open: reveal ? true : state.open, revealed: reveal };
}
