//! The Sessions workspace's rules (the Sessions tab design), kept apart from React so they are tested
//! without a window: which sessions the strip shows and in what order, what a chip says, which of
//! the terminal area's three states a session is in, how *More sessions* groups the ended ones, and
//! how the header, *Decisions* and *Agents* word the facts `session.summary` carries.
//
// Nothing here decides a role, a phase or a name: those are Rust's (`session.summary`), and this only
// spells them. What is decided here is presentation: order, grouping, wording.

import {
  decisionsFor,
  sessionLabel,
  strategyLabel,
  strategyName,
  strategyParts,
  type AgentFacts,
  type Decision,
  type DecisionToggle,
  type Hold,
  type NotifyRecord,
  type SessionCard,
  type SessionRow,
  type Strategy,
  type StrategyFacts,
} from "@jkb/core";

/** How many live sessions the strip shows before the rest go to *More sessions*. */
export const STRIP_SHOWN = 6;
/** How far back *More sessions* lists ended sessions before *Older than 7 days*. */
export const ENDED_WINDOW_MS = 7 * 24 * 60 * 60 * 1000;
/**
 * How long a session the app has no terminal for must have been silent before *Resume here anyway* is
 * offered: a crashed `claude` never ends its registry hold, so silence is the only evidence it is gone.
 */
export const QUIET_BEFORE_RESUME_MS = 30 * 60 * 1000;
/** A live session seen within this long, and not waiting on the operator, is working. */
export const WORKING_WITHIN_MS = 5 * 60 * 1000;

// ---- the dot ---------------------------------------------------------------------------------

/** Why a session needs the operator, in the order the header names it. */
export type Need =
  | { readonly kind: "requests"; readonly count: number }
  | { readonly kind: "input" }
  | { readonly kind: "permission"; readonly tool: string };

/** Why `row` needs the operator, or `undefined` when it does not: a run request, its input, a permission prompt. */
export function needOf(notify: NotifyRecord | null, pendingRequests: number): Need | undefined {
  if (pendingRequests > 0) return { kind: "requests", count: pendingRequests };
  if (notify?.state === "awaiting_user") return { kind: "input" };
  if (notify?.state === "awaiting_tool") return { kind: "permission", tool: notify.tool };
  return undefined;
}

/** What the header says about a need, in words. */
export function needWords(need: Need): string {
  switch (need.kind) {
    case "requests":
      return need.count === 1 ? "1 run request waiting" : `${need.count} run requests waiting`;
    case "input":
      return "needs your input";
    case "permission":
      return need.tool === "" ? "awaiting permission" : `awaiting permission: ${need.tool}`;
  }
}

/**
 * Every session whose chip carries the needs-you mark, and every one with a failed run not yet opened: what
 * the tab's dot counts.
 */
export function dottedSessions(
  records: readonly NotifyRecord[],
  pending: ReadonlyMap<string, number>,
  unseen: ReadonlySet<string>,
): ReadonlySet<string> {
  const out = new Set<string>(pending.keys());
  for (const r of records) if (r.state === "awaiting_user" || r.state === "awaiting_tool") out.add(r.session);
  for (const s of unseen) out.add(s);
  return out;
}

// ---- ink -------------------------------------------------------------------------------------

/** A chip's weight: working is ink, idle muted, stalled muted with how long. */
export type Ink = { readonly kind: "working" } | { readonly kind: "idle" } | { readonly kind: "stalled"; readonly text: string } | { readonly kind: "ended" };

/** A duration as a chip says it: `40m`, `3h`, `2d`. */
export function shortSpan(ms: number): string {
  const m = Math.max(0, Math.round(ms / 60_000));
  if (m < 60) return `${m}m`;
  const h = Math.round(m / 60);
  if (h < 48) return `${h}h`;
  return `${Math.round(h / 24)}d`;
}

