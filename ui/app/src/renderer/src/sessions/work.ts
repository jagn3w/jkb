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
//!   nothing else; its switch between Run requests and Read & decide (every design waiting on you,
//!   in any session), each position's count, and the position each session shows in the window;
//! - **the sub-tab each session remembers**, and which sub-tab a jump opens;
//! - **the request tabs** ("A run request opened for review is a sub-tab of its own"): *Review & run*
//!   and *Output* open a temporary sub-tab after Settings, at most three per session, each
//!   closing itself once its request has ended and that has been seen; *Read & decide* opens a
//!   task's design waiting on you in one too, closing itself once the task has left design review.
//
// Nothing here decides a phase, a role or a strategy: `session.summary` carries them (Rust's). What is
// decided here is presentation: order, grouping, wording.

import {
  groupOf,
  isDefaultTrunk,
  isLanding,
  landingOrder,
  onlyYou,
  parseArgv,
  phaseWord,
  selfApprovalOf,
  strategyLabel,
  strategyParts,
  waitsOnOperator,
  whoWords,
  type AgentFacts,
  type BranchFacts,
  type DecisionKey,
  type ExecView,
  type Hold,
  type Landable,
  type LandRow,
  type SessionCard,
  type Strategy,
  type ToggleFacts,
  type Worker,
} from "@jkb/core";

import type { ReviewOverlay } from "../executions/review";
import { FINISHED_SHOWN, requestsShown } from "../executions/shown";
import { spanAgo, spanWords } from "./span";
import { holdsNow, runningAgents } from "./workspace";

// ---- the sub-tabs ----------------------------------------------------------------------------------

/** A session's fixed sub-tabs, in the order the row draws them; its request tabs follow them. */
export const SUB_TABS = ["terminal", "work", "history", "decisions", "agents", "settings"] as const;
export type FixedSubTab = (typeof SUB_TABS)[number];

/**
 * A request tab, as a sub-tab: `request:<id>` (the Sessions tab design, "A run request opened for
 * review is a sub-tab of its own"). One tab per request, whether it shows the review or the output.
 */
export type RequestKey = `request:${string}`;

/** A sub-tab: one of the fixed six, or one of the session's request tabs. */
export type SubTab = FixedSubTab | RequestKey;

