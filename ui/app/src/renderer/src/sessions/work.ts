//! A selected session as a page of sub-tabs (the Sessions tab design, "A session is a page of
//! sub-tabs, and a rail keeps what needs you beside the terminal"), kept apart from React so its
//! rules are tested without a window:
//! - **a task row**: the anatomy of the approved header rows — claim glyph, title, a phase bar from
//!   the strategy's phases, the phase in plain words, and "waiting on you: <what>" only when the step
//!   needs a decision no role but the operator's can make, else the agent on it (← in a tool call);
//! - **the Work tree**: each landing branch the session works toward, then each group's branch with
//!   its implementer or reviewer state, then the tasks; a landed group's tasks fold behind one
//!   disclosure of one-line finished rows;
//! - **a session's work** (`sessionWork`): the open rows a resume picks up and the finished rows, which
//!   the terminal area's Live elsewhere and Ended states draw, and the Ended summary's counts;
//! - **the needs-you rail**: pending run requests, tasks waiting on the operator, unseen failures —
//!   nothing else;
//! - **the sub-tab each session remembers**, and which sub-tab a jump opens;
//! - **the request tabs** ("A run request opened for review is a sub-tab of its own"): *Review & run*
//!   and *Output* open a temporary sub-tab after Agents & rules, at most three per session, each
//!   closing itself once its request has ended and that has been seen.
//
// Nothing here decides a phase, a role or a strategy: `session.summary` carries them (Rust's). What is
// decided here is presentation: order, grouping, wording.

import { groupOf, selfApprovalOf, type AgentFacts, type ExecView, type Hold, type SessionCard, type Strategy, type StrategyChange, type ToggleFacts } from "@jkb/core";

import type { ReviewOverlay } from "../executions/review";
import { FINISHED_SHOWN, requestsShown } from "../executions/shown";
import { runningAgents } from "./workspace";

// ---- the sub-tabs ----------------------------------------------------------------------------------

/** A session's fixed sub-tabs, in the order the row draws them; its request tabs follow them. */
export const SUB_TABS = ["terminal", "work", "history", "agents"] as const;
export type FixedSubTab = (typeof SUB_TABS)[number];

/**
 * A request tab, as a sub-tab: `request:<id>` (the Sessions tab design, "A run request opened for
 * review is a sub-tab of its own"). One tab per request, whether it shows the review or the output.
 */
export type RequestKey = `request:${string}`;

/** A sub-tab: one of the fixed four, or one of the session's request tabs. */
export type SubTab = FixedSubTab | RequestKey;

/** What each fixed sub-tab is called. */
export const SUB_TAB_LABEL: Readonly<Record<FixedSubTab, string>> = {
  terminal: "Terminal",
  work: "Work",
  history: "History",
  agents: "Agents & rules",
};

/** Whether `v` names a sub-tab: a fixed one, or a request tab's key. */
export function isSubTab(v: unknown): v is SubTab {
  return typeof v === "string" && ((SUB_TABS as readonly string[]).includes(v) || (v.startsWith("request:") && v.length > "request:".length));
}

/** The sub-tab of request `id`'s tab. */
export function requestKey(id: string): RequestKey {
  return `request:${id}`;
}

/** The request a sub-tab is the tab of; `undefined` for a fixed sub-tab. */
export function requestIdOf(sub: SubTab): string | undefined {
  return sub.startsWith("request:") ? sub.slice("request:".length) : undefined;
}

/**
 * A request tab: what it shows (the review, or the output — `review.ts`'s overlay, unchanged), and
 * whether it has been on screen since its request ended (`seen`), after which it closes itself as
 * soon as it is not on screen.
 */
export type RequestTab = ReviewOverlay & { readonly seen: boolean };

/** The most request tabs a session keeps open; opening one more closes the oldest. */
export const MAX_REQUEST_TABS = 3;

/** What a sub-tab is called on the row: its label, or a request tab's "exec-312 · review". */
export function subTabLabel(sub: SubTab, tabs: readonly RequestTab[] = []): string {
  const id = requestIdOf(sub);
  if (id === undefined) return SUB_TAB_LABEL[sub as FixedSubTab];
  return `${id} · ${tabs.find((t) => t.id === id)?.kind ?? "request"}`;
}

/** The sub-tab `session` shows: the one it was left on in this window, else the Terminal. */
export function subTabOf(memory: ReadonlyMap<string, SubTab>, session: string | undefined): SubTab {
  return (session === undefined ? undefined : memory.get(session)) ?? "terminal";
}

/** The memory once `session` shows `tab`; `memory` itself when nothing changed. */
export function withSubTab(memory: ReadonlyMap<string, SubTab>, session: string, tab: SubTab): ReadonlyMap<string, SubTab> {
  if (memory.get(session) === tab) return memory;
  const next = new Map(memory);
  next.set(session, tab);
  return next;
}

/** `session`'s request tabs, oldest first. */
export function requestTabsOf(v: PageView, session: string | undefined): readonly RequestTab[] {
  return (session === undefined ? undefined : v.reqs.get(session)) ?? [];
}

/** `session`'s sub-tabs, in the order the row draws them: the fixed four, then its request tabs. */
export function subTabsOf(v: PageView, session: string | undefined): readonly SubTab[] {
  return [...SUB_TABS, ...requestTabsOf(v, session).map((t) => requestKey(t.id))];
}

/** Whether `session` has `sub`: always for a fixed sub-tab; for a request tab, while it is open. */
export function hasSubTab(v: PageView, session: string, sub: SubTab): boolean {
  const id = requestIdOf(sub);
  return id === undefined || requestTabsOf(v, session).some((t) => t.id === id);
}

/**
 * The view once `session` shows `sub` — the sub-tab row's click, and every ask. A request tab that is
 * no longer open (closed, or closed itself) shows the Terminal instead.
 */
export function showSubTab(v: PageView, session: string, sub: SubTab): PageView {
  const subs = withSubTab(v.subs, session, hasSubTab(v, session, sub) ? sub : "terminal");
  return subs === v.subs ? v : { ...v, subs };
}

/**
 * The view once `session`'s tab for `shows.id` shows `shows`: the tab it has, changed in place (a
 * review that ran becomes its output, a decline holds the request), or a new tab after the others —
 * the oldest closing first beyond `MAX_REQUEST_TABS`. A tab whose request was ended and seen and that
 * now shows something else starts unseen again. Which sub-tab is shown is not changed here, except
 * that a session left on a tab this closed shows the Terminal.
 */