/** How `row` is inked: stalled by the timeline's own rule (Rust's), working when seen lately, else idle. */
export function inkOf(row: Pick<SessionRow, "live" | "seenAt">, card: Pick<SessionCard, "summary"> | undefined, now: number): Ink {
  if (!row.live) return { kind: "ended" };
  if (card?.summary.stalled === true) {
    return { kind: "stalled", text: `stalled ${shortSpan(card.summary.stalled_for_ms ?? 0)}` };
  }
  return row.seenAt !== null && now - row.seenAt <= WORKING_WITHIN_MS ? { kind: "working" } : { kind: "idle" };
}

// ---- the strip -------------------------------------------------------------------------------

/** Start-time order: nothing moves under the pointer when a session's state changes. */
export function byStart(a: Pick<SessionRow, "startedAt" | "session">, b: Pick<SessionRow, "startedAt" | "session">): number {
  const sa = a.startedAt ?? Number.POSITIVE_INFINITY;
  const sb = b.startedAt ?? Number.POSITIVE_INFINITY;
  return sa === sb ? a.session.localeCompare(b.session) : sa - sb;
}

/**
 * Whether a live session has gone unseen too long to hold a place in the strip: last seen more than
 * `STALE_AFTER_MS` ago. Such a session is NOT ended — nothing proves it (a process that died without
 * a `SessionEnd`, with no pid or directory a sweep could judge) — so it stays live, picking it shows
 * *Live elsewhere*, and *Resume here anyway* stays behind its confirm. A session never seen (one the
 * app just launched) is not stale. A sweep-proved end still wins: an ended row is not live at all.
 */
export function isStale(row: Pick<SessionRow, "live" | "seenAt">, now: number): boolean {
  return row.live && row.seenAt !== null && now - row.seenAt > STALE_AFTER_MS;
}

/** How long a live session may go unseen before it leaves the strip for *More sessions*' "Not seen since". */
export const STALE_AFTER_MS = 7 * 24 * 60 * 60 * 1000;

/**
 * The strip's chips and the sessions past them: the first `STRIP_SHOWN` live sessions seen in the
 * last 7 days, in start order (and the selected one, wherever it falls), then the sessions the
 * operator added from *More sessions* — ended, or live but not seen for 7 days (`isStale`) — in the
 * order they were added. `more` is the recent live sessions past the strip; `stale` the live ones not
 * seen for 7 days, most recently seen first, which *More sessions* lists under "Not seen since".
 */
export function stripOf(
  rows: readonly SessionRow[],
  pinned: readonly string[],
  selected: string | undefined,
  now: number,
): { readonly strip: readonly SessionRow[]; readonly more: readonly SessionRow[]; readonly stale: readonly SessionRow[] } {
  const live = rows.filter((r) => r.live && !isStale(r, now)).sort(byStart);
  const stale = rows.filter((r) => isStale(r, now)).sort((a, b) => (b.seenAt ?? 0) - (a.seenAt ?? 0));
  const shown = live.slice(0, STRIP_SHOWN);
  const more = live.slice(STRIP_SHOWN);
  const picked = [...more, ...stale].find((r) => r.session === selected);
  const strip = picked === undefined ? shown : [...shown, picked];
  const added = pinned
    .map((s) => rows.find((r) => r.session === s))
    .filter((r): r is SessionRow => r !== undefined && !strip.includes(r) && !live.includes(r));
  return { strip: [...strip, ...added], more: more.filter((r) => r !== picked), stale: stale.filter((r) => r !== picked) };
}

// ---- *More sessions* ---------------------------------------------------------------------------

/** The start of the local day holding `ms`. */
function dayStart(ms: number): number {
  const d = new Date(ms);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
}

/** Which group an ended session falls under: Today, Yesterday, or its date. */
export function dayLabel(ms: number, now: number, date: (ms: number) => string = (t) => new Date(t).toLocaleDateString()): string {
  const days = Math.round((dayStart(now) - dayStart(ms)) / 86_400_000);
  if (days <= 0) return "Today";
  if (days === 1) return "Yesterday";
  return date(ms);
}