/** What each fixed sub-tab is called. */
export const SUB_TAB_LABEL: Readonly<Record<FixedSubTab, string>> = {
  terminal: "Terminal",
  work: "Work",
  history: "History",
  decisions: "Decisions",
  agents: "Agents",
  settings: "Settings",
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

/** How much of a task's title a design tab's label keeps. */
export const DESIGN_TAB_TITLE = 24;

/**
 * What a sub-tab is called on the row: its label, a request tab's "exec-312 · review", or a design
 * tab's "<title, cut to 24> · design".
 */
export function subTabLabel(sub: SubTab, tabs: readonly RequestTab[] = []): string {
  const id = requestIdOf(sub);
  if (id === undefined) return SUB_TAB_LABEL[sub as FixedSubTab];
  const tab = tabs.find((t) => t.id === id);
  if (tab?.kind === "design") return `${cutTitle(tab.title ?? id, DESIGN_TAB_TITLE)} · design`;
  return `${id} · ${tab?.kind ?? "request"}`;
}

/** `title` held to `max` characters, ending "…" when cut. */
function cutTitle(title: string, max: number): string {
  const chars = [...title];
  return chars.length <= max ? title : `${chars.slice(0, max - 1).join("").trimEnd()}…`;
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

/** `session`'s sub-tabs, in the order the row draws them: the fixed six, then its request tabs. */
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
  ended: (id: string, tab: RequestTab, session: string) => boolean,
): PageView {
  let out = v;
  for (const [session, tabs] of v.reqs) {
    for (const t of tabs) {
      const shown = onScreen !== undefined && onScreen.session === session && onScreen.sub === requestKey(t.id);
      const over = ended(t.id, t, session);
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
  /**
   * A request's review or output to open in its tab (*Review & run*, *Output*), or a task's design to
   * decide on (*Read & decide*); its tab is shown.
   */
  readonly request?: ReviewOverlay;
}

/**
 * The view once a session is asked for — SessionsTab's session-request effect is exactly this, then
 * picking the session. A request it names opens in its tab (`withRequestTab`), which is shown; else
 * the sub-tab it names (a request tab no longer open shows the Terminal). The task it names, and
 * History's timeline set to the one it names: **none unless it names one**, so *Back* to a session's
 * History shows the session's own history.
 */
export function afterSessionAsk(v: PageView, req: SessionAsk): PageView {
  const opened = req.request === undefined ? v : withRequestTab(v, req.session, req.request);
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

/** A phase in plain words (`@jkb/core`'s words, the one source; re-exported where the Work tab reads it). */
export { PHASE_WORDS } from "@jkb/core";

/** The phases a task whose strategy cannot be read is drawn against: the default graph's. */
export const DEFAULT_PHASES: readonly string[] = ["design", "design_review", "implement", "review", "landable", "landed"];

/** A phase, or a status when there is no phase, in plain words; a word this app does not know, unchanged but spaced. */
export function phaseWords(phase: string | null, status: string | null): string {
  if (phase !== null) return phaseWord(phase);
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
 * design approval says whose it waits on: yours alone when `decisionOf` says it waits on you (the
 * rule the right slot and the rail read, so a row and the rail cannot disagree), else the roles its
 * `approves_design` toggle names besides you, from the toggles in effect. Any other phase is
 * `phaseWords`'.
 */
export function rowPhaseWords(hold: Pick<Hold, "phase" | "status" | "strategy"> & Partial<Pick<Hold, "grant" | "operator_only">>, building: boolean): string {
  if (hold.phase === "implement" && !building) return NOT_STARTED;
  if (hold.phase === "design_review" && hold.strategy !== null) {
    if (decisionOf(hold)?.key === "approve_design") return "awaiting your design approval";
    const roles = togglesInEffect(hold).find((t) => t.name === "approves_design")?.roles ?? [];
    const others = roles.filter((r) => r !== "operator");
    if (others.length > 0) return `awaiting design approval: ${others.join(" or ")} or you`;
  }
  return phaseWords(hold.phase, hold.status);
}

/**
 * The toggles in effect for a hold: where the session's strategy applies, the task's own widened by
 * it (jkb's per-task answer); else the task's own. Empty for a task whose strategy cannot be read.
 */
function togglesInEffect(hold: Pick<Hold, "strategy"> & Partial<Pick<Hold, "grant">>): readonly ToggleFacts[] {
  return hold.grant?.applies === true ? hold.grant.toggles : (hold.strategy?.toggles ?? []);
}

/**
 * Whether its design is yours alone to decide by jkb's own rule (`Current::operator_only`, carried
 * on the hold): it waits in design review and touches one of your decisions. No strategy or session
 * grant widens past it. A hold from an older daemon carries none.
 */
export function designOnlyYou(hold: Pick<Hold, "phase"> & Partial<Pick<Hold, "operator_only">>): boolean {
  return hold.phase === "design_review" && (hold.operator_only ?? []).length > 0;
}

/** The kinds a hold's "waiting on you" is explained by: jkb's `operator_only` while `designOnlyYou`, else none. */
export function onlyYouKinds(hold: Pick<Hold, "phase"> & Partial<Pick<Hold, "operator_only">>): readonly string[] {
  return designOnlyYou(hold) ? (hold.operator_only ?? []) : [];
}

/** A task at `implement` nobody is building: its design is approved, and it waits to be scheduled. */
export const NOT_STARTED = "design approved, waiting to be scheduled";

/** Which decision a step asks of the operator: its key (what the rail branches on) and its words. */
const DECISIONS: readonly { readonly phase: string; readonly key: DecisionKey; readonly what: string }[] = [
  { phase: "design_review", key: "approve_design", what: "approve its design" },
  { phase: "landable", key: "land", what: "land it" },
];

/**
 * The decision the task's current step waits on the operator for, or `undefined`: only when it needs
 * a decision no role but the operator's can make (its toggle names the operator alone) — approving its
 * design, or landing it. The same facts *Must ask you* reads. A task whose strategy cannot be read
 * waits on nobody here: that is never guessed.
 */
export function decisionOf(hold: Pick<Hold, "phase" | "strategy"> & Partial<Pick<Hold, "grant" | "operator_only">>): { readonly key: DecisionKey; readonly what: string } | undefined {
  if (hold.strategy === null || hold.phase === null) return undefined;
  const d = DECISIONS.find((x) => x.phase === hold.phase);
  if (d === undefined) return undefined;
  // A design that touches one of your decisions is yours whatever any toggle names: jkb's rule,
  // checked first, as `Current::authorize` checks it after the strategy's answer.
  if (designOnlyYou(hold)) return { key: d.key, what: d.what };
  // Where the session's strategy applies, the toggles in effect are the task's own widened by it
  // (jkb's per-task answer): a task the session may now approve or land waits on nobody else.
  return onlyYou(togglesInEffect(hold), d.key) ? { key: d.key, what: d.what } : undefined;
}

/** "waiting on you: <what>", or `undefined` (`decisionOf`'s words). */
export function waitingOnYou(hold: Pick<Hold, "phase" | "strategy"> & Partial<Pick<Hold, "grant" | "operator_only">>): string | undefined {
  return decisionOf(hold)?.what;
}

/**
 * Where a rail row waiting on you opens: a design to approve opens the design itself, in its own tab
 * (`design`); anything else (a landing) the task, in the Work sub-tab (`task`). Branched on the
 * decision's key, never its words.
 */
export function railOpens(row: Pick<TaskRow, "right">): "design" | "task" {
  return row.right.kind === "you" && row.right.key === "approve_design" ? "design" : "task";
}

/** Where a row's title can open: its design, in its own tab, or the task, in the Work sub-tab. */
export interface RowOpeners {
  readonly onDesign: (uid: string, title: string) => void;
  readonly onTask: (uid: string) => void;
}

/**
 * Open the row a title was clicked on, where `railOpens` says: every row outside the Work page that
 * opens a task (the rail's, the terminal area's open work) goes through this one call, so none has to
 * remember that a design waiting on you opens the design.
 */
export function openRow(row: Pick<TaskRow, "uid" | "title" | "right">, to: RowOpeners): void {
  if (railOpens(row) === "design") to.onDesign(row.uid, row.title);
  else to.onTask(row.uid);
}

/**
 * The repositories a session's strategy applies in, initially: the ones it applies in now, else the
 * session's own repository when jkb knows it, never all of them. Pure.
 */
export function initialScope(card: Pick<SessionCard, "grant" | "repo">, known: readonly string[]): string[] {
  const now = card.grant?.repos ?? [];
  if (now.length > 0) return [...now];
  return card.repo !== null && known.includes(card.repo) ? [card.repo] : [];
}

/**
 * Whether the session's strategy applies to `hold`, in a few plain words: `undefined` when the
 * session has none (or jkb sent no answer), "applies" when it does, else why not.
 */
export function grantWords(hold: Pick<Hold, "grant">): string | undefined {
  const g = hold.grant;
  if (g === null) return undefined;
  if (g.applies) return "this session's strategy applies";
  switch (g.why) {
    case "out_of_scope":
      return "outside this session's strategy's repositories";
    case "landing_out_of_scope":
      return "landed outside this session's strategy's repositories";
    case "hand_pinned":
      return "pinned by you, so it follows its own strategy";
    case "held_elsewhere":
      return "another session holds it";
    case "operator_decisions":
      return "needs you for an operator decision";
    case "unusable":
      return "this session's strategy needs a scope";
    default:
      return g.describe ?? "this session's strategy does not apply";
  }
}

/** An agent as a row names it. */
export function agentName(a: Pick<AgentFacts, "agent_id" | "agent_type" | "role">): string {
  if (a.agent_id === null) return "main agent";
  return a.agent_type ?? a.role ?? "subagent";
}

/** The session's main agent, whether it runs or has ended. */
const mainAgent = (agents: readonly AgentFacts[]): AgentFacts | undefined => agents.find((a) => a.agent_id === null);

/**
 * The agent working on `hold`. From its work state when `session.summary` sent one (Rust's one rule,
 * `jkb_core::work_state`): being worked on now names who, in a tool call first; claimed or waiting
 * names nobody, whatever is bound to it. From an older daemon, by bindings: a running subagent bound to
 * it (one in a tool call first), else one bound to its group's lead (`group_agents`: a swarm's
 * implementer binds to the lead alone and builds every task of the group), else the main agent when
 * the session claims it and has not ended. A finished agent works on nothing.
 */
export function agentOn(
  hold: Pick<Hold, "uid" | "claimed"> & Partial<Pick<Hold, "group_agents" | "work" | "phase" | "lag">>,
  agents: readonly AgentFacts[],
): Pick<AgentFacts, "agent_id" | "agent_type" | "role" | "live"> | undefined {
  const work = hold.work ?? null;
  if (work !== null) {
    if (work.state !== "active") return undefined;
    const who = pickActor(work.who.map((w) => workerAsAgent(w, agents)), stepOf(hold));
    return who === undefined ? undefined : { agent_id: who.agent_id, agent_type: who.agent_type, role: who.role, live: who.live };
  }
  // An older daemon, with no work state: by bindings, with the same preference.
  const running = runningAgents(agents);
  const group = new Set(hold.group_agents ?? []);
  for (const on of [running.filter((a) => a.task === hold.uid), running.filter((a) => a.agent_id !== null && group.has(a.agent_id))]) {
    const who = pickActor(on, stepOf(hold));
    if (who !== undefined) return who;
  }
  const main = mainAgent(agents);
  return hold.claimed && main !== undefined && (main.ended_ms ?? null) === null ? main : undefined;
}

/** The one actor a row names (`agentOn`): the work state's, by the phase-role rule. */
export const actorOf = agentOn;

/** The role whose work a step is: who a row names first when several are on a task. */
const STEP_ROLE: Readonly<Record<string, string>> = {
  design: "designer",
  implement: "implementer",
  review: "reviewer",
  systemic_review: "reviewer",
};

/** The step a row draws a hold at: the one its status implies when its record lags, else its phase. */
export function stepOf(hold: Partial<Pick<Hold, "phase" | "lag">>): string | null {
  return hold.lag?.implied ?? hold.phase ?? null;
}

/** An agent a row could name, with when it was last at work. */
type Candidate = Pick<AgentFacts, "agent_id" | "agent_type" | "role" | "live"> & Partial<Pick<AgentFacts, "last_active_ms">>;

/**
 * The actor among `on` a row names for `step`: the one whose role is the step's (designing: the
 * designer; building: the implementer; in review: the reviewer), else the one in a tool call, else
 * the one active most recently, else the first.
 */
export function pickActor<A extends Candidate>(on: readonly A[], step: string | null): A | undefined {
  const role = step === null ? undefined : STEP_ROLE[step];
  const matched = role === undefined ? [] : on.filter((a) => a.role === role);
  const pool = matched.length > 0 ? matched : on;
  return pool.find((a) => a.live) ?? newestFirst(pool)[0];
}

/** Agents, the most recently active first; one with no recorded activity last, ties as given. */
function newestFirst<A extends Partial<Pick<AgentFacts, "last_active_ms">>>(on: readonly A[]): readonly A[] {
  return on
    .map((a, i) => ({ a, i }))
    .sort((x, y) => (y.a.last_active_ms ?? -Infinity) - (x.a.last_active_ms ?? -Infinity) || x.i - y.i)
    .map((x) => x.a);
}

/** A worker the work state names, as an agent: its last activity from the session's own agents when it is one of them. */
function workerAsAgent(w: Worker, agents: readonly AgentFacts[]): Candidate & { readonly key: string } {
  const own = w.agent_id === null ? undefined : agents.find((a) => a.agent_id === w.agent_id);
  return {
    key: `${w.session}\u0000${w.agent_id ?? ""}`,
    agent_id: w.agent_id,
    agent_type: w.agent_type,
    role: w.role,
    live: w.in_tool_call,
    last_active_ms: own?.last_active_ms ?? w.since_ms,
  };
}

/**
 * The running implementer building `hold`: one bound to it, else one bound to its group's lead. Only
 * an implementer builds: a designer bound earlier, or a reviewer, is not building it, and neither is
 * the main agent (a coordinator's claim is not an implementer).
 */
export function builderOn(hold: Pick<Hold, "uid"> & Partial<Pick<Hold, "group_agents">>, agents: readonly AgentFacts[]): AgentFacts | undefined {
  const running = runningAgents(agents).filter((a) => a.role === "implementer");
  const group = new Set(hold.group_agents ?? []);
  return running.find((a) => a.task === hold.uid) ?? running.find((a) => a.agent_id !== null && group.has(a.agent_id));
}

/**
 * What a row says on its right: waiting on you, the agent on it, or, for a task the session claims
 * once the session has ended, that resuming the session picks it up.
 */
export type RowRight =
  | { readonly kind: "you"; readonly what: string; readonly key: DecisionKey }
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
  /** The open tasks it holds up: "holds up <task>". */
  readonly blocks: readonly { readonly uid: string; readonly title: string }[];
  /** Its status is past its workflow record: the bar and the phase words are drawn from the status. */
  readonly lag: { readonly status: string; readonly implied: string } | null;
  /** How long it has been where it is, from recorded times only; `null` when none is recorded. */
  readonly time: RowTime | null;
  readonly hold: Hold;
}

/**
 * A row's time line, from recorded times only, shown and never judged: how long it has waited on an
 * unsettled dependency, how long it has been in its current step, and its last activity when that is
 * later than the step's start. Spans are in ms to `now`.
 */
export interface RowTime {
  /** It waits on a dependency: the first, how many more, and for how long (from the later of its step's start and the edge's). */
  readonly waits: { readonly first: { readonly uid: string; readonly title: string }; readonly more: number; readonly for_ms: number | null } | null;
  /** Its current step in words, and how long it has been in it. */
  readonly step: { readonly words: string; readonly for_ms: number } | null;
  /** How long ago its last activity was, when that is a minute or more after its step's start (or no start is recorded). */
  readonly last_ago_ms: number | null;
  /** The exact times, for the hover. */
  readonly at: { readonly step: number | null; readonly touched: number | null; readonly claimed: number | null };
}

/** A step in the words a row's time line says it in: "in review", "being built". */
export function stepWords(step: string | null, notStarted: boolean): string {
  switch (step) {
    case "design":
      return "in design";
    case "design_review":
      return "awaiting design approval";
    case "implement":
      return notStarted ? "waiting to be built" : "being built";
    case null:
      return "in its current step";
    default:
      return phaseWord(step);
  }
}

export { spanAgo, spanWords } from "./span";

/** A row's time line at `now` (`RowTime`); `null` when nothing is recorded to say. */
export function rowTime(hold: Pick<Hold, "phase" | "touched_ms" | "claimed_at_ms" | "waits_on"> & Partial<Pick<Hold, "lag" | "phase_since_ms" | "waits_since_ms">>, now: number, notStarted: boolean): RowTime | null {
  const since = hold.phase_since_ms ?? null;
  const touched = hold.touched_ms ?? null;
  const [first, ...rest] = hold.waits_on;
  const edge = hold.waits_since_ms ?? null;
  const waitFrom = edge === null ? null : Math.max(edge, since ?? edge);
  const waits = first === undefined ? null : { first, more: rest.length, for_ms: waitFrom === null ? null : now - waitFrom };
  const step = since === null ? null : { words: stepWords(stepOf(hold), notStarted), for_ms: now - since };
  const last_ago_ms = touched !== null && (since === null || touched - since >= 60_000) ? now - touched : null;
  if (waits === null && step === null && last_ago_ms === null) return null;
  return { waits, step, last_ago_ms, at: { step: since, touched, claimed: hold.claimed_at_ms } };
}

/** A row's time line as words, in the order drawn: "waiting on X for 5 h · in review for 2 h · last activity 3 h ago". */
export function rowTimeWords(t: RowTime): string {
  const parts: string[] = [];
  if (t.waits !== null) {
    const more = t.waits.more > 0 ? ` +${t.waits.more}` : "";
    parts.push(`waiting on ${t.waits.first.title}${more}${t.waits.for_ms === null ? "" : ` for ${spanWords(t.waits.for_ms)}`}`);
  }
  if (t.step !== null) parts.push(`${t.step.words} for ${spanWords(t.step.for_ms)}`);
  if (t.last_ago_ms !== null) parts.push(`last activity ${spanAgo(t.last_ago_ms)}`);
  return parts.join(" · ");
}

/**
 * A hold as a row. Its right slot, in order: waiting on you; else the agent on it; else, for a task the
 * session claims whose main agent has ended, a resume of this session picks it up; else nothing.
 */
export function taskRow(hold: Hold, agents: readonly AgentFacts[], groupBuilding = false, now = Date.now()): TaskRow {
  const you = decisionOf(hold);
  const agent = you === undefined ? actorOf(hold, agents) : undefined;
  // A task of a group takes the group's state: the second task of a group built on the lead's branch
  // is being built when the lead is.
  const building = groupBuilding || builderOn(hold, agents) !== undefined;
  const ended = mainAgent(agents)?.ended_ms ?? null;
  const resume = you === undefined && agent === undefined && hold.claimed && ended !== null;
  // A record a step behind its status: the bar and the words are the status's, marked.
  const lag = hold.lag ?? null;
  const notStarted = lag === null && hold.phase === "implement" && !building;
  return {
    uid: hold.uid,
    title: hold.title,
    glyph: hold.claimed ? "●" : "○",
    claimed: hold.claimed,
    bar: phaseBar(hold.strategy?.phases, stepOf(hold)),
    phase: lag === null ? rowPhaseWords(hold, building) : phaseWord(lag.implied),
    rawPhase: hold.phase ?? hold.status ?? "none",
    notStarted,
    strategy: hold.strategy?.name ?? null,
    right:
      you !== undefined
        ? { kind: "you", what: you.what, key: you.key }
        : agent !== undefined
          ? { kind: "agent", name: agentName(agent), live: agent.live }
          : resume
            ? { kind: "resume" }
            : { kind: "none" },
    waitsOn: hold.waits_on,
    blocks: hold.blocks ?? [],
    lag,
    time: rowTime(hold, now, notStarted),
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

/** "holds up <task>", "holds up <task> +2", or `undefined`. */
export function blocksWords(r: Pick<TaskRow, "blocks">): string | undefined {
  const [first, ...rest] = r.blocks;
  if (first === undefined) return undefined;
  return rest.length === 0 ? `holds up ${first.title}` : `holds up ${first.title} +${rest.length}`;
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
  /**
   * Its own branch is already in trunk with built work on it (the repository's merge-commit or content
   * evidence): the pull request and commit that brought it in, and the open, built tasks that may be
   * recorded as landed. `null` when not, or not known.
   */
  readonly inTrunk?: { readonly pr: number | null; readonly commit: string | null; readonly trunk: string | null; readonly tasks: readonly string[] } | null;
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
 * A group's state, the current holders only: the agents its tasks' work states name as on them now
 * (`Hold.work`, Rust's), one entry per role in phase order (designer, implementer, reviewer), with ←
 * while one is in a tool call. Past holders are History's. With nobody on it, what its furthest task
 * waits for ("no reviewer on it", "no implementer on it"), else that it is claimed with nobody on it
 * and how long it has been idle. Then its review round when one is recorded. From an older daemon,
 * with no work state, the running agents bound to its tasks.
 */
export function groupState(holds: readonly Hold[], agents: readonly AgentFacts[], now = Date.now()): string {
  if (holds.length > 0 && holds.every(isLanded)) return "landed";
  const parts: string[] = [];
  const on = holdersOf(holds, agents);
  if (on.length > 0) {
    parts.push(...onWords(on));
  } else {
    const phases = new Set(holds.map((h) => stepOf(h)));
    if (phases.has("review") || phases.has("systemic_review")) parts.push("no reviewer on it");
    else if (phases.has("implement")) parts.push("no implementer on it");
    else {
      const claimed = holds.flatMap((h) => (h.work?.state === "claimed" ? [h.work] : []));
      if (claimed.length > 0) {
        const idle = claimed.reduce<number | null>((m, w) => (w.idle_since_ms !== null && (m === null || w.idle_since_ms > m) ? w.idle_since_ms : m), null);
        parts.push(idle === null ? "claimed, nobody on it now" : `claimed, nobody on it now, idle ${spanWords(now - idle)}`);
      }
    }
  }
  const rounds = Math.max(0, ...holds.map((h) => h.review_rounds));
  if (rounds > 0) parts.push(`review round ${rounds}`);
  return parts.join(" · ");
}

/**
 * Who is on a group now: each agent its tasks' work states name as active, once however many of its
 * tasks it is on, the most recently active first. When none of its tasks carries a work state (an
 * older daemon), the running agents bound to its tasks or to its lead: only running ones, since a
 * finished reviewer's binding stays.
 */
export function holdersOf(holds: readonly Hold[], agents: readonly AgentFacts[]): readonly Candidate[] {
  if (holds.some((h) => (h.work ?? null) !== null)) {
    const seen = new Map<string, Candidate>();
    for (const h of holds) {
      if (h.work?.state !== "active") continue;
      for (const w of h.work.who) {
        const a = workerAsAgent(w, agents);
        const was = seen.get(a.key);
        seen.set(a.key, was === undefined ? a : { ...was, live: was.live || a.live });
      }
    }
    return newestFirst([...seen.values()]);
  }
  const uids = new Set(holds.map((h) => h.uid));
  const leads = new Set(holds.flatMap((h) => h.group_agents ?? []));
  return newestFirst(runningAgents(agents).filter((a) => (a.task !== null && uids.has(a.task)) || (a.agent_id !== null && leads.has(a.agent_id))));
}

/** The order roles are named in on a group's line: the workflow's. */
const ROLE_ORDER = ["designer", "implementer", "reviewer"];

/**
 * The agents on a group, one entry per role (or name): "implementer working ←", "2 designers on it".
 * Two agents of one role are one entry with a count, never the same words twice; ← while any of
 * them is in a tool call. Roles in phase order (designer, implementer, reviewer), any other after
 * them in the order first met.
 */
export function onWords(on: readonly Pick<AgentFacts, "agent_id" | "agent_type" | "role" | "live">[]): readonly string[] {
  const by = new Map<string, { n: number; live: boolean }>();
  for (const a of on) {
    const word = a.role ?? agentName(a);
    const e = by.get(word) ?? { n: 0, live: false };
    e.n += 1;
    e.live ||= a.live;
    by.set(word, e);
  }
  const rank = (word: string): number => {
    const i = ROLE_ORDER.indexOf(word);
    return i < 0 ? ROLE_ORDER.length : i;
  };
  return [...by]
    .map(([word, e], i) => ({ word, e, i }))
    .sort((x, y) => rank(x.word) - rank(y.word) || x.i - y.i)
    .map(({ word, e }) => `${e.n === 1 ? word : `${e.n} ${word}s`} ${e.live ? "working ←" : "on it"}`);
}

/**
 * A branch name an operator can read: an adopted Claude Code checkout (`worktree-agent-<hex>`, the
 * shape `jkb task start` adopts) is "the agent's own checkout"; any other name is itself.
 */
export function branchLabel(branch: string): { readonly text: string; readonly adopted: boolean } {
  return /^worktree-agent-[0-9a-f]+$/.test(branch) ? { text: "the agent's own checkout", adopted: true } : { text: branch, adopted: false };
}

export { holdsNow };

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

/** A group as the tree and the staging frame place it: where its work lands, its newest pull request, the group. */
export interface PlacedGroup {
  readonly onto: string | null;
  readonly pr: number | null;
  readonly group: WorkGroup;
  /** Where its first task is among the session's holds: what "first held" orders by. */
  readonly at: number;
}

/**
 * The groups of the session's holds that are not earlier work (`isEarlier`), in the order their first
 * task was held: by `Hold.group`, the key Rust decides — a swarm's group by its lead, else the tasks
 * on one branch, else one task alone — each group's rows in row order. The one group builder the Work
 * tree and the staging frame both read.
 */
export function workGroups(card: Pick<SessionCard, "holds" | "agents">, now = Date.now()): readonly PlacedGroup[] {
  const groups = new Map<string, { at: number; holds: Hold[] }>();
  card.holds.forEach((h, at) => {
    if (isEarlier(h, card.agents)) return;
    // Rust's key; a hold built without one (an older daemon's is derived on decoding) by the same rule.
    const key = h.group || groupOf(h);
    const g = groups.get(key);
    if (g === undefined) groups.set(key, { at, holds: [h] });
    else g.holds.push(h);
  });
  return [...groups].map(([key, { at, holds }]) => {
    // A swarm's group is built as one, on one branch: one task being built is the group's state.
    const building = key.startsWith("lead:") || key.startsWith("branch:") ? holds.some((h) => builderOn(h, card.agents) !== undefined) : false;
    const group: WorkGroup = {
      key,
      lead: holds[0]?.lead ?? null,
      branch: holds.find((h) => h.branch !== null)?.branch ?? null,
      rows: orderRows(holds.map((h) => taskRow(h, card.agents, building, now))),
      landed: holds.every(isLanded),
      state: groupState(holds, card.agents, now),
    };
    const pr = holds.reduce<number | null>((m, h) => (h.pr !== null && (m === null || h.pr > m) ? h.pr : m), null);
    return { onto: holds.find((h) => h.onto !== null)?.onto ?? null, pr, group, at };
  });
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
  const landings = new Map<string | null, { pr: number | null; groups: WorkGroup[]; landed: WorkGroup[] }>();
  for (const { onto, pr, group } of workGroups(card)) {
    const l = landings.get(onto) ?? { pr: null, groups: [], landed: [] };
    if (pr !== null && (l.pr === null || pr > l.pr)) l.pr = pr;
    (group.landed ? l.landed : l.groups).push(group);
    landings.set(onto, l);
  }
  const out = [...landings].map(([onto, l]) => ({ onto, pr: l.pr, groups: l.groups, landed: l.landed, finished: finishedRowsOf(l.landed) }));
  // Open landings first (work that records none after them), then the ones with nothing left open,
  // which fold below: a landing whose work has all landed no longer heads the list.
  const open = out.filter((l) => l.groups.length > 0);
  const done = out.filter((l) => l.groups.length === 0);
  return [...open.filter((l) => l.onto !== null), ...open.filter((l) => l.onto === null), ...done];
}

/** How a landing's finished fold is drawn: not at all, closed, or open on a task a jump revealed. */
export type FoldShown = "none" | "closed" | "open";

/** A landing as the Work sub-tab draws it, under the saved "Show finished" choice (`finished.ts`). */
export interface ShownLanding {
  readonly landing: WorkLanding;
  readonly fold: FoldShown;
}

/**
 * The landings the Work sub-tab draws. Shown: every landing, each with its finished fold closed, as
 * `workTree` built them. Hidden: no landing whose every group has landed, and no finished fold —
 * except for `reveal`, a task a jump named: its landing is drawn with its fold open, so the jump
 * lands on a row, and the saved choice is left as it was.
 */
export function visibleTree(tree: readonly WorkLanding[], show: boolean, reveal?: string): readonly ShownLanding[] {
  if (show) return tree.map((landing) => ({ landing, fold: landing.finished.length > 0 ? "closed" : "none" }));
  const out: ShownLanding[] = [];
  for (const landing of tree) {
    const revealed = reveal !== undefined && landing.finished.some((r) => r.uid === reveal);
    if (landing.groups.length === 0 && !revealed) continue;
    out.push({ landing, fold: revealed ? "open" : "none" });
  }
  return out;
}

/**
 * Whether the Work sub-tab's reveal of the selected task is still on: it is for one session and one
 * selected task (`key`), and pressing "Show finished" drops it for that selection only.
 */
export interface RevealState {
  readonly key: string;
  readonly dropped: boolean;
}

/** The reveal state's key: the session shown and the task selected in it. */
export function revealKey(session: string | undefined, selected: string | undefined): string {
  return `${session ?? ""}\u0000${selected ?? ""}`;
}

/**
 * The reveal state for the selection now on screen: kept while it is the same session and task, and
 * started afresh (not dropped) when either changes, so a later jump to a task reveals it again.
 */
export function followSelection(state: RevealState, key: string): RevealState {
  return state.key === key ? state : { key, dropped: false };
}

/** A press of "Show finished": the current selection's reveal is dropped. */
export function dropReveal(state: RevealState): RevealState {
  return state.dropped ? state : { ...state, dropped: true };
}

/** The task to reveal: the selected one, unless a press dropped its reveal. */
export function revealOf(state: RevealState, selected: string | undefined): string | undefined {
  return state.dropped ? undefined : selected;
}

/** How many finished rows the tree's landed groups hold: the Work sub-tab's "Show finished (N)". */
export function finishedCount(tree: readonly WorkLanding[]): number {
  return tree.reduce((n, l) => n + l.finished.length, 0);
}

/** How many landings have nothing open left: every group landing on them has landed. */
export function landedBranches(tree: readonly WorkLanding[]): number {
  return tree.filter((l) => l.groups.length === 0).length;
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

/**
 * What the header says of where the session's work lands: the staging branch its open tasks were
 * started onto (with their repository), or how many different ones; nothing when none records one.
 * Its open tasks are those it holds or an agent of it is on, not an earlier run's and not finished.
 */
export function landsOnWords(card: Pick<SessionCard, "repo" | "holds">): { readonly repo: string | null; readonly branch: string } | { readonly branches: number } | undefined {
  const onto = new Set(
    card.holds
      .filter((h) => !h.earlier && (h.claimed || h.bound_agents.length > 0) && h.status !== "done" && h.status !== "cancelled" && h.onto !== null)
      .map((h) => h.onto as string),
  );
  if (onto.size === 0) return undefined;
  if (onto.size === 1) return { repo: card.repo, branch: [...onto][0] as string };
  return { branches: onto.size };
}

// ---- the staging frame -----------------------------------------------------------------------------

/**
 * A staging branch's state (the Work tab design, "A staging branch's state"), derived from what the
 * repository says (`jkb code branches`) and what the records say (its tasks' landings): `open` has
 * work not yet in trunk; `new` was cut at trunk with nothing landed on it yet, so it is where new work
 * goes; `closed` has its pull request closed unmerged, which needs a decision; `merged` is in trunk;
 * `gone` exists neither here nor on the remote; `retired` shares no history with trunk (it was cut on
 * a history trunk no longer has, so nothing on it can merge, and its counts mean nothing); `unknown`
 * could not be read.
 */
export type StagingState = "open" | "new" | "closed" | "merged" | "gone" | "retired" | "unknown";

/** Where a branch's work is in the landing order: the buckets, in the order the frame draws them. */
export const BUCKETS = ["landable", "review", "building", "waiting", "design"] as const;
export type Bucket = (typeof BUCKETS)[number];

/** What a bucket is called on the frame. */
export const BUCKET_WORDS: Readonly<Record<Bucket, string>> = {
  landable: "ready to land",
  review: "in review",
  building: "being built",
  waiting: "designed, waiting to be built",
  design: "still in design",
};

/** A staging branch as the Work tab's frame draws it. */
export interface StagingBranch {
  readonly name: string;
  readonly state: StagingState;
  /** Why it is unknown, or what the read said when a part of it could not be read. */
  readonly reason: string | null;
  /** Commits whose change is not in trunk yet; `null` when not known. */
  readonly ahead: number | null;
  /** Commits not pushed; `null` when not known or nothing local. */
  readonly unpushed: number | null;
  /** Its pull request: GitHub's newest for it, else the one a merge commit names. */
  readonly pr: { readonly number: number; readonly state: "open" | "merged" | "closed" | "unknown" } | null;
  /** Why its pull request could not be asked about; `null` when it was, or was not asked. */
  readonly prReason: string | null;
  /** Whether it is the branch this session's checkout is on. */
  readonly checkout: boolean;
  readonly pending: {
    /** Its landing queued or running for the land runner. */
    readonly landing: ExecView | null;
    /** This session's run requests waiting on you that name it: a push of it, a merge queue run onto it. */
    readonly requests: readonly ExecView[];
    /** It has commits not pushed, and no push of it is waiting. */
    readonly pushDue: boolean;
  };
  /** The groups slated to land on it, by bucket, each group whole in the bucket of its furthest task. */
  readonly slated: Readonly<Record<Bucket, readonly WorkGroup[]>>;
  /** The ready-to-land groups numbered in landing order, each with why it waits (`landingOrder`). */
  readonly landables: readonly Landable<WorkGroup>[];
  readonly finished: readonly FinishedRow[];
  readonly landed: number;
  readonly cancelled: number;
}

/** The offer for work with no land target (or one that merged or went away): where it should land. */
export interface LandTargetOffer {
  readonly onto: string;
  /** The other open staging branches, choosable instead. */
  readonly others: readonly string[];
}

/** Work whose land target merged or no longer exists, still open: what to land it on instead. */
export interface StrandedWork {
  readonly branch: StagingBranch;
  readonly groups: readonly WorkGroup[];
  readonly offer: LandTargetOffer | null;
}

/** The Work tab's frame: the open staging branches, the work with no target, and the history. */
export interface StagingFrame {
  /** The open, new, closed and unknown staging branches: the checkout's first, then by first held. */
  readonly open: readonly StagingBranch[];
  /** Open work whose target merged or no longer exists. */
  readonly stranded: readonly StrandedWork[];
  /** Work that records no land target: its groups, its finished rows, and where it should land. */
  readonly untargeted: { readonly groups: readonly WorkGroup[]; readonly finished: readonly FinishedRow[]; readonly offer: LandTargetOffer | null };
  /** The merged and gone branches, each one line with what landed on it. */
  readonly history: readonly StagingBranch[];
}

/** What the repository said, as the frame reads it: the facts per branch, or why they could not be read. */
export type BranchRead =
  | { readonly ok: true; readonly facts: readonly BranchFacts[]; readonly trunk?: string | null }
  | { readonly ok: false; readonly why: string };

/**
 * A branch's state, first match wins (the design's order): no facts, or facts that could not be read,
 * are `unknown` — never drawn as open or as merged; on neither side is `gone`; sharing no history with
 * trunk is `retired`, never current, whatever it holds; a merge commit, the
 * content probe or a merged pull request is `merged`; a tip on trunk's line is `merged` once a landing
 * onto it is recorded (`landedOnto`), else `new`; a closed pull request is `closed`; the rest is open.
 */
export function branchState(facts: BranchFacts | undefined, landedOnto: boolean): { readonly state: StagingState; readonly reason: string | null } {
  if (facts === undefined) return { state: "unknown", reason: "the repository has not answered for it yet" };
  if (facts.exists === "unknown") return { state: "unknown", reason: facts.merged.reason ?? "its refs could not be read" };
  if (facts.exists === "none") return { state: "gone", reason: null };
  if (facts.history === "unrelated") return { state: "retired", reason: null };
  const pr = facts.pr?.state ?? null;
  const ev = facts.merged.evidence;
  if (ev === "merge_commit" || ev === "content" || pr === "merged") return { state: "merged", reason: null };
  if (ev === "at_trunk") return { state: landedOnto ? "merged" : "new", reason: null };
  if (ev === "unknown") return { state: "unknown", reason: facts.merged.reason ?? "whether it is merged could not be read" };
  if (pr === "closed") return { state: "closed", reason: null };
  return { state: "open", reason: null };
}

/** A hold's bucket in the landing order; `undefined` for a finished one. */
function holdBucket(row: TaskRow): Bucket | undefined {
  const h = row.hold;
  if (finishedAs(h) !== undefined) return undefined;
  // A record behind its status sits where the status says, as its row is drawn.
  switch (stepOf(h)) {
    case "landable":
      return "landable";
    case "review":
    case "systemic_review":
      return "review";
    case "implement":
      // As the row says it: being built only while an implementer builds it (or its group).
      return row.notStarted ? "waiting" : "building";
    case "design":
    case "design_review":
      return "design";
    default:
      return h.claimed ? "building" : "waiting";
  }
}

/** A group's bucket: its furthest open task's, so a swarm's group sits whole in one. */
export function landingBucket(group: WorkGroup): Bucket | undefined {
  let best: Bucket | undefined;
  for (const r of group.rows) {
    const b = holdBucket(r);
    if (b !== undefined && (best === undefined || BUCKETS.indexOf(b) < BUCKETS.indexOf(best))) best = b;
  }
  return best;
}

/**
 * The branch a run request names, and how: a push of it, or a merge queue run onto it (its second
 * argument). `undefined` for anything else.
 */
export function requestBranch(v: Pick<ExecView, "argv">): { readonly kind: "push" | "queue"; readonly branch: string } | undefined {
  const parsed = parseArgv(v.argv);
  if (parsed?.family === "git.push") return { kind: "push", branch: parsed.branch };
  const [program, ...rest] = v.argv;
  if (program === undefined || !/(?:^|\/)merge-queue\.sh$/.test(program)) return undefined;
  const positional: string[] = [];
  for (let i = 0; i < rest.length; i++) {
    const a = rest[i] as string;
    if (a === "--gate") i++;
    else if (a.startsWith("--gate=")) continue;
    else if (a.startsWith("-")) return undefined;
    else positional.push(a);
  }
  const onto = positional[1];
  return onto === undefined ? undefined : { kind: "queue", branch: onto };
}

/**
 * The session's staging branches, the ones the repository is asked about: the land targets its
 * holds record (not earlier work's), in the order first held, then its checkout's branch when that is
 * no default branch, no session branch (`task/…`) and no task's work branch.
 */
export function frameBranches(card: Pick<SessionCard, "holds" | "agents" | "branch">): readonly string[] {
  const names: string[] = [];
  for (const p of [...workGroups(card)].sort((a, b) => a.at - b.at)) if (p.onto !== null && !names.includes(p.onto)) names.push(p.onto);
  const checkout = card.branch;
  const workBranches = new Set(card.holds.map((h) => h.branch).filter((b): b is string => b !== null));
  const staging = checkout !== null && !isDefaultTrunk(checkout) && !checkout.toLowerCase().startsWith("task/") && !workBranches.has(checkout);
  if (staging && !names.includes(checkout)) names.push(checkout);
  return names;
}

/** The most branches one read may name: main's `MAX_BRANCHES`, `jkb code branches`' own bound. */
export const READ_BRANCHES_MAX = 64;

/**
 * The branches the repository is asked about: the staging branches (`frameBranches`), then each open
 * group's own branch, whose merged state says when its work is already in trunk — as many of those as
 * fit under `READ_BRANCHES_MAX`, since a read naming more is refused whole and the staging branches'
 * states with it. A group whose branch is left out is not said to be in trunk.
 */
export function readBranches(card: Pick<SessionCard, "holds" | "agents" | "branch">): readonly string[] {
  const names = [...frameBranches(card)];
  for (const p of workGroups(card)) {
    if (names.length >= READ_BRANCHES_MAX) break;
    const b = p.group.branch;
    if (b !== null && !p.group.landed && !names.includes(b)) names.push(b);
  }
  return names;
}

/** The repository's landing rows, pending or running, as the landing order reads them; `repo` keeps those of one repository. */
export function landRowsOf(requests: readonly ExecView[], repo: string | null): readonly LandRow[] {
  return requests.flatMap((v): LandRow[] => {
    if (!isLanding(v) || v.land === undefined || (v.state !== "pending" && v.state !== "running")) return [];
    if (repo !== null && v.land.repo !== repo) return [];
    return [{ branch: v.land.branch, onto: v.land.onto, state: v.state, since_ms: v.state === "running" ? (v.started_at ?? v.created_at) : v.created_at }];
  });
}

/** Steps a task reaches once it is built: from these on, its branch carries work of its own. */
const BUILT_STEPS: ReadonlySet<string> = new Set(["review", "systemic_review", "landable"]);

/** Whether an open task is built: it was reviewed, or its step is past building. */
function isBuilt(h: Hold): boolean {
  return (h.review_rounds ?? 0) > 0 || BUILT_STEPS.has(stepOf(h) ?? "");
}

/**
 * Whether a group's own branch is in trunk with built work on it, the proof, and the tasks it may be
 * recorded for: SB's `merge_commit` or `content` evidence, and the group's open tasks that are each
 * built themselves (reviewed, or in review or ready to land). A branch cut from a staging branch that
 * has since merged carries that evidence too, before anything is built on it, and a group's settled
 * tasks (one done by hand, or landed) say nothing of its other members: so "built" is judged task by
 * task, only those tasks are offered, and with none there is no proof. `pr` is the pull request the
 * merge names, or the one the forge says merged. Pure.
 */
export function inTrunkProof(
  facts: BranchFacts,
  holds: readonly Hold[],
): { readonly pr: number | null; readonly commit: string | null; readonly tasks: readonly string[] } | null {
  const ev = facts.merged.evidence;
  if (ev !== "merge_commit" && ev !== "content") return null;
  const tasks = holds.filter((h) => finishedAs(h) === undefined && isBuilt(h)).map((h) => h.uid);
  if (tasks.length === 0) return null;
  const forgePr = facts.pr?.state === "merged" ? (facts.pr.number ?? null) : null;
  return { pr: facts.merged.pr ?? forgePr, commit: facts.merged.commit, tasks };
}

/**
 * The Work tab's frame (the Work tab design, "The frame, top to bottom"): the session's staging
 * branches — the land targets its holds record, and its checkout's branch when that is no trunk and
 * no task's work branch — each with its state as the repository tells it (`read`), what is slated to
 * land on it in landing order, what is pending on it (`requests`, the session's run requests and
 * landings), and its finished work; then the open work with no target, and that whose target merged
 * or went away, each with the offer; then the history of merged and gone branches. Pure.
 */
export function stagingFrame(
  card: Pick<SessionCard, "holds" | "agents" | "branch"> & Partial<Pick<SessionCard, "repo">>,
  read: BranchRead | undefined,
  requests: readonly ExecView[],
  landings: readonly ExecView[] = requests,
  now = Date.now(),
): StagingFrame {
  const factsOf = (name: string): BranchFacts | undefined => (read?.ok === true ? read.facts.find((f) => f.name === name) : undefined);
  // A group's own branch already in trunk while its tasks are open: the repository's proof.
  const trunk = read?.ok === true ? (read.trunk ?? null) : null;
  const placed = workGroups(card, now).map((p): PlacedGroup => {
    const b = p.group.branch;
    const facts = b === null || p.group.landed ? undefined : factsOf(b);
    const holds = card.holds.filter((h) => p.group.rows.some((r) => r.uid === h.uid));
    const proof = facts === undefined ? null : inTrunkProof(facts, holds);
    const inTrunk = proof === null ? null : { ...proof, pr: proof.pr ?? p.pr, trunk };
    return { ...p, group: { ...p.group, inTrunk } };
  });
  const names = frameBranches(card);
  const checkout = card.branch;
  const rows = landRowsOf(landings, card.repo ?? null);
  const landedOnto = (name: string): boolean => card.holds.some((h) => h.onto === name && finishedAs(h) === "landed");
  const branches = names.map((name): StagingBranch => {
    const facts = factsOf(name);
    const { state, reason } = branchState(facts, landedOnto(name));
    const mine = placed.filter((p) => p.onto === name);
    const slated: Record<Bucket, WorkGroup[]> = { landable: [], review: [], building: [], waiting: [], design: [] };
    for (const p of mine) {
      const b = p.group.landed ? undefined : landingBucket(p.group);
      if (b !== undefined) slated[b].push(p.group);
    }
    const finished = finishedRowsOf(mine.filter((p) => p.group.landed).map((p) => p.group));
    const landing = requests.find((v) => isLanding(v) && v.land?.onto === name && (v.state === "pending" || v.state === "running")) ?? null;
    const waiting = requests.filter((v) => waitsOnOperator(v) && requestBranch(v)?.branch === name);
    const unpushed = facts?.unpushed ?? null;
    const ghPr = facts?.pr ?? null;
    const pr =
      ghPr !== null && ghPr.number !== null
        ? { number: ghPr.number, state: ghPr.state }
        : facts?.merged.pr !== null && facts?.merged.pr !== undefined
          ? { number: facts.merged.pr, state: "merged" as const }
          : null;
    // With nothing from the repository or GitHub, the newest pull request its tasks recorded.
    const held = mine.reduce<number | null>((m, p) => (p.pr !== null && (m === null || p.pr > m) ? p.pr : m), null);
    const recordedPr = pr ?? (held === null ? null : { number: held, state: "unknown" as const });
    return {
      name,
      state: read !== undefined && !read.ok ? "unknown" : state,
      reason: read !== undefined && !read.ok ? read.why : reason,
      // A retired branch's count is meaningless: never shown.
      ahead: state === "retired" ? null : (facts?.ahead ?? null),
      unpushed,
      pr: recordedPr,
      // A read that failed, or has not answered, is never drawn as "no pull request": it says why.
      prReason:
        ghPr !== null && ghPr.number === null
          ? ghPr.reason
          : read !== undefined && !read.ok
            ? read.why
            : facts === undefined
              ? (reason ?? "the repository has not answered for it yet")
              : null,
      checkout: name === checkout,
      pending: {
        landing,
        requests: waiting,
        pushDue: unpushed !== null && unpushed > 0 && !waiting.some((v) => requestBranch(v)?.kind === "push"),
      },
      slated,
      landables: landingOrder(slated.landable, (g) => ({ key: g.key, branch: g.branch, holds: g.rows.map((r) => r.hold) }), {
        landRows: rows,
        waitsOnYou: (h) => waitingOnYou(h) !== undefined,
      }),
      finished,
      landed: finished.filter((r) => r.end === "landed").length,
      cancelled: finished.filter((r) => r.end === "cancelled").length,
    };
  });
  const current = (b: StagingBranch): boolean => b.state === "open" || b.state === "new" || b.state === "closed" || b.state === "unknown";
  const open = branches.filter(current).sort((a, b) => Number(b.checkout) - Number(a.checkout));
  const history = branches.filter((b) => !current(b));
  const offer = landTargetOffer(open, checkout, names);
  const offerFor = (target: string | null): LandTargetOffer | null => {
    if (offer === null) return null;
    if (offer.onto !== target) return { onto: offer.onto, others: offer.others.filter((o) => o !== target) };
    const [next, ...rest] = offer.others;
    return next === undefined ? null : { onto: next, others: rest };
  };
  const stranded = history
    .map((branch) => ({
      branch,
      groups: placed.filter((p) => p.onto === branch.name && !p.group.landed).map((p) => p.group),
    }))
    .filter((s) => s.groups.length > 0)
    .map((s) => ({ ...s, offer: offerFor(s.branch.name) }));
  const untargetedGroups = placed.filter((p) => p.onto === null);
  return {
    open,
    stranded,
    untargeted: {
      groups: untargetedGroups.filter((p) => !p.group.landed).map((p) => p.group),
      finished: finishedRowsOf(untargetedGroups.filter((p) => p.group.landed).map((p) => p.group)),
      // An offer only where there is open work to take it.
      offer: untargetedGroups.some((p) => !p.group.landed) ? offerFor(null) : null,
    },
    history,
  };
}

/**
 * The current branches the Work sub-tab draws under the saved "Show finished" choice. On: every one.
 * Off: not one whose work has all finished and that asks nothing more — nothing slated, nothing
 * pending, not the checkout's, not open with commits trunk lacks (its pull request is the next step),
 * not closed (a decision), not unknown (drawn with its reason, never folded), and not a branch the
 * frame offers as a land target (an offer names a branch on screen) — unless a jump named one of its
 * finished tasks (`reveal`). Such a branch is finished work, and the choice hides finished work.
 */
export function visibleBranches(frame: Pick<StagingFrame, "open" | "stranded" | "untargeted">, show: boolean, reveal?: string): readonly StagingBranch[] {
  if (show) return frame.open;
  const offered = new Set(
    [frame.untargeted.offer, ...frame.stranded.map((s) => s.offer)].flatMap((o) => (o === null ? [] : [o.onto, ...o.others])),
  );
  return frame.open.filter((b) => {
    const slated = BUCKETS.some((k) => b.slated[k].length > 0);
    const pending = b.pending.landing !== null || b.pending.requests.length > 0 || b.pending.pushDue;
    const live =
      slated || pending || b.checkout || b.state === "closed" || b.state === "unknown" || (b.state === "open" && (b.ahead ?? 1) > 0) || offered.has(b.name);
    return live || (reveal !== undefined && b.finished.some((r) => r.uid === reveal));
  });
}

/**
 * The tasks taking the offer records a land target for: the groups' unfinished tasks alone. A landed
 * or cancelled member of a group (a swarm's group whose lead landed, say) takes none — the op refuses
 * a finished task — so it is never sent, and never counted on the button.
 */
export function offerTasks(groups: readonly WorkGroup[]): readonly string[] {
  return groups.flatMap((g) => g.rows.filter((r) => finishedAs(r.hold) === undefined).map((r) => r.uid));
}

/**
 * The obvious land target (the design's "The offer"): the checkout's branch when it is open or new
 * (it is no trunk: the frame never holds one); else the one open or new staging branch the session's
 * holds name; with several, the one first targeted most recently — the newest the records can tell,
 * since the repository's answer carries no cut time — with the others choosable; with none, nothing.
 */
export function landTargetOffer(open: readonly StagingBranch[], checkout: string | null, order: readonly string[]): LandTargetOffer | null {
  const usable = open.filter((b) => b.state === "open" || b.state === "new");
  const mine = usable.find((b) => b.name === checkout);
  const rest = usable
    .filter((b) => b !== mine)
    .sort((a, b) => order.indexOf(b.name) - order.indexOf(a.name))
    .map((b) => b.name);
  if (mine !== undefined) return { onto: mine.name, others: rest };
  const [first, ...others] = rest;
  return first === undefined ? null : { onto: first, others };
}

/** A staging branch's state in a few plain words, for its heading; `trunk` is the default branch's name. */
export function stagingStateWords(b: Pick<StagingBranch, "state" | "ahead" | "unpushed">, trunk = "main"): string {
  switch (b.state) {
    case "open": {
      const ahead = b.ahead === null ? `how far ahead of ${trunk} is not known` : b.ahead === 1 ? `1 commit not in ${trunk} yet` : `${b.ahead} commits not in ${trunk} yet`;
      return b.unpushed !== null && b.unpushed > 0 ? `${ahead}, ${b.unpushed} not pushed` : ahead;
    }
    case "new":
      return "new: nothing landed on it yet";
    case "closed":
      return "its pull request was closed without merging";
    case "merged":
      return `merged into ${trunk}`;
    case "gone":
      return "no longer exists";
    case "retired":
      return `retired: it shares no history with ${trunk}, so nothing on it can merge`;
    case "unknown":
      return "state not known";
  }
}

/** A history line's tail: what landed on it, and what was cancelled. */
export function historyWords(b: Pick<StagingBranch, "landed" | "cancelled">): string {
  const parts = [`${b.landed} landed`];
  if (b.cancelled > 0) parts.push(`${b.cancelled} cancelled`);
  return parts.join(", ");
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
  /** Its tasks waiting on the operator for anything but a design (its landings), in row order. */
  readonly tasks: readonly TaskRow[];
  /** Its tasks whose design waits on the operator (`railOpens` says `design`), in row order: the switch's Read & decide lists them. */
  readonly designs: readonly TaskRow[];
  /** Its failed runs the operator has not opened, newest first. */
  readonly failures: readonly ExecView[];
  /**
   * How many things need the operator: the header's "N need you". Running and recent rows, and
   * pending landings (the land runner takes them), are not counted.
   */
  readonly count: number;
  /** Its pending landings, oldest first: waiting on the land runner, not on the operator. */
  readonly landings: readonly ExecView[];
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
  const waiting = input.card === undefined ? [] : orderRows(input.card.holds.map((h) => taskRow(h, input.card?.agents ?? []))).filter((r) => r.right.kind === "you");
  const designs = waiting.filter((r) => railOpens(r) === "design");
  const tasks = waiting.filter((r) => railOpens(r) !== "design");
  return {
    requests,
    tasks,
    designs,
    failures,
    count: requests.length + tasks.length + designs.length + failures.length,
    landings: shown.landings,
    running: shown.running,
    recent: shown.recent,
    more: shown.more,
  };
}

// ---- the rail's switch ---------------------------------------------------------------------------

/** The rail's two positions: *Run requests* and *Read & decide*. */
export type RailPosition = "requests" | "decide";

/** What the switch draws: the position shown and each position's count. */
export interface RailSwitch {
  readonly shown: RailPosition;
  /** This session's pending requests, its other tasks waiting on you, its unseen failures, and the requests waiting in other sessions. */
  readonly requestsCount: number;
  /** Every design waiting on you, in any session or none: this session's and `workflow.waiting`'s, each once. */
  readonly decideCount: number;
}

/**
 * The rail's switch (the Sessions tab design's needs-you rail): the position `picked` when one is,
 * else Run requests when anything is there (a session blocked on a run request cannot move), else
 * Read & decide when a design waits, else Run requests. Each count is its position's list, so what
 * waits in the hidden one can still be seen. Pure.
 */
export function railSwitch(input: {
  readonly rail: Pick<Rail, "requests" | "tasks" | "designs" | "failures">;
  readonly waiting: readonly { readonly task: { readonly uid: string } }[];
  readonly elsewhere: readonly unknown[];
  readonly picked: RailPosition | undefined;
}): RailSwitch {
  const uids = new Set<string>([...input.rail.designs.map((d) => d.uid), ...input.waiting.map((d) => d.task.uid)]);
  const decideCount = uids.size;
  const requestsCount = input.rail.requests.length + input.rail.tasks.length + input.rail.failures.length + input.elsewhere.length;
  const shown: RailPosition = input.picked ?? (requestsCount > 0 ? "requests" : decideCount > 0 ? "decide" : "requests");
  return { shown, requestsCount, decideCount };
}

/**
 * The rail's position, per window: what each session visited in it shows. A session not visited yet
 * has none, so `railSwitch` opens it where something waits; `railOpened` then keeps that, so the
 * switch never flips by itself while it is looked at; `railPickedIn` moves every visited session to
 * the position the operator picked, the one last picked being the one shown wherever they go. Pure.
 */
export type RailPositions = ReadonlyMap<string, RailPosition>;

/** The position `session` is given (`railSwitch`'s `picked`): `undefined` when not visited in this window. */
export function railPicked(positions: RailPositions, session: string): RailPosition | undefined {
  return positions.get(session);
}

/** `session` opened on `p`: kept, unless it already has a position. */
export function railOpened(positions: RailPositions, session: string, p: RailPosition): RailPositions {
  return positions.has(session) ? positions : new Map(positions).set(session, p);
}

/** The operator picked `p` on `session`: every session visited in this window now shows it. */
export function railPickedIn(positions: RailPositions, session: string, p: RailPosition): RailPositions {
  const out = new Map<string, RailPosition>();
  for (const s of positions.keys()) out.set(s, p);
  return out.set(session, p);
}

/** A hold's operator-only kinds; none from a card an older daemon sent. */
function onlyYouKindsOf(hold: Partial<Pick<Hold, "operator_only">>): readonly string[] {
  return hold.operator_only ?? [];
}

/** One row of Read & decide: a design waiting on you, as the Decisions page lists it. */
export interface DecideRow {
  readonly task: { readonly uid: string; readonly title: string };
  readonly repo: string | null;
  /** When it was submitted, `null` when only this session's card names it. */
  readonly submitted_at: string | null;
  /** The session its designer spoke for; `null` when none. */
  readonly session: string | null;
  /** Why only you may decide it; empty when its strategy names only you. */
  readonly operator_only: readonly string[];
  /** This session holds it, or its designer spoke for this session: it sorts first. */
  readonly here: boolean;
}

/**
 * Read & decide's rows: this session's designs waiting on you (`rail.designs`) and every one in any
 * session (`workflow.waiting`), each once by task uid, this session's first, then newest submission
 * first. A held design `workflow.waiting` also names takes its facts from there. Pure.
 */
export function decideRows(
  designs: readonly Pick<TaskRow, "uid" | "title" | "hold">[],
  waiting: readonly {
    readonly task: { readonly uid: string; readonly title: string };
    readonly repo: string | null;
    readonly submitted_at: string;
    readonly session: string | null;
    readonly operator_only: readonly string[];
  }[],
  session: string,
): readonly DecideRow[] {
  const held = new Set(designs.map((d) => d.uid));
  const out = new Map<string, DecideRow>();
  for (const w of waiting) {
    if (out.has(w.task.uid)) continue;
    out.set(w.task.uid, {
      task: { uid: w.task.uid, title: w.task.title },
      repo: w.repo,
      submitted_at: w.submitted_at,
      session: w.session,
      operator_only: w.operator_only,
      here: held.has(w.task.uid) || w.session === session,
    });
  }
  for (const d of designs) {
    if (out.has(d.uid)) continue;
    out.set(d.uid, { task: { uid: d.uid, title: d.title }, repo: null, submitted_at: null, session, operator_only: onlyYouKindsOf(d.hold), here: true });
  }
  const at = (r: DecideRow): number => (r.submitted_at === null ? -Infinity : Date.parse(r.submitted_at));
  return [...out.values()].sort((a, b) => Number(b.here) - Number(a.here) || at(b) - at(a));
}

/** A sub-tab's count, or a dot, on the sub-tab row: what is new or waiting there. */
export type Badge = { readonly kind: "count"; readonly n: number; readonly alert: boolean } | { readonly kind: "dot" };

/** What the sub-tab row's badges read beyond the rail: the Decisions count and the Settings dot. */
export interface PageBadges {
  /** How many designs this session approved without you that you have not seen (`approvalsSeen`). */
  readonly approvedUnseen?: number;
  /** Whether the Settings page holds a draft with changes. */
  readonly settingsDirty?: boolean;
}

/**
 * The badges, only where something is new or waiting: Terminal counts what the rail holds; Work, its
 * tasks waiting on the operator; History, a dot for an unseen failure; Decisions, the designs approved
 * without you that you have not seen; Settings, a dot while its draft has unsaved changes; Agents,
 * nothing.
 */
export function subTabBadges(rail: Pick<Rail, "count" | "tasks" | "designs" | "failures">, pages: PageBadges = {}): Partial<Record<SubTab, Badge>> {
  const out: Partial<Record<SubTab, Badge>> = {};
  if (rail.count > 0) out.terminal = { kind: "count", n: rail.count, alert: true };
  const work = rail.tasks.length + rail.designs.length;
  if (work > 0) out.work = { kind: "count", n: work, alert: true };
  if (rail.failures.length > 0) out.history = { kind: "dot" };
  if ((pages.approvedUnseen ?? 0) > 0) out.decisions = { kind: "count", n: pages.approvedUnseen ?? 0, alert: true };
  if (pages.settingsDirty === true) out.settings = { kind: "dot" };
  return out;
}

// ---- Decisions -----------------------------------------------------------------------------------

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
export function rulesLine(b: RulesBlock, session: string, newest?: string): string {
  return `${strategyVersionWords(b.strategy.name, newest)} · ${b.tasks.length === 1 ? "1 task" : `${b.tasks.length} tasks`} · ${fromWords(b.strategy, session)}`;
}

/**
 * A strategy identity by its label ("agent-designs-agent-lands · v1"), saying so when it is an older
 * version than `newest`, the listing's identity for the same name: never the raw `name@1`.
 */
export function strategyVersionWords(identity: string, newest?: string): string {
  const mine = strategyParts(identity);
  const latest = newest === undefined ? undefined : strategyParts(newest);
  const older = latest !== undefined && latest.name === mine.name && mine.version !== null && latest.version !== null && mine.version < latest.version;
  return `${strategyLabel(identity)}${older ? ", an older version" : ""}`;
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
  return `${whoWords(t.roles)} in ${phases.map(phaseWord).join(", ")}`;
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

/** Who holds a toggle, in words, the operator read as "you" (`@jkb/core`'s words, re-exported where it was). */
export { whoWords } from "@jkb/core";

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