export function withRequestTab(v: PageView, session: string, shows: ReviewOverlay): PageView {
  const tabs = requestTabsOf(v, session);
  const at = tabs.findIndex((t) => t.id === shows.id);
  const was = tabs[at];
  const tab: RequestTab = { ...shows, seen: was !== undefined && was.kind === shows.kind ? was.seen : false };
  if (was !== undefined) {
    const next = [...tabs];
    next[at] = tab;
    return { ...v, reqs: new Map(v.reqs).set(session, next) };
  }
  const next = [...tabs, tab];
  const closed = next.slice(0, Math.max(0, next.length - MAX_REQUEST_TABS));
  let out: PageView = { ...v, reqs: new Map(v.reqs).set(session, next.slice(-MAX_REQUEST_TABS)) };
  for (const c of closed) out = leftClosed(out, session, c.id);
  return out;
}

/** The view once `session`'s tab for request `id` is closed (its ×): the Terminal if it was shown. */
export function closeRequestTab(v: PageView, session: string, id: string): PageView {
  const tabs = requestTabsOf(v, session);
  if (!tabs.some((t) => t.id === id)) return v;
  const rest = tabs.filter((t) => t.id !== id);
  const reqs = new Map(v.reqs);
  if (rest.length === 0) reqs.delete(session);
  else reqs.set(session, rest);
  return leftClosed({ ...v, reqs }, session, id);
}

/** A session left on request `id`'s tab, which has closed, shows the Terminal. */
function leftClosed(v: PageView, session: string, id: string): PageView {
  return v.subs.get(session) === requestKey(id) ? { ...v, subs: withSubTab(v.subs, session, "terminal") } : v;
}

/**
 * The view once the requests move or the screen changes — SessionsTab's request-tab effect is exactly
 * this. A tab `onScreen` (the session shown, on that sub-tab, with the Sessions tab showing) whose
 * request has `ended` is marked seen; a seen tab not on screen whose request is still ended closes
 * itself. Only a lasting end counts: a tab whose request is no longer ended is unseen again. So a tab is never closed
 * under the operator's eyes, and one whose ending they have not looked at stays. `v` itself when
 * nothing changed.
 */
export function settleRequestTabs(
  v: PageView,
  onScreen: { readonly session: string; readonly sub: SubTab } | undefined,
  ended: (id: string) => boolean,
): PageView {
  let out = v;
  for (const [session, tabs] of v.reqs) {
    for (const t of tabs) {
      const shown = onScreen !== undefined && onScreen.session === session && onScreen.sub === requestKey(t.id);
      const over = ended(t.id);
      if (t.seen !== (t.seen ? over : shown && over)) {
        // Seen once ended and on screen; unseen again the moment it is no longer ended, so a read that
        // missed a request between its lists (pending to running) never closes a live run's tab.
        const now = requestTabsOf(out, session).map((x) => (x.id === t.id ? { ...x, seen: over } : x));
        out = { ...out, reqs: new Map(out.reqs).set(session, now) };
      } else if (!shown && t.seen && over) {
        out = closeRequestTab(out, session, t.id);
      }
    }
  }
  return out;
}

/** A task's or a plan's timeline, which the History sub-tab shows in place of the session's own history. */
export interface OtherTimeline {
  readonly scope: "task" | "plan";
  readonly id: string;
}

/** A timeline a request or a place names, kept only when it is a task's or a plan's. */
export function otherOf(t: { readonly scope: string; readonly id: string } | undefined): OtherTimeline | undefined {
  return t !== undefined && (t.scope === "task" || t.scope === "plan") ? { scope: t.scope, id: t.id } : undefined;
}

/**
 * What the Sessions tab's page shows, apart from which session: each session's sub-tab, the task each
 * session's Work shows, and the timeline History shows (`other`) — **the one source** of what History
 * draws: the History sub-tab hands `other` to the pane it mounts, which never reads a request itself.
 */
export interface PageView {
  readonly subs: ReadonlyMap<string, SubTab>;
  readonly tasks: ReadonlyMap<string, string>;
  readonly other: OtherTimeline | undefined;
  /** Each session's request tabs, oldest first; a session with none has no entry. */
  readonly reqs: ReadonlyMap<string, readonly RequestTab[]>;
}

export const EMPTY_VIEW: PageView = { subs: new Map(), tasks: new Map(), other: undefined, reqs: new Map() };

/** A request to show a session: a jump, or *Back* restoring a place (`restoreOf`). */
export interface SessionAsk {
  readonly session: string;
  readonly sub?: SubTab;
  readonly task?: string;
  readonly timeline?: { readonly scope: string; readonly id: string };
  /** A request's review or output to open in its tab (*Review & run*, *Output*); its tab is shown. */
  readonly request?: { readonly kind: "review" | "output"; readonly id: string };
}

/**
 * The view once a session is asked for — SessionsTab's session-request effect is exactly this, then
 * picking the session. A request it names opens in its tab (`withRequestTab`), which is shown; else
 * the sub-tab it names (a request tab no longer open shows the Terminal). The task it names, and
 * History's timeline set to the one it names: **none unless it names one**, so *Back* to a session's
 * History shows the session's own history.
 */
export function afterSessionAsk(v: PageView, req: SessionAsk): PageView {
  const opened = req.request === undefined ? v : withRequestTab(v, req.session, { kind: req.request.kind, id: req.request.id });
  const sub = req.request === undefined ? req.sub : requestKey(req.request.id);
  const shown = sub === undefined ? opened : showSubTab(opened, req.session, sub);
  return {
    ...shown,
    tasks: req.task === undefined ? v.tasks : new Map(v.tasks).set(req.session, req.task),
    // Opening a request's tab leaves History's timeline as it was: History still shows it after.
    other: req.request === undefined ? otherOf(req.timeline) : v.other,
  };
}

/**
 * Whether picking `session` with the page `v` (the view once the pick is done) gives its terminal the
 * keyboard: only when the Terminal sub-tab is what is shown. A request's page, Work, History or Agents
 * & rules over a live Claude terminal never leaves the keys going to it (Escape would interrupt it,
 * Enter would submit its prompt).
 */