/** The ended sessions of the last 7 days, newest first, grouped by day; and those older. */
export function endedGroups(
  rows: readonly SessionRow[],
  now: number,
  date?: (ms: number) => string,
): { readonly groups: readonly { readonly label: string; readonly rows: readonly SessionRow[] }[]; readonly older: readonly SessionRow[] } {
  const at = (r: SessionRow): number => r.endedAt ?? r.seenAt ?? r.startedAt ?? 0;
  const ended = rows.filter((r) => !r.live).sort((a, b) => at(b) - at(a));
  const groups: { label: string; rows: SessionRow[] }[] = [];
  const older: SessionRow[] = [];
  for (const r of ended) {
    if (now - at(r) > ENDED_WINDOW_MS) {
      older.push(r);
      continue;
    }
    const label = dayLabel(at(r), now, date);
    const last = groups[groups.length - 1];
    if (last?.label === label) last.rows.push(r);
    else groups.push({ label, rows: [r] });
  }
  return { groups, older };
}

/**
 * Why a session ended, in a few words: Claude Code's `SessionEnd` reason as the registry recorded it,
 * or `gone` (`claude_session::GONE`), a process proved gone — what a container rebuild leaves.
 */
export function endedWhy(reason: string | null): string {
  switch (reason) {
    case null:
    case "":
      return "ended";
    case "prompt_input_exit":
    case "logout":
      return "exited";
    case "clear":
      return "cleared";
    case "other":
      return "was closed";
    case "gone":
      return "its process is gone (a rebuild?)";
    // The app ended it (*End session…*, a window's close, a quit): what main records
    // (`main/sessionEnds.ts`), and what `withAppEnded` shows before the registry is read again.
    case "ended_here":
      return "you ended it here";
    default:
      return reason;
  }
}

/** Whether every word of `query` is in one of `fields` (case-folded): the search box's rule. */
export function matchesSearch(query: string, fields: readonly (string | null | undefined)[]): boolean {
  const words = query.toLowerCase().split(/\s+/).filter((w) => w !== "");
  if (words.length === 0) return true;
  const hay = fields.filter((f): f is string => typeof f === "string").join("\n").toLowerCase();
  return words.every((w) => hay.includes(w));
}

/** What an ended session did, from its holds: "landed: …", or each task with its phase. */
export function whatItDid(holds: readonly Hold[]): string | undefined {
  if (holds.length === 0) return undefined;
  return holds.map((h) => (h.phase === "landed" ? `landed: ${h.title}` : `${h.title} — ${h.phase ?? h.status ?? "?"}`)).join("; ");
}

// ---- the terminal area -----------------------------------------------------------------------

/** Which of the three states the terminal area is in. */
export type Area =
  /** The app runs the session's terminal: it is attached in the pane. */
  | { readonly kind: "here"; readonly key: number }
  /**
   * The registry holds it live, but the app has no terminal for it. Resume is offered (behind a
   * confirm naming the directory) only once it has been silent `QUIET_BEFORE_RESUME_MS`.
   */
  | { readonly kind: "elsewhere"; readonly quietMs: number | null; readonly resumable: boolean }
  /** It ended: *Resume here*. */
  | { readonly kind: "ended" };

/** The area's state for `row`, given the app's terminal running it (`owningTerminals`), if any. */
export function areaOf(row: Pick<SessionRow, "live" | "seenAt">, owner: { readonly key: number } | undefined, now: number): Area {
  if (owner !== undefined) return { kind: "here", key: owner.key };
  if (!row.live) return { kind: "ended" };
  const quietMs = row.seenAt === null ? null : Math.max(0, now - row.seenAt);
  return { kind: "elsewhere", quietMs, resumable: quietMs !== null && quietMs >= QUIET_BEFORE_RESUME_MS };
}

/**
 * The session's own terminal while the pane shows another: the owner's key when the area is Here
 * and the pane's selected terminal (`pane`) is another, else `undefined`. A session can become Here
 * without being picked again -- its ended terminal relaunched by a re-attach (`focus: false`) while
 * the pane shows another session -- and its header must never sit over that other session's
 * terminal, where keystrokes would go to it. While this is defined the area covers the pane; the
 * Sessions tab brings the owner forward (`paneStep`), and nothing else does.
 */