export function terminalTakesFocus(v: PageView, session: string): boolean {
  return subTabOf(v.subs, session) === "terminal";
}

/** Where a request is: its session, or why it cannot be known. */
export type RequestSession = { readonly ok: true; readonly session: string } | { readonly ok: false; readonly why: string };

/**
 * The session a request belongs to, for opening its tab with no session shown: from the requests the
 * window holds, else from `status` (`exec.status`), else why not — said on screen, never a silent
 * nothing.
 */
export async function sessionOfRequest(
  id: string,
  known: readonly Pick<ExecView, "id" | "session">[],
  status: (id: string) => Promise<{ readonly ok: true; readonly value: Pick<ExecView, "session"> } | { readonly ok: false; readonly error: { readonly message: string } }>,
): Promise<RequestSession> {
  const held = known.find((v) => v.id === id);
  if (held !== undefined) return { ok: true, session: held.session };
  const read = await status(id);
  if (!read.ok) return { ok: false, why: `Cannot open ${id}: its session could not be read (${read.error.message}).` };
  if (read.value.session === "") return { ok: false, why: `Cannot open ${id}: it names no session.` };
  return { ok: true, session: read.value.session };
}

/**
 * The view once a timeline link is followed — SessionsTab's timeline-request effect is exactly this.
 * A session's timeline picks that session (`pick`) on its History, its own history; a task's or a
 * plan's becomes History's timeline, on the shown session's History when one is shown.
 */
export function afterTimelineAsk(
  v: PageView,
  req: { readonly scope: string; readonly id: string },
  shown: string | undefined,
): { readonly view: PageView; readonly pick: string | undefined } {
  const asked = otherOf(req);
  if (asked === undefined) return { view: { ...v, subs: withSubTab(v.subs, req.id, subTabFor("event")), other: undefined }, pick: req.id };
  return { view: { ...v, subs: shown === undefined ? v.subs : withSubTab(v.subs, shown, "history"), other: asked }, pick: undefined };
}

/**
 * What *Back* asks for to restore a Sessions-tab place — App.tsx's `back` is exactly this: a session's
 * place as ONE session request carrying its sub-tab, task and timeline (none included); with no
 * session, its timeline alone; else nothing to ask (the tab alone is shown).
 */
export function restoreOf(place: {
  readonly session?: string;
  readonly sub?: SubTab;
  readonly task?: string;
  readonly timeline?: { readonly scope: TimelineScopeName; readonly id: string };
}):
  | { readonly kind: "session"; readonly session: string; readonly at: { readonly sub?: SubTab; readonly task?: string; readonly timeline?: { readonly scope: TimelineScopeName; readonly id: string } } }
  | { readonly kind: "timeline"; readonly scope: TimelineScopeName; readonly id: string }
  | { readonly kind: "none" } {
  if (place.session !== undefined) {
    return {
      kind: "session",
      session: place.session,
      at: {
        ...(place.sub === undefined ? {} : { sub: place.sub }),
        ...(place.task === undefined ? {} : { task: place.task }),
        ...(place.timeline === undefined ? {} : { timeline: place.timeline }),
      },
    };
  }
  return place.timeline === undefined ? { kind: "none" } : { kind: "timeline", scope: place.timeline.scope, id: place.timeline.id };
}

/** `navigation.ts`'s `TimelineScope`, spelled here so this module needs nothing of React. */
export type TimelineScopeName = "session" | "task" | "plan";

/**
 * Which page covers the terminal: the session's sub-tab other than the Terminal (a request tab
 * included, drawn in the same place as the others and never over the sub-tab row); with no session
 * selected, a task's or plan's timeline a link asked for (History), so it has somewhere to draw.
 */
export function pageOf(hasSession: boolean, sub: SubTab, other: OtherTimeline | undefined): SubTab | undefined {
  if (!hasSession) return other === undefined ? undefined : "history";
  return sub === "terminal" ? undefined : sub;
}

/**
 * Whether what a page covers — the stage (the terminal pane, mounted and sized as ever) and the rail —
 * is inert: whenever a page is shown over them. Covered, nothing under it can be reached by the
 * keyboard, clicked, or read out: no Tab onto a rail button, no Enter into a hidden terminal.
 */
export function coveredInert(page: SubTab | undefined): boolean {
  return page !== undefined;
}

/**
 * Where the Sessions tab is, for *Back*: the session and its sub-tab, the task Work shows, and the
 * timeline History shows — whatever the page shows is in the place, so *Back* restores it exactly.
 */
export function sessionPlace(s: {
  readonly session: string | undefined;
  readonly sub: SubTab;
  readonly page: SubTab | undefined;
  readonly task: string | undefined;
  readonly other: OtherTimeline | undefined;
  readonly name: string | undefined;
  /** The session's request tabs, to name the one it is on. */
  readonly tabs?: readonly RequestTab[];
}): {
  readonly tab: "sessions";
  readonly session?: string;
  readonly sub?: SubTab;
  readonly task?: string;
  readonly timeline?: OtherTimeline;
  readonly label?: string;
} {
  const label = s.name === undefined ? undefined : s.sub === "terminal" ? s.name : `${s.name} · ${subTabLabel(s.sub, s.tabs)}`;
  const task = s.page === "work" ? s.task : undefined;
  const other = s.page === "history" ? s.other : undefined;
  return {
    tab: "sessions",
    ...(s.session === undefined ? {} : { session: s.session, sub: s.sub }),
    ...(task === undefined ? {} : { task }),
    ...(other === undefined ? {} : { timeline: other }),
    ...(label === undefined ? (other === undefined ? {} : { label: "a timeline" }) : { label }),
  };
}

/**
 * Whether a recorded Sessions-tab place still exists, for *Back* to skip the ones that do not — the
 * tab reports exactly this: a place with no session always does; one with a session, while the
 * session is still `known` and the sub-tab it was on is still open (a request tab that has closed is
 * gone).
 */
export function sessionPlaceExists(
  v: PageView,
  p: { readonly session?: string; readonly sub?: SubTab },
  known: (session: string) => boolean,
): boolean {
  if (p.session === undefined) return true;
  return (p.sub === undefined || hasSubTab(v, p.session, p.sub)) && known(p.session);
}

/** What a jump into a session shows. */
export type JumpTarget = "task" | "run" | "event";

/** The sub-tab that shows what a jump names: a task is in Work; a run or an event is in History. */
export function subTabFor(target: JumpTarget): SubTab {
  return target === "task" ? "work" : "history";
}

// ---- a task row --------------------------------------------------------------------------------------

/** A phase in plain words; the raw phase goes in the row's explanation. */
export const PHASE_WORDS: Readonly<Record<string, string>> = {
  design: "designing",
  design_review: "awaiting design approval",
  implement: "implementing",
  review: "in review",
  systemic_review: "in systemic review",
  landable: "ready to land",
  landed: "landed",
  cancelled: "cancelled",
};

/** The phases a task whose strategy cannot be read is drawn against: the default graph's. */
export const DEFAULT_PHASES: readonly string[] = ["design", "design_review", "implement", "review", "landable", "landed"];

/** A phase, or a status when there is no phase, in plain words; a word this app does not know, unchanged but spaced. */
export function phaseWords(phase: string | null, status: string | null): string {
  if (phase !== null) return PHASE_WORDS[phase] ?? phase.replaceAll("_", " ");
  return status === null ? "no phase" : status.replaceAll("_", " ");
}

/**
 * The progress bar: one step per phase before `landed` (five for the default graph), `done` of them
 * finished. A landed task has every step done; a cancelled one, none; a phase off the path (the
 * systemic review) counts as the review it came from.
 */
export interface PhaseBar {
  readonly steps: readonly string[];
  readonly done: number;
  /** The step it is on; `null` when landed, cancelled or unknown. */
  readonly current: number | null;
}

export function phaseBar(phases: readonly string[] | undefined, phase: string | null): PhaseBar {
  const path = phases !== undefined && phases.length > 0 ? phases : DEFAULT_PHASES;
  const steps = path.filter((p) => p !== "landed");
  if (phase === "landed") return { steps, done: steps.length, current: null };
  const at = steps.indexOf(phase === "systemic_review" ? "review" : (phase ?? ""));
  return at < 0 ? { steps, done: 0, current: null } : { steps, done: at, current: at };
}

/**
 * A row's phase in plain words, from the phase and who builds it: a task whose design is approved
 * (`implement`) that no running subagent is bound to (to it, or to its group's lead) is "approved,
 * not started", never "implementing" like one being built — whether or not the coordinator holds its
 * claim: the coordinator's own claim is not an implementer (review round 1, 2026-12-17). One awaiting
 * design approval says whose it waits on, from its strategy's `approves_design` toggle (you alone, or
 * a role besides you). Any other phase is `phaseWords`'.
 */
export function rowPhaseWords(hold: Pick<Hold, "phase" | "status" | "strategy">, building: boolean): string {
  if (hold.phase === "implement" && !building) return "approved, not started";
  if (hold.phase === "design_review" && hold.strategy !== null) {
    const roles = hold.strategy.toggles.find((t) => t.name === "approves_design")?.roles ?? [];
    const others = roles.filter((r) => r !== "operator");
    if (roles.length > 0) return others.length === 0 ? "awaiting your design approval" : `awaiting design approval: ${others.join(" or ")} or you`;
  }
  return phaseWords(hold.phase, hold.status);
}

/** Which decision a step asks of the operator. */
const DECISIONS: readonly { readonly phase: string; readonly toggle: string; readonly what: string }[] = [
  { phase: "design_review", toggle: "approves_design", what: "approve its design" },
  { phase: "landable", toggle: "lands", what: "land it" },
];

/**
 * "waiting on you: <what>", or `undefined`: only when the task's current step needs a decision no
 * role but the operator's can make (its toggle names the operator alone) — approving its design, or
 * landing it. The same facts *Must ask you* reads. A task whose strategy cannot be read waits on
 * nobody here: that is never guessed.
 */
export function waitingOnYou(hold: Pick<Hold, "phase" | "strategy">): string | undefined {
  if (hold.strategy === null || hold.phase === null) return undefined;
  const d = DECISIONS.find((x) => x.phase === hold.phase);
  if (d === undefined) return undefined;
  const roles = hold.strategy.toggles.find((t) => t.name === d.toggle)?.roles;
  return roles !== undefined && roles.length > 0 && roles.every((r) => r === "operator") ? d.what : undefined;
}

/** An agent as a row names it. */
export function agentName(a: Pick<AgentFacts, "agent_id" | "agent_type" | "role">): string {
  if (a.agent_id === null) return "main agent";
  return a.agent_type ?? a.role ?? "subagent";
}

/** The session's main agent, whether it runs or has ended. */
const mainAgent = (agents: readonly AgentFacts[]): AgentFacts | undefined => agents.find((a) => a.agent_id === null);

/**
 * The agent working on `hold`: a running subagent bound to it (one in a tool call first), else one
 * bound to its group's lead (`group_agents`: a swarm's implementer binds to the lead alone and builds
 * every task of the group), else the main agent when the session claims it and has not ended. A
 * finished agent works on nothing: a finished subagent's binding stays, and an ended session's claim
 * stays, but neither is anyone on the task.
 */
export function agentOn(hold: Pick<Hold, "uid" | "claimed"> & Partial<Pick<Hold, "group_agents">>, agents: readonly AgentFacts[]): AgentFacts | undefined {
  const running = runningAgents(agents);
  const group = new Set(hold.group_agents ?? []);
  for (const on of [running.filter((a) => a.task === hold.uid), running.filter((a) => a.agent_id !== null && group.has(a.agent_id))]) {
    const busy = on.find((a) => a.live);
    if (busy !== undefined) return busy;
    if (on[0] !== undefined) return on[0];
  }
  const main = mainAgent(agents);
  return hold.claimed && main !== undefined && (main.ended_ms ?? null) === null ? main : undefined;
}

/**
 * The running subagent building `hold`: one bound to it, else one bound to its group's lead. Never
 * the main agent: a coordinator's claim is not an implementer.
 */
export function builderOn(hold: Pick<Hold, "uid"> & Partial<Pick<Hold, "group_agents">>, agents: readonly AgentFacts[]): AgentFacts | undefined {
  const running = runningAgents(agents);
  const group = new Set(hold.group_agents ?? []);
  return running.find((a) => a.task === hold.uid) ?? running.find((a) => a.agent_id !== null && group.has(a.agent_id));
}