export function paneToShow(area: Area, pane: number | undefined): number | undefined {
  return area.kind === "here" && area.key !== pane ? area.key : undefined;
}

/** What the Sessions tab does about the pane and the selected session, after a render (`paneStep`). */
export type PaneStep =
  /** The pane moved: the strip follows it, to the session (or terminal) it now shows. */
  | { readonly kind: "follow"; readonly pane: number | undefined }
  /**
   * The pane moved only because the terminal it showed closed (*End session…*): the selection stays
   * on the session that ended, which now shows Ended with *Resume here*, and the move is only noted.
   */
  | { readonly kind: "stay"; readonly pane: number | undefined }
  /** The pane did not move and the selected session is Here in another terminal: bring that one forward, taking no focus. */
  | { readonly kind: "bring"; readonly key: number }
  | { readonly kind: "none" };

/**
 * THE one rule tying the pane and the selected session together, so they can never select each
 * other back and forth: when the pane moved since the last step (`seen`), the strip follows it, and
 * nothing else happens this step; only when it did not move, and the selected session's owning
 * terminal (`owner`, `owningTerminals`) is not the pane's, is the owner brought forward. Following
 * the pane makes the pane's session the selection, so the step after it is settled; bringing the
 * owner forward moves the pane to the selected session's own terminal, so the follow after it
 * selects the same session again. A batch that both relaunches the selected session and opens
 * another (the Container tab's re-attach) therefore settles on the one the pane shows.
 *
 * `seenGone`: the terminal the pane showed at the last step is closed. The pane then moved to a
 * neighbour by itself, not because anyone opened or picked one, so the strip does not follow it:
 * ending a session leaves it selected, showing *Ended*, rather than jumping to another session.
 */
export function paneStep(seen: number | undefined, pane: number | undefined, owner: number | undefined, seenGone = false): PaneStep {
  if (pane !== seen) return seen !== undefined && seenGone ? { kind: "stay", pane } : { kind: "follow", pane };
  if (owner !== undefined && owner !== pane) return { kind: "bring", key: owner };
  return { kind: "none" };
}

/**
 * Whether `gitPlace`'s refusal says the session's directory is gone — a task worktree removed after
 * landing — so `claude --resume`, which finds a session by its directory, cannot resume it.
 */
export function directoryGone(cwd: string, error: string): boolean {
  return cwd !== "" && error === `${cwd.replace(/\/+$/, "")} does not exist`;
}

// ---- the name ------------------------------------------------------------------------------------

/** The last two segments of a directory. */
export function dirTail(dir: string): string {
  const parts = dir.split("/").filter((p) => p !== "");
  return parts.length <= 2 ? dir : `…/${parts.slice(-2).join("/")}`;
}

/**
 * A session's name: the rung `session.summary` chose, or — before it has answered, or for a session
 * it did not name — its design prompt's title, else its directory's tail. Never its id, and never a
 * *New prompt*'s recorded title, which is the launch button's word (it named a session "New: New").
 */
export function nameOf(
  row: Pick<SessionRow, "cwd" | "prompt">,
  card: SessionCard | undefined,
  time: (ms: number) => string,
  promptTitle?: string,
): string {
  if (card !== undefined) return sessionLabel(card, time);
  if (row.prompt !== null && row.prompt.launch !== "new") return promptTitle ?? row.prompt.title;
  return row.cwd === "" ? "session" : dirTail(row.cwd);
}

/**
 * Names told apart: sessions with the same name get their branch after it, never an ordinal that
 * shifts as sessions come and go. Keyed by session.
 */
export function distinctNames(
  named: readonly { readonly session: string; readonly name: string; readonly branch: string | null }[],
): ReadonlyMap<string, string> {
  const count = new Map<string, number>();
  for (const n of named) count.set(n.name, (count.get(n.name) ?? 0) + 1);
  return new Map(
    named.map((n) => [n.session, (count.get(n.name) ?? 0) > 1 && n.branch !== null && n.branch !== n.name ? `${n.name} · ${n.branch}` : n.name]),
  );
}