/**
 * What a row says on its right: waiting on you, the agent on it, or, for a task the session claims
 * once the session has ended, that resuming the session picks it up.
 */
export type RowRight =
  | { readonly kind: "you"; readonly what: string }
  | { readonly kind: "agent"; readonly name: string; readonly live: boolean }
  | { readonly kind: "resume" }
  | { readonly kind: "none" };

/** One task as a row draws it. */
export interface TaskRow {
  readonly uid: string;
  readonly title: string;
  /** ● the session claims it; ○ a subagent works it and the session holds no claim. */
  readonly glyph: "●" | "○";
  readonly claimed: boolean;
  readonly bar: PhaseBar;
  readonly phase: string;
  /** The raw phase (or status), for the explanation. */
  readonly rawPhase: string;
  /** Its design is approved and nobody has started it: no claim of the session, no agent on it. */
  readonly notStarted: boolean;
  readonly strategy: string | null;
  readonly right: RowRight;
  /** The dependencies it waits on: "waits on <task>". */
  readonly waitsOn: readonly { readonly uid: string; readonly title: string }[];
  readonly hold: Hold;
}

/**
 * A hold as a row. Its right slot, in order: waiting on you; else the agent on it; else, for a task the
 * session claims whose main agent has ended, a resume of this session picks it up; else nothing.
 */
export function taskRow(hold: Hold, agents: readonly AgentFacts[]): TaskRow {
  const you = waitingOnYou(hold);
  const agent = you === undefined ? agentOn(hold, agents) : undefined;
  const building = builderOn(hold, agents) !== undefined;
  const ended = mainAgent(agents)?.ended_ms ?? null;
  const resume = you === undefined && agent === undefined && hold.claimed && ended !== null;
  return {
    uid: hold.uid,
    title: hold.title,
    glyph: hold.claimed ? "●" : "○",
    claimed: hold.claimed,
    bar: phaseBar(hold.strategy?.phases, hold.phase),
    phase: rowPhaseWords(hold, building),
    rawPhase: hold.phase ?? hold.status ?? "none",
    notStarted: hold.phase === "implement" && !building,
    strategy: hold.strategy?.name ?? null,
    right:
      you !== undefined
        ? { kind: "you", what: you }
        : agent !== undefined
          ? { kind: "agent", name: agentName(agent), live: agent.live }
          : resume
            ? { kind: "resume" }
            : { kind: "none" },
    waitsOn: hold.waits_on,
    hold,
  };
}

/** A row's rank: waiting on you, then live (an agent in a tool call), then claimed, then bound-only. */
function rank(r: TaskRow): number {
  if (r.right.kind === "you") return 0;
  if (r.right.kind === "agent" && r.right.live) return 1;
  return r.claimed ? 2 : 3;
}

/** Rows in the order drawn; within a rank, as the holds came (claim order), so nothing reorders on a whim. */
export function orderRows(rows: readonly TaskRow[]): readonly TaskRow[] {
  return rows
    .map((r, i) => ({ r, i }))
    .sort((a, b) => rank(a.r) - rank(b.r) || a.i - b.i)
    .map((x) => x.r);
}

/** "waits on <task>", "waits on <task> +1", or `undefined`. */
export function waitsOnWords(r: Pick<TaskRow, "waitsOn">): string | undefined {
  const [first, ...rest] = r.waitsOn;
  if (first === undefined) return undefined;
  return rest.length === 0 ? `waits on ${first.title}` : `waits on ${first.title} +${rest.length}`;
}

// ---- the Work tree ----------------------------------------------------------------------------------

/** One group of tasks: a swarm's group (its lead), else the tasks on one branch, else one task. */
export interface WorkGroup {
  readonly key: string;
  /** The group's lead task, for a swarm's group. */
  readonly lead: string | null;
  /** The branch the group's work is on, when its tasks name one. */
  readonly branch: string | null;
  readonly rows: readonly TaskRow[];
  /** Every task in it has landed (or will not be done). */
  readonly landed: boolean;
  /** Its implementer or reviewer state, in words. */
  readonly state: string;
}

/** A branch the session's work lands on, and the groups landing there. */
export interface WorkLanding {
  /** The landing branch; `null` for work that records none yet. */
  readonly onto: string | null;
  /** The newest pull request any of its tasks records. */
  readonly pr: number | null;
  /** The groups still in flight. */
  readonly groups: readonly WorkGroup[];
  /** The landed groups. */
  readonly landed: readonly WorkGroup[];
  /** The landed groups' tasks as one-line finished rows, folded behind one disclosure. */
  readonly finished: readonly FinishedRow[];
}

/** How a finished task ended. */
export type FinishedEnd = "landed" | "cancelled";

/**
 * How `h` finished, or `undefined` while it is open: landed when its phase is landed or its status
 * done; cancelled when its phase or status is cancelled.
 */
export function finishedAs(h: Pick<Hold, "phase" | "status">): FinishedEnd | undefined {
  if (h.phase === "landed" || h.status === "done") return "landed";
  if (h.phase === "cancelled" || h.status === "cancelled") return "cancelled";
  return undefined;
}

const isLanded = (h: Hold): boolean => finishedAs(h) !== undefined;

/** A finished task as its one-line row: the title (cut by the layout), and how it ended. */
export interface FinishedRow {
  readonly uid: string;
  /** The whole title; the layout cuts it to one line. */
  readonly title: string;
  readonly end: FinishedEnd;
  readonly onto: string | null;
  readonly pr: number | null;
}

/** A finished hold as its row. */
function finishedRow(h: Hold, end: FinishedEnd): FinishedRow {
  return { uid: h.uid, title: h.title, end, onto: h.onto, pr: h.pr };
}

/** A landing branch's finished work: how many of its tasks landed and how many were cancelled. */
export interface LandingCount {
  /** The landing branch; `null` for finished work that records none. */
  readonly onto: string | null;
  /** The newest pull request among the holds landing there. */
  readonly pr: number | null;
  readonly landed: number;
  readonly cancelled: number;
}