// ---- the header ----------------------------------------------------------------------------------

/** The main agent: the one with no agent id. */
export function mainAgent(agents: readonly AgentFacts[]): AgentFacts | undefined {
  return agents.find((a) => a.agent_id === null);
}

/** The strategies the held tasks run, by name, once each, in hold order. */
export function strategiesOf(holds: readonly Hold[]): readonly StrategyFacts[] {
  const seen = new Map<string, StrategyFacts>();
  for (const h of holds) if (h.strategy !== null && !seen.has(h.strategy.name)) seen.set(h.strategy.name, h.strategy);
  return [...seen.values()];
}

/**
 * The header's role summary: the role and the running helpers (`roleWords`), then the session's own
 * strategy with how many of its open tasks run another (`strategyWords`): "coordinator, 4
 * implementers running, design-reviewed, 2 tasks differ".
 */
export function roleSummary(card: Pick<SessionCard, "agents" | "holds" | "strategy">, defaultName?: string): string {
  return [roleWords(card), strategyWords(card, defaultName)].join(", ");
}

/**
 * The role and the running helpers: "coordinator, 4 implementers running" when every running subagent
 * has one type, else "coordinator, 2 agents running".
 */
export function roleWords(card: Pick<SessionCard, "agents">): string {
  const main = mainAgent(card.agents);
  // Only the subagents running now: every one the session ever started made "40 agents" of a session
  // running none (operator, 2026-12-12).
  const running = runningAgents(card.agents);
  const parts = [main?.role ?? "no role"];
  if (running.length > 0) parts.push(runningWords(running));
  return parts.join(", ");
}

/** The session's own strategy: the one the operator picked for it, else the app default's name. */
export function ownStrategy(card: Pick<SessionCard, "strategy">, defaultName?: string): string {
  return card.strategy ?? defaultName ?? "app default";
}

/**
 * The session's own strategy as an identity — `name@version` for a definition, a preset's name — so
 * it is compared and labelled by version: its listed (newest) version when the listing names it, else
 * the bare name (no version is then claimed). `undefined` when neither the session nor the app
 * default names one yet.
 */
export function sessionIdentity(card: Pick<SessionCard, "strategy">, defaultName?: string, listed?: readonly Pick<Strategy, "name">[]): string | undefined {
  const name = card.strategy ?? defaultName;
  if (name === undefined) return undefined;
  return listed?.find((s) => strategyName(s.name) === strategyName(name))?.name ?? name;
}

/**
 * The toggles of the session's own strategy, for `decisionsFor`: the listing's entry for it, else a
 * held task that runs exactly it (by name and version); `undefined` when neither says.
 */
export function sessionToggles(
  card: Pick<SessionCard, "strategy" | "holds">,
  defaultName?: string,
  listed?: readonly Pick<Strategy, "name" | "toggles">[],
): readonly DecisionToggle[] | undefined {
  const identity = sessionIdentity(card, defaultName, listed);
  if (identity === undefined) return undefined;
  const entry = listed?.find((s) => strategyName(s.name) === strategyName(identity));
  if (entry?.toggles !== undefined) return entry.toggles;
  const held = card.holds.find((h) => h.strategy !== null && sameRun(h.strategy.name, identity));
  return held?.strategy?.toggles;
}

/** Whether a task's strategy identity is the session's: the same name, and the same version when the session's is known. */
function sameRun(held: string, own: string): boolean {
  const h = strategyParts(held);
  const o = strategyParts(own);
  return h.name === o.name && (o.version === null || h.version === o.version);
}

/**
 * The open tasks of the session that run a strategy other than its own (`sessionIdentity`), in hold
 * order: another name, or the same name at another version than its newest listed one. Each comes
 * with the strategy it runs, or `null` when that cannot be read (which counts as differing). Finished
 * tasks ran what they ran and are not counted. Tasks on the session's own current version never
 * count: comparing a bare name with `name@2` once counted every one of them.
 */
export function strategyDiffers(
  card: Pick<SessionCard, "holds" | "strategy"> & Partial<Pick<SessionCard, "agents">>,
  defaultName?: string,
  listed?: readonly Pick<Strategy, "name">[],
): readonly Hold[] {
  const own = sessionIdentity(card, defaultName, listed) ?? ownStrategy(card, defaultName);
  const finished = (h: Hold): boolean => h.phase === "landed" || h.phase === "cancelled" || h.status === "done" || h.status === "cancelled";
  // Only what the session holds now (`holdsNow`): a task a finished agent was once bound to is not
  // the session's work, whatever rules it follows.
  const agents = card.agents ?? [];
  return card.holds.filter((h) => !finished(h) && holdsNow(h, agents) && (h.strategy === null || !sameRun(h.strategy.name, own)));
}

/** How many open tasks follow other rules, in words: "1 open task follows other rules". */
export function otherRulesWords(n: number): string {
  return n === 1 ? "1 open task follows other rules" : `${n} open tasks follow other rules`;
}

/**
 * The header's strategy words: the session's own strategy by its label ("agent-designs-agent-lands ·
 * v2"), then — only when some open tasks run other rules — how many: "…, 3 open tasks follow other
 * rules". Never a join of every task's strategy.
 */
export function strategyWords(card: Pick<SessionCard, "holds" | "strategy"> & Partial<Pick<SessionCard, "agents">>, defaultName?: string, listed?: readonly Pick<Strategy, "name">[]): string {
  const own = strategyLabel(sessionIdentity(card, defaultName, listed) ?? ownStrategy(card, defaultName));
  const n = strategyDiffers(card, defaultName, listed).length;
  return n === 0 ? own : `${own}, ${otherRulesWords(n)}`;
}

/**
 * How many subagents run, named by what every one of them shares: their mapped role first ("4
 * implementers running", where the agent type is `jkb-implementer`), else their type; mixed, untyped
 * or unmapped ones read "4 agents running".
 */
export function runningWords(running: readonly Pick<AgentFacts, "agent_type" | "role">[]): string {
  const kind = sharedWord(running.map((a) => a.role)) ?? sharedWord(running.map((a) => a.agent_type)) ?? "agent";
  return `${running.length} ${kind}${running.length === 1 ? "" : "s"} running`;
}

/** The one word every entry is, or `undefined` when they differ or any is missing. */
function sharedWord(words: readonly (string | null | undefined)[]): string | undefined {
  const [first] = words;
  if (first === null || first === undefined || first === "") return undefined;
  return words.every((w) => w === first) ? first : undefined;
}

/**
 * The subagents running now: `session.summary` gives them no end — none recorded (its stop, or its
 * session's last process end), or activity since it (one continued after it finished) — their
 * session has not ended, and jkb heard from them within the last half hour (one unheard for longer,
 * its stop lost, comes with an end at the moment it was last heard).
 */
export function runningAgents<A extends Pick<AgentFacts, "agent_id" | "ended_ms">>(agents: readonly A[]): readonly A[] {
  return agents.filter((a) => a.agent_id !== null && (a.ended_ms ?? null) === null);
}

/**
 * Whether `hold` is work the session holds now: it claims it, or a running agent of its works on it
 * (bound to it, or to its group's lead). A task only a finished agent is bound to — a designer of an
 * earlier swarm run, a reviewer long done — keeps its binding (a binding never moves, and is not a
 * claim, so nothing releases it), but nobody in the session is on it.
 */
export function holdsNow(hold: Pick<Hold, "claimed" | "bound_agents"> & Partial<Pick<Hold, "group_agents">>, agents: readonly AgentFacts[]): boolean {
  if (hold.claimed) return true;
  const running = new Set(runningAgents(agents).map((a) => a.agent_id));
  return hold.bound_agents.some((a) => running.has(a)) || (hold.group_agents ?? []).some((a) => running.has(a));
}