/** A session's tasks split for drawing: the open work a resume picks up, then the finished work. */
export interface SessionWork {
  /** The open tasks, as rows, in row order (waiting on you first). */
  readonly open: readonly TaskRow[];
  /** The finished tasks, in hold order: there is no landed time to order them by. */
  readonly finished: readonly FinishedRow[];
  /** The finished work per landing branch, branches in the order first held, `null` last. */
  readonly landings: readonly LandingCount[];
}

/**
 * The one split of a session's holds that the terminal area (Live elsewhere and Ended) and the Ended
 * summary read: open rows (`taskRow`, in `orderRows` order) and finished rows (`finishedAs`), with
 * the finished counts per landing branch. Nothing here decides a phase: `session.summary` carries it.
 */
export function sessionWork(card: Pick<SessionCard, "holds" | "agents">): SessionWork {
  const open: TaskRow[] = [];
  const finished: FinishedRow[] = [];
  const counts = new Map<string | null, { pr: number | null; landed: number; cancelled: number }>();
  for (const h of card.holds) {
    const c = counts.get(h.onto) ?? { pr: null, landed: 0, cancelled: 0 };
    if (h.pr !== null && (c.pr === null || h.pr > c.pr)) c.pr = h.pr;
    counts.set(h.onto, c);
    const end = finishedAs(h);
    if (end === undefined) {
      open.push(taskRow(h, card.agents));
      continue;
    }
    finished.push(finishedRow(h, end));
    c[end] += 1;
  }
  const landings = [...counts]
    .filter(([, c]) => c.landed + c.cancelled > 0)
    .map(([onto, c]) => ({ onto, pr: c.pr, landed: c.landed, cancelled: c.cancelled }));
  return {
    open: orderRows(open),
    finished,
    landings: [...landings.filter((l) => l.onto !== null), ...landings.filter((l) => l.onto === null)],
  };
}

/** What the Ended state's one-line summary says, beside *Resume here*. */
export interface EndedSummary {
  /** When the session ended, as the registry recorded it. */
  readonly endedAt: number | null;
  /** The landing branches that something landed on. */
  readonly landings: readonly LandingCount[];
  readonly landed: number;
  readonly cancelled: number;
  readonly open: number;
}

/** The Ended summary of a session's work (`sessionWork`). */
export function endedSummary(endedAt: number | null, w: SessionWork): EndedSummary {
  const landed = w.landings.reduce((n, l) => n + l.landed, 0);
  const cancelled = w.landings.reduce((n, l) => n + l.cancelled, 0);
  return { endedAt, landings: w.landings.filter((l) => l.landed > 0), landed, cancelled, open: w.open.length };
}

/**
 * A group's implementer or reviewer state: each agent bound to one of its tasks, by role, with ←
 * when in a tool call; with none, what its furthest task waits for; and its review round when one
 * is recorded.
 */
export function groupState(holds: readonly Hold[], agents: readonly AgentFacts[]): string {
  if (holds.length > 0 && holds.every(isLanded)) return "landed";
  const uids = new Set(holds.map((h) => h.uid));
  const leads = new Set(holds.flatMap((h) => h.group_agents ?? []));
  // Only running subagents are on it: a finished reviewer's binding stays, and "no reviewer on it" is then true.
  const on = runningAgents(agents).filter((a) => (a.task !== null && uids.has(a.task)) || (a.agent_id !== null && leads.has(a.agent_id)));
  const parts: string[] = [];
  if (on.length > 0) {
    for (const a of on) parts.push(`${a.role ?? agentName(a)} ${a.live ? "working ←" : "on it"}`);
  } else {
    const phases = new Set(holds.map((h) => h.phase));
    if (phases.has("review") || phases.has("systemic_review")) parts.push("no reviewer on it");
    else if (phases.has("implement")) parts.push("no implementer on it");
  }
  const rounds = Math.max(0, ...holds.map((h) => h.review_rounds));
  if (rounds > 0) parts.push(`review round ${rounds}`);
  return parts.join(" · ");
}

/**
 * Whether `hold` is work the session holds now: it claims it, or a running agent of its works on it
 * (bound to it, or to its group's lead). A task only a finished agent is bound to — a designer of an
 * earlier swarm run, a reviewer long done — keeps its binding (a binding never moves, and is not a
 * claim, so nothing releases it), but nobody in the session is on it.
 */
export function holdsNow(hold: Pick<Hold, "claimed" | "bound_agents" | "group_agents">, agents: readonly AgentFacts[]): boolean {
  if (hold.claimed) return true;
  const running = new Set(runningAgents(agents).map((a) => a.agent_id));
  return hold.bound_agents.some((a) => running.has(a)) || (hold.group_agents ?? []).some((a) => running.has(a));
}

/**
 * Whether `hold` is earlier work, drawn apart from the tree: open, not held now (`holdsNow`), and
 * judged earlier by `session.summary` (`Hold.earlier`: unclaimed, and nothing happened on it since
 * the session's current process started — Rust's rule, told by time from the session's own
 * records). So a design this process approved, or one its finished designer just submitted, stays
 * in the tree; only what an earlier process left behind goes apart. Finished tasks stay in the
 * tree's landed rows: they are what the session did.
 */
export function isEarlier(hold: Hold, agents: readonly AgentFacts[]): boolean {
  return hold.earlier === true && !holdsNow(hold, agents) && finishedAs(hold) === undefined;
}

/** The session's earlier work (`isEarlier`), in hold order. */
export function earlierHolds(card: Pick<SessionCard, "holds" | "agents">): readonly Hold[] {
  return card.holds.filter((h) => isEarlier(h, card.agents));
}

/**
 * The session's in-flight tree from the holds it holds now (`holdsNow`) and its finished ones; the
 * open rest are `earlierHolds`, drawn apart:
 * landing branches in the order their first task was held (work that records none last), each with
 * its groups — by `Hold.group`, the key Rust decides: a swarm's group by its lead, else the tasks on
 * one branch, else one task alone — and each group's rows in row order. A group whose every task has
 * landed folds into its landing's finished rows.
 */