/** A running subagent as the header's hover lists it. */
export interface RunningEntry {
  /** Its type, else its role, else "subagent". */
  readonly name: string;
  /** The task it is bound to, by title; `null` when none. */
  readonly task: string | null;
  readonly started_ms: number | null;
  readonly last_active_ms: number | null;
  /** In a tool call now. */
  readonly live: boolean;
}

/**
 * The running subagents (`runningAgents`) for the header's hover, the most recently active first.
 * Nothing is judged by age: one quiet for two days is listed with exactly that last activity.
 */
export function runningList(card: Pick<SessionCard, "agents">): readonly RunningEntry[] {
  return runningAgents(card.agents)
    .map((a, i) => ({ a, i }))
    .sort((x, y) => (y.a.last_active_ms ?? -Infinity) - (x.a.last_active_ms ?? -Infinity) || x.i - y.i)
    .map(({ a }) => ({
      name: a.agent_type ?? a.role ?? "subagent",
      task: a.task_title ?? a.task,
      started_ms: a.started_ms ?? null,
      last_active_ms: a.last_active_ms ?? null,
      live: a.live,
    }));
}

/**
 * When anything last happened on the session's open work: the newest `touched_ms` over its holds that
 * have not finished. `null` when none is recorded.
 */
export function lastActivity(card: Pick<SessionCard, "holds">): number | null {
  let at: number | null = null;
  for (const h of card.holds) {
    const done = h.phase === "landed" || h.phase === "cancelled" || h.status === "done" || h.status === "cancelled";
    const t = h.touched_ms ?? null;
    if (!done && t !== null && (at === null || t > at)) at = t;
  }
  return at;
}

/** The subagents that have finished, the newest end first. */
export function finishedAgents<A extends Pick<AgentFacts, "agent_id" | "ended_ms">>(agents: readonly A[]): readonly A[] {
  return agents.filter((a) => a.agent_id !== null && (a.ended_ms ?? null) !== null).sort((a, b) => (b.ended_ms ?? 0) - (a.ended_ms ?? 0));
}

/** The holds the header shows before "+N", claimed first (bound-only ones dimmed). */
export const HOLDS_SHOWN = 2;

// ---- *Decisions* and *Agents* -----------------------------------------------------------------------

/** Who a toggle names, with the operator read as **you** (`@jkb/core`'s words, re-exported where it was). */
export { toggleWho } from "@jkb/core";

/** The review gate's attributes, in words. */
export function reviewGateWords(s: Pick<StrategyFacts, "repeated_rounds" | "repeated_scope">): string {
  const per = s.repeated_scope === "directory" ? "directory" : "file";
  return `a clean last review round; an area flagged in ${s.repeated_rounds} rounds of one ${per} is escalated`;
}

/** Where a credential's role came from, in words. */
export function roleFromWords(a: Pick<AgentFacts, "role_from" | "grant" | "agent_type">): string {
  switch (a.role_from) {
    case "credential":
      return a.grant === null ? "the container credential, checked on each call" : `role token (grant ${a.grant})`;
    case "container_default":
      return "the container credential — assumed: no tool call is in flight, and a session started with a role token acts as that token's role on its next call";
    case "agent_type":
      return a.agent_type === null ? "its agent type" : `agent type ${a.agent_type}`;
    case "none":
      return "no mapping: it holds no role";
    default:
      return a.role_from;
  }
}

/**
 * The operator-reserved decisions under the session's OWN strategy, for its main agent's role
 * (`decisionsFor`): what it may decide alone and what waits for the operator. Never mixed with the
 * rules other tasks of the session run, which *Tasks on other rules* lists apart: requiring every
 * held task's strategy made "approve designs" and "land" read as the operator's under a strategy
 * that gives both to the coordinator (operator screenshot, 2026-12-18).
 */
export function sessionDecisions(
  card: Pick<SessionCard, "agents" | "holds" | "strategy">,
  defaultName?: string,
  listed?: readonly Pick<Strategy, "name" | "toggles">[],
): readonly Decision[] {
  return decisionsFor(sessionToggles(card, defaultName, listed), mainAgent(card.agents)?.role ?? null);
}