export function workTree(card: Pick<SessionCard, "holds" | "agents">): readonly WorkLanding[] {
  const groups = new Map<string, Hold[]>();
  for (const h of card.holds) {
    if (isEarlier(h, card.agents)) continue;
    // Rust's key; a hold built without one (an older daemon's is derived on decoding) by the same rule.
    const key = h.group || groupOf(h);
    const g = groups.get(key);
    if (g === undefined) groups.set(key, [h]);
    else g.push(h);
  }
  const landings = new Map<string | null, { pr: number | null; groups: WorkGroup[]; landed: WorkGroup[] }>();
  for (const [key, holds] of groups) {
    const onto = holds.find((h) => h.onto !== null)?.onto ?? null;
    const group: WorkGroup = {
      key,
      lead: holds[0]?.lead ?? null,
      branch: holds.find((h) => h.branch !== null)?.branch ?? null,
      rows: orderRows(holds.map((h) => taskRow(h, card.agents))),
      landed: holds.every(isLanded),
      state: groupState(holds, card.agents),
    };
    const pr = holds.reduce<number | null>((m, h) => (h.pr !== null && (m === null || h.pr > m) ? h.pr : m), null);
    const l = landings.get(onto) ?? { pr: null, groups: [], landed: [] };
    if (pr !== null && (l.pr === null || pr > l.pr)) l.pr = pr;
    (group.landed ? l.landed : l.groups).push(group);
    landings.set(onto, l);
  }
  const out = [...landings].map(([onto, l]) => ({ onto, pr: l.pr, groups: l.groups, landed: l.landed, finished: finishedRowsOf(l.landed) }));
  return [...out.filter((l) => l.onto !== null), ...out.filter((l) => l.onto === null)];
}

/** Landed groups' tasks as finished rows, in group then row order. */
function finishedRowsOf(groups: readonly WorkGroup[]): readonly FinishedRow[] {
  return groups.flatMap((g) => g.rows.map((r) => finishedRow(r.hold, finishedAs(r.hold) ?? "landed")));
}

/**
 * What the header says of the session's branch: the branch its checkout is on, as read; else how
 * many branches its claimed tasks name ("3 branches"), never one of them as if it were the session's;
 * else nothing.
 */
export function branchWords(card: Pick<SessionCard, "branch" | "holds">): string | undefined {
  if (card.branch !== null) return card.branch;
  const named = new Set(card.holds.filter((h) => h.claimed && h.branch !== null).map((h) => h.branch));
  return named.size === 0 ? undefined : named.size === 1 ? "1 branch" : `${named.size} branches`;
}

// ---- the rail --------------------------------------------------------------------------------------

/**
 * What the needs-you rail holds: first what needs the operator now (its pending requests, its tasks
 * waiting on the operator, its unseen failures), then, below a quiet divider, its running requests
 * and its recent finished ones, so every request of the session — of any target — can be reopened
 * from here after its tab is closed.
 */
export interface Rail {
  /** The session's pending run requests, oldest first. */
  readonly requests: readonly ExecView[];
  /** Its tasks waiting on the operator, in row order. */
  readonly tasks: readonly TaskRow[];
  /** Its failed runs the operator has not opened, newest first. */
  readonly failures: readonly ExecView[];
  /** How many things need the operator: the header's "N need you". Running and recent rows are not counted. */
  readonly count: number;
  /** Its running requests, oldest first: never hidden. */
  readonly running: readonly ExecView[];
  /** Its most recent other finished requests, newest first, at most the limit asked. */
  readonly recent: readonly ExecView[];
  /** The N of *Show N more*, 0 when there are no more. */
  readonly more: number;
}

/**
 * The rail for `session`, in `requestsShown`'s order: its pending requests, its tasks waiting on the
 * operator, its unseen failures (among its own history read and the window's newest finished
 * requests, the same read the chips' dots come from); then its running requests, never hidden, and
 * its recent finished ones — `limit` of them (5 at first), from `finished`, the session's own
 * newest-first history, with *Show N more* adding twenty. `count` is only what needs the operator.
 */
export function railOf(input: {
  readonly session: string;
  readonly open: readonly ExecView[];
  readonly ended: readonly ExecView[];
  readonly unseen: (v: ExecView) => boolean;
  readonly card: Pick<SessionCard, "holds" | "agents"> | undefined;
  /** The session's own requests, newest first, as far as its read went. */
  readonly finished?: readonly ExecView[];
  /** How many recent finished requests to show. */
  readonly limit?: number;
  /** The session's own read stopped before its oldest request. */
  readonly unread?: boolean;
}): Rail {
  const mine = (v: ExecView): boolean => v.session === input.session;
  const shown = requestsShown({
    open: input.open.filter(mine),
    finished: (input.finished ?? []).filter(mine),
    known: input.ended.filter(mine),
    unseen: input.unseen,
    limit: input.limit ?? FINISHED_SHOWN,
    ...(input.unread === undefined ? {} : { unread: input.unread }),
  });
  const requests = shown.waiting;
  const failures = shown.unseen;
  const tasks = input.card === undefined ? [] : orderRows(input.card.holds.map((h) => taskRow(h, input.card?.agents ?? []))).filter((r) => r.right.kind === "you");
  return {
    requests,
    tasks,
    failures,
    count: requests.length + tasks.length + failures.length,
    running: shown.running,
    recent: shown.recent,
    more: shown.more,
  };
}

/** A sub-tab's count, or a dot, on the sub-tab row: what is new or waiting there. */
export type Badge = { readonly kind: "count"; readonly n: number; readonly alert: boolean } | { readonly kind: "dot" };

/**
 * The badges, only where something is new or waiting: Terminal counts what the rail holds; Work, its
 * tasks waiting on the operator; History, a dot for an unseen failure; Agents & rules, nothing.
 */
export function subTabBadges(rail: Rail): Partial<Record<SubTab, Badge>> {
  const out: Partial<Record<SubTab, Badge>> = {};
  if (rail.count > 0) out.terminal = { kind: "count", n: rail.count, alert: true };
  if (rail.tasks.length > 0) out.work = { kind: "count", n: rail.tasks.length, alert: true };
  if (rail.failures.length > 0) out.history = { kind: "dot" };
  return out;
}

// ---- Agents & rules ------------------------------------------------------------------------------

/** One block under Rules: a strategy, once, with the tasks that run it. */
export interface RulesBlock {
  readonly strategy: NonNullable<Hold["strategy"]>;
  readonly tasks: readonly Hold[];
}

/**
 * Rules shows each strategy once, not once per task: the distinct strategies in hold order, each with
 * its tasks; and apart, each task whose strategy cannot be read, with the reason. A strategy that
 * came from two places (this session's choice for one task, the app default for another) is two
 * blocks, so each block names one origin.
 */
export function rulesOf(holds: readonly Hold[]): { readonly blocks: readonly RulesBlock[]; readonly unreadable: readonly Hold[] } {
  const blocks = new Map<string, { strategy: NonNullable<Hold["strategy"]>; tasks: Hold[] }>();
  const unreadable: Hold[] = [];
  for (const h of holds) {
    if (h.strategy === null) {
      unreadable.push(h);
      continue;
    }
    const key = `${h.strategy.name}\u0000${h.strategy.from}\u0000${h.strategy.from_session ?? ""}`;
    const b = blocks.get(key);
    if (b === undefined) blocks.set(key, { strategy: h.strategy, tasks: [h] });
    else b.tasks.push(h);
  }
  return { blocks: [...blocks.values()], unreadable };
}

/**
 * Where a strategy came from, in the words a Rules block names it by, read from `session`'s page:
 * "this session", "app default", "pinned by you", or "another session" for one pinned by a different
 * session's choice. A word a newer jkb added is shown as sent.
 */
export function fromWords(s: { readonly from: string; readonly from_session: string | null }, session: string): string {
  switch (s.from) {
    case "default":
      return "app default";
    case "operator":
      return "pinned by you";
    case "session":
      return s.from_session === session ? "this session" : "another session";
    default:
      return s.from;
  }
}

/** A strategy's collapsed line: "design-reviewed · 3 tasks · this session". */
export function rulesLine(b: RulesBlock, session: string): string {
  return `${b.strategy.name} · ${b.tasks.length === 1 ? "1 task" : `${b.tasks.length} tasks`} · ${fromWords(b.strategy, session)}`;
}

/**
 * Who approves designs and who lands under a strategy, in plain words for the picker:
 * "Approves designs: you, coordinator. Lands: you." Empty when the listing carries no toggles (an
 * older jkb).
 */
export function togglesWords(
  toggles: readonly (Pick<ToggleFacts, "label" | "roles"> & { readonly phases?: readonly string[] })[] | undefined,
): string {
  if (toggles === undefined) return "";
  return toggles
    .map((t) => {
      const label = t.label.charAt(0).toUpperCase() + t.label.slice(1);
      return `${label}: ${toggleHolderWords(t)}.`;
    })
    .join(" ");
}

/**
 * Who holds a toggle, and — for a phase-valued one (`edits_design`) — in which phases: `you,
 * coordinator in awaiting design approval`. Its phases are its holder's; the operator holds it in
 * every phase.
 */
export function toggleHolderWords(t: Pick<ToggleFacts, "roles"> & { readonly phases?: readonly string[] }): string {
  const phases = t.phases ?? [];
  if (phases.length === 0) return whoWords(t.roles);
  return `${whoWords(t.roles)} in ${phases.map((p) => PHASE_WORDS[p] ?? p.replaceAll("_", " ")).join(", ")}`;
}

/** What a design change approved by its own author gets, in words. */
export function selfApprovalWords(policy: string): string {
  switch (policy) {
    case "allow":
      return "allowed";
    case "mark":
      return "allowed, and marked until someone else approves it";
    case "refuse":
      return "refused";
    default:
      return policy;
  }
}

/**
 * A picker entry's line: the strategy's name, its sentence, who approves designs and lands, and —
 * when it is not the default refusal — what a self-approved design change gets.
 */
export function strategyOptionWords(s: Pick<Strategy, "name" | "describe" | "toggles" | "spec">): string {
  const who = togglesWords(s.toggles);
  const policy = selfApprovalOf(s);
  const self = policy === "refuse" ? "" : ` Self-approved design changes: ${selfApprovalWords(policy)}.`;
  const tail = `${who}${self}`.trim();
  return tail === "" ? `${s.name} — ${s.describe}` : `${s.name} — ${s.describe} ${tail}`;
}

/**
 * The confirmation before a session's strategy is chosen: how many tasks change and from what, or
 * that none does now and what its new work will run. `strategy` is `null` for the app default,
 * shown as `defaultName`.
 */
export function strategyConfirmWords(
  strategy: string | null,
  defaultName: string,
  changes: readonly StrategyChange[],
  session: string,
): string {
  const to = strategy === null ? `the app default (${defaultName})` : strategy;
  const later =
    strategy === null
      ? "Tasks it files or claims from now on run the app default."
      : `Tasks it files or claims from now on, with no strategy of their own, run ${strategy}.`;
  if (changes.length === 0) return `No task of this session changes now. ${later}`;
  const counts = new Map<string, number>();
  for (const c of changes) {
    const from = `${c.from} (${fromWords({ from: c.from_source, from_session: c.from_session }, session)})`;
    counts.set(from, (counts.get(from) ?? 0) + 1);
  }
  const froms = [...counts].map(([from, n]) => `${n} from ${from}`).join(", ");
  const tasks = changes.length === 1 ? "1 task" : `${changes.length} tasks`;
  return `Pin ${to} to ${tasks} of this session that ${changes.length === 1 ? "has" : "have"} not landed: ${froms}. ${later}`;
}

/** Who holds a toggle, in words, the operator read as "you" (plain ink: red is only for "waiting on you"). */
export function whoWords(roles: readonly string[]): string {
  return roles.length === 0 ? "nobody" : roles.map((r) => (r === "operator" ? "you" : r)).join(", ");
}

/**
 * The credential an agent acts through, in a few words for *Acts as*' one line; where that came from
 * (observed or assumed, and why) is the explanation behind its ⓘ (`roleFromWords`).
 */
export function credentialWords(a: Pick<AgentFacts, "role_from" | "grant" | "agent_type">): string {
  switch (a.role_from) {
    case "credential":
      return a.grant === null ? "container credential" : `role token (grant ${a.grant})`;
    case "container_default":
      return "container credential (assumed)";
    case "agent_type":
      return a.agent_type === null ? "its agent type" : `agent type ${a.agent_type}`;
    case "none":
      return "no credential";
    default:
      return a.role_from;
  }
}

/** *Must ask you* as one line: "run requests · approve designs · land · grant reviewers". */
export function mustAskLine(asks: readonly string[]): string {
  return asks.map((a) => (a.startsWith("run anything outside its sandbox") ? "run requests" : a)).join(" · ");
}
