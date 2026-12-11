//! A session's history as one journal, drawn three ways (the Sessions tab design, "A session's
//! history is one journal, drawn three ways"): the events `timeline.session` returns, made into rows
//! with a sentence each, then laid out newest first with day breaks and quiet gaps (**Journal**), one
//! block per task (**By task**), or one lane per task over a time axis (**Lanes**).
//
// Every rule here is pure and decided once, so the three views cannot disagree:
//   * a workflow move and the status move it caused are one row;
//   * a run of session start, end and claim rows folds into one muted line;
//   * a refused move and a run that failed are problems, drawn in `--alert`;
//   * a gap of 30 minutes or more between two events is a quiet row (the stall rule's 30 minutes);
//   * nothing is lost by the wording: a row keeps the raw events it stands for.
//
// The events, their sources and every join are Rust's (`crates/jkb-core/src/timeline.rs`); this only
// words and arranges them. An event from a source this app does not know is kept, worded by its
// source and event names.

import type { SessionTask, TimelineEvent, TimelineProcesses } from "./timeline.js";
import { spanText } from "./timeline.js";

/** A gap this long or longer between two events is shown as quiet: `timeline::STALLED_AFTER_MS`. */
export const QUIET_AFTER_MS = 30 * 60 * 1000;

/**
 * How far apart a workflow move and a status move of the same task may be written and still be one
 * action. A phase move and the status move it causes are written by one call, milliseconds apart.
 */
export const MERGE_WITHIN_MS = 2000;

/** A row's kind, which its filter chip toggles. */
export type JournalKind = "moves" | "reviews" | "runs" | "prompts";

/** The filter chips, in order: each kind, and *Problems* (refused moves and failed runs). */
export type JournalChip = JournalKind | "problems";
export const JOURNAL_CHIPS: readonly JournalChip[] = ["moves", "reviews", "runs", "prompts", "problems"];
export const CHIP_LABEL: Readonly<Record<JournalChip, string>> = {
  moves: "Moves",
  reviews: "Reviews",
  runs: "Runs",
  prompts: "Prompts",
  problems: "Problems",
};

/** Which chips are on. A problem row is shown by *Problems*, whatever its kind; any other by its kind. */
export type JournalFilter = Readonly<Record<JournalChip, boolean>>;
export const ALL_CHIPS: JournalFilter = { moves: true, reviews: true, runs: true, prompts: true, problems: true };

/** A piece of a sentence: plain, emphasized (a title or a quote), or code (a command). */
export interface Part {
  readonly text: string;
  readonly style?: "em" | "code";
}

/** What a row opens. */
export type RowLink =
  | { readonly kind: "task"; readonly uid: string }
  | { readonly kind: "run"; readonly id: string }
  | { readonly kind: "review"; readonly task: string }
  | { readonly kind: "prompt"; readonly design: string };

/** One row of the journal: a sentence, and the raw events it stands for. */
export interface JournalRow {
  readonly key: string;
  /** The newest of its events. */
  readonly at_ms: number;
  readonly kind: JournalKind;
  /** A refused move, or a run that failed, was refused or did not exit 0. */
  readonly alert: boolean;
  /** A folded run of session starts, ends and claims. */
  readonly muted: boolean;
  /** The task it is about; `null` for the session's own rows (or a fold over several tasks). */
  readonly task: string | null;
  readonly parts: readonly Part[];
  /** Its events, newest first. */
  readonly events: readonly TimelineEvent[];
  readonly link: RowLink | null;
}

// ---- words ------------------------------------------------------------------------------------

/** `design_review` → `design review`. */
export function humanize(name: string): string {
  return name.replaceAll("_", " ");
}

const capital = (s: string): string => (s === "" ? s : s[0]!.toUpperCase() + s.slice(1));

/** The words for a workflow event; `undefined` for one this app does not know. */
const WORKFLOW_WORDS: Readonly<Record<string, string>> = {
  submit_design: "Design submitted for review",
  approve_design: "Design approved",
  reject_design: "Design sent back",
  submit_work: "Work submitted for review",
  submit_systemic: "Systemic fix found, back to implementation",
  systemic_redesign: "Systemic review sent it back to design",
  rework: "Sent back for more work",
  cancel: "Cancelled",
  reopen: "Reopened",
  review_passed: "Review passed",
  review_failed: "Review found must-fixes",
  review_repeated: "Review found the same areas again",
  observed_landed: "Landed",
  observed_cancelled: "Seen cancelled",
};

/** The words for a status event (the task lifecycle). */
const STATUS_WORDS: Readonly<Record<string, string>> = {
  start: "Started",
  submit_for_review: "Submitted for review",
  request_changes: "Changes requested",
  land: "Landed",
  abandon: "Put back on the shelf",
  cancel: "Cancelled",
  reopen: "Reopened",
  observed_owner_gone: "Claim released: its holder is gone",
  observed_landed: "Seen landed",
};

/** An argv as one line, each argument quoted when a shell would split it. */
export function argvLine(argv: readonly string[]): string {
  return argv.map((a) => (a === "" || /[\s"'\\$`]/.test(a) ? JSON.stringify(a) : a)).join(" ");
}

/** Who acted, as a sentence names them: the operator is **you**; an agent by its role. */
function byWho(e: TimelineEvent): string | undefined {
  if (e.actor === "operator") return "you";
  return e.role ?? undefined;
}

function moveWords(w: TimelineEvent): string {
  if (w.detail !== null && w.detail.startsWith("strategy ")) return `Strategy pinned: ${w.reason ?? ""}`.trimEnd();
  if (w.event === "override") return `Moved to ${humanize(w.to ?? "?")}`;
  return WORKFLOW_WORDS[w.event] ?? `${capital(humanize(w.from ?? "start"))} → ${humanize(w.to ?? "?")}`;
}

function statusWords(s: TimelineEvent): string {
  if (s.event === "override") return `Status set to ${humanize(s.to ?? "?")}`;
  if (s.event === "set_from_file") return `Status set to ${humanize(s.to ?? "?")} from its file`;
  const words = STATUS_WORDS[s.event];
  if (words !== undefined) return words;
  return s.from !== null && s.to !== null && s.from !== s.to
    ? `${capital(humanize(s.event))}: ${humanize(s.from)} → ${humanize(s.to)}`
    : capital(humanize(s.event));
}

/** The round number a findings namespace ends in (`…/r3`), if it does. */
export function roundOf(ns: string): number | undefined {
  const m = /(?:^|\/)r(\d+)$/.exec(ns);
  return m === null ? undefined : Number(m[1]);
}

function reviewWords(e: TimelineEvent): string {
  if (e.event === "waived") return "Review waived";
  if (e.event === "gate_on_host") return "Land gate run on the host";
  if (e.event !== "recorded") return `Review ${humanize(e.event)}`;
  // `<ns>: <n> must-fix`, as `timeline::review_rows` writes it.
  const m = e.detail === null ? null : /^(.*): (\d+) must-fix$/.exec(e.detail);
  const ns = m === null ? (e.detail ?? "") : m[1]!;
  const n = roundOf(ns);
  const head = n === undefined ? "Review round" : `Review round ${n}`;
  if (m === null) return `${head} recorded`;
  const fixes = Number(m[2]);
  return fixes === 0 ? `${head}: clean` : `${head}: ${fixes} must-fix`;
}

/** A run request's sentence, and whether it is a problem. */
function runWords(e: TimelineEvent): { readonly parts: Part[]; readonly alert: boolean } {
  const cmd: Part = { text: argvLine(e.argv ?? []), style: "code" };
  switch (e.event) {
    case "pending":
      return { parts: [{ text: "Asked to run " }, cmd], alert: false };
    case "running":
      return { parts: [{ text: "Running " }, cmd], alert: false };
    case "declined":
      return { parts: [{ text: "Declined " }, cmd], alert: false };
    case "expired":
      return { parts: [{ text: "Request to run " }, cmd, { text: " expired" }], alert: false };
    case "refused":
      return { parts: [{ text: "Refused to run " }, cmd, { text: ` — ${humanize(e.outcome ?? "refused")}` }], alert: true };
    case "finished": {
      const end =
        e.outcome === "exited" || e.outcome === null
          ? `exit ${e.exit ?? "?"}`
          : e.outcome === "signalled"
            ? `killed by signal ${e.exit ?? "?"}`
            : humanize(e.outcome);
      const ok = (e.outcome === "exited" || e.outcome === null) && e.exit === 0;
      const took = e.duration_ms === null || e.duration_ms === undefined ? "" : ` in ${spanText(e.duration_ms)}`;
      return { parts: [{ text: "Ran " }, cmd, { text: ` — ${end}${took}` }], alert: !ok };
    }
    default:
      return { parts: [{ text: `Run ${humanize(e.event)}: ` }, cmd], alert: e.refused };
  }
}

const LAUNCH_WORDS: Readonly<Record<string, string>> = {
  discuss: "Started to discuss a passage",
  play: "Started by Play",
  task: "Started on a task",
  new: "Started by New prompt",
};

function promptParts(e: TimelineEvent): Part[] {
  const head = LAUNCH_WORDS[e.event] ?? `Started by ${humanize(e.event)}`;
  const what = e.event === "discuss" && e.quote !== null ? e.quote : e.detail;
  return what === null || what === "" ? [{ text: head }] : [{ text: `${head} — ` }, { text: what, style: "em" }];
}

/** `once`, `twice`, `3 times`. */
export function times(n: number): string {
  return n === 1 ? "once" : n === 2 ? "twice" : `${n.toLocaleString("en-US")} times`;
}

/** A folded run of process starts and ends: "session started and ended 3,400 times". */
function processWords(p: TimelineProcesses): string {
  if (p.started === p.ended) return `session started and ended ${times(p.started)}`;
  if (p.ended === 0) return `session started ${times(p.started)}`;
  if (p.started === 0) return `session ended ${times(p.ended)}`;
  return `session started ${times(p.started)} and ended ${times(p.ended)}`;
}

/** A session start or end, or a folded run of them, as its folded line says it. */
function sessionWords(e: TimelineEvent): string {
  if (e.processes != null) return processWords(e.processes);
  if (e.event === "end") return "session ended";
  switch (e.detail) {
    case "resume":
      return "session resumed";
    case "compact":
      return "session compacted";
    case "clear":
      return "session cleared";
    default:
      return e.event === "start" ? "session started" : `session ${humanize(e.event)}`;
  }
}

/** The title of a task, or its uid when no title is known. */
type Titles = ReadonlyMap<string, string>;
const titleOf = (titles: Titles, uid: string): string => titles.get(uid) ?? uid;

function withTitle(parts: Part[], task: string | null, titles: Titles): Part[] {
  return task === null ? parts : [...parts, { text: " — " }, { text: titleOf(titles, task), style: "em" }];
}

// ---- rows -------------------------------------------------------------------------------------

const keyOf = (e: TimelineEvent): string => `${e.source}.${e.id}`;
const newestFirst = (a: TimelineEvent, b: TimelineEvent): number => b.at_ms - a.at_ms;

/** A move row: a workflow move with the status move it caused (if any), or a status move alone. */
function moveRow(workflow: TimelineEvent | undefined, status: TimelineEvent | undefined, titles: Titles): JournalRow {
  const lead = (workflow ?? status) as TimelineEvent;
  const events = [workflow, status].filter((e): e is TimelineEvent => e !== undefined).sort(newestFirst);
  const refused = events.some((e) => e.refused);
  const words = workflow !== undefined ? moveWords(workflow) : statusWords(status as TimelineEvent);
  const who = byWho(lead);
  const text = `${refused ? "Refused: " : ""}${words}${who === undefined ? "" : ` by ${who}`}`;
  return {
    key: events.map(keyOf).join("+"),
    at_ms: (events[0] as TimelineEvent).at_ms,
    kind: "moves",
    alert: refused,
    muted: false,
    task: lead.task,
    parts: withTitle([{ text }], lead.task, titles),
    events,
    link: lead.task === null ? null : { kind: "task", uid: lead.task },
  };
}

/** A folded run of session starts, ends and claims: "session started · claimed 2 tasks". */
function foldRow(events: readonly TimelineEvent[], titles: Titles): JournalRow {
  const words: string[] = [];
  // Oldest first reads as it happened: "session started · claimed 2 tasks".
  const inOrder = [...events].reverse();
  let i = 0;
  while (i < inOrder.length) {
    const e = inOrder[i] as TimelineEvent;
    if (e.source === "claim") {
      const claims: TimelineEvent[] = [];
      while (i < inOrder.length && (inOrder[i] as TimelineEvent).source === "claim") {
        claims.push(inOrder[i] as TimelineEvent);
        i += 1;
      }
      const only = claims.length === 1 ? claims[0] : undefined;
      words.push(only?.task != null ? `claimed ${titleOf(titles, only.task)}` : `claimed ${claims.length} tasks`);
    } else {
      words.push(sessionWords(e));
      i += 1;
    }
  }
  const tasks = new Set(events.map((e) => e.task).filter((t): t is string => t !== null));
  const task = tasks.size === 1 && events.every((e) => e.task !== null) ? ([...tasks][0] as string) : null;
  return {
    key: events.map(keyOf).join("+"),
    at_ms: (events[0] as TimelineEvent).at_ms,
    kind: "moves",
    alert: false,
    muted: true,
    task,
    parts: [{ text: capital(words.join(" · ")) }],
    events,
    link: task === null ? null : { kind: "task", uid: task },
  };
}

function oneRow(e: TimelineEvent, titles: Titles): JournalRow {
  const base = { key: keyOf(e), at_ms: e.at_ms, muted: false, task: e.task, events: [e] };
  switch (e.source) {
    case "review":
      return {
        ...base,
        kind: "reviews",
        alert: false,
        parts: withTitle([{ text: reviewWords(e) }], e.task, titles),
        link: e.task === null ? null : { kind: "review", task: e.task },
      };
    case "exec": {
      const run = runWords(e);
      return { ...base, kind: "runs", alert: run.alert, parts: withTitle(run.parts, e.task, titles), link: { kind: "run", id: `exec-${e.id}` } };
    }
    case "prompt":
      return { ...base, kind: "prompts", alert: false, parts: promptParts(e), link: e.design === null ? null : { kind: "prompt", design: e.design } };
    default:
      // A source this app does not know: its names, never dropped.
      return {
        ...base,
        kind: "moves",
        alert: e.refused,
        parts: withTitle([{ text: `${capital(humanize(e.source))}: ${humanize(e.event)}` }], e.task, titles),
        link: e.task === null ? null : { kind: "task", uid: e.task },
      };
  }
}

/**
 * The rows of `events`, newest first. A workflow move and a status move of the same task written
 * within [`MERGE_WITHIN_MS`] are one row; consecutive session and claim events fold into one muted
 * row; every other event is a row of its own. `titles` names the tasks.
 */
export function journalRows(events: readonly TimelineEvent[], titles: Titles): JournalRow[] {
  const sorted = [...events].sort(newestFirst);
  // Each workflow move takes the nearest unmerged status move of its task.
  const partner = new Map<TimelineEvent, TimelineEvent>();
  const taken = new Set<TimelineEvent>();
  // A refused row is never paired: it did not cause, and was not caused by, a move beside it, and
  // pairing it would word it as that move. It stays its own alert row, in its own words.
  for (const w of sorted) {
    if (w.source !== "workflow" || w.task === null || w.refused) continue;
    let best: TimelineEvent | undefined;
    for (const s of sorted) {
      if (s.source !== "status" || s.task !== w.task || s.refused || taken.has(s)) continue;
      const d = Math.abs(s.at_ms - w.at_ms);
      if (d <= MERGE_WITHIN_MS && (best === undefined || d < Math.abs(best.at_ms - w.at_ms))) best = s;
    }
    if (best !== undefined) {
      partner.set(w, best);
      taken.add(best);
    }
  }
  const rows: JournalRow[] = [];
  let fold: TimelineEvent[] = [];
  const flush = (): void => {
    if (fold.length > 0) rows.push(foldRow(fold, titles));
    fold = [];
  };
  for (const e of sorted) {
    if (taken.has(e)) continue;
    if (e.source === "session" || e.source === "claim") {
      fold.push(e);
      continue;
    }
    flush();
    if (e.source === "workflow") rows.push(moveRow(e, partner.get(e), titles));
    else if (e.source === "status") rows.push(moveRow(undefined, e, titles));
    else rows.push(oneRow(e, titles));
  }
  flush();
  return rows;
}

/** A row's sentence as plain text (a hover card, a lane mark). */
export function rowText(row: Pick<JournalRow, "parts">): string {
  return row.parts.map((p) => p.text).join("");
}

/**
 * How many process starts and ends the folded runs in `row` stand for (jkb folds a run of three or
 * more into one `processes` event); `null` when the row holds none.
 */
export function foldedProcesses(row: Pick<JournalRow, "events">): { readonly started: number; readonly ended: number } | null {
  const runs = row.events.map((e) => e.processes).filter((p): p is TimelineProcesses => p != null);
  if (runs.length === 0) return null;
  return { started: runs.reduce((n, p) => n + p.started, 0), ended: runs.reduce((n, p) => n + p.ended, 0) };
}

/** The raw events behind a row, one line each: source, event, from → to, actor, role and detail. */
export function rawLines(row: Pick<JournalRow, "events">): string[] {
  return row.events.map((e) => {
    const fields: string[] = [e.source, e.event];
    if (e.from !== null || e.to !== null) fields.push(`${e.from ?? "∅"} → ${e.to ?? "∅"}`);
    if (e.actor !== null) fields.push(e.role === null ? `by ${e.actor}` : `by ${e.actor} (${e.role})`);
    else if (e.role !== null) fields.push(`role ${e.role}`);
    if (e.argv !== null) fields.push(argvLine(e.argv));
    if (e.outcome !== null) fields.push(e.exit === null ? e.outcome : `${e.outcome} ${e.exit}`);
    if (e.duration_ms !== null && e.duration_ms !== undefined) fields.push(`ran ${spanText(e.duration_ms)}`);
    if (e.refused) fields.push("refused");
    if (e.reason !== null) fields.push(`reason: ${e.reason}`);
    if (e.detail !== null) fields.push(e.detail);
    if (e.design !== null) fields.push(e.design);
    if (e.subject !== null) fields.push(`on ${e.subject}`);
    if (e.quote !== null) fields.push(`“${e.quote}”`);
    if (e.task !== null) fields.push(e.task);
    return fields.join(" · ");
  });
}

/** Whether `row` is shown under `filter`, and under the task filter when one is set. */
export function rowShown(row: Pick<JournalRow, "kind" | "alert" | "task">, filter: JournalFilter, task?: string): boolean {
  if (task !== undefined && row.task !== task) return false;
  return row.alert ? filter.problems : filter[row.kind];
}

// ---- time -------------------------------------------------------------------------------------

const DAY_MS = 24 * 60 * 60 * 1000;
const WEEKDAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"] as const;
const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"] as const;

/**
 * The local day `ms` falls in, as a day number. `offset_min` is the local offset from UTC in minutes
 * (east positive, `-Date#getTimezoneOffset()`).
 */
export function dayOf(ms: number, offset_min: number): number {
  return Math.floor((ms + offset_min * 60_000) / DAY_MS);
}

/** "Today", or "Tue 8 Dec" (with the year when it is not `now`'s). */
export function dayLabel(ms: number, now_ms: number, offset_min: number): string {
  const day = dayOf(ms, offset_min);
  if (day === dayOf(now_ms, offset_min)) return "Today";
  const d = new Date(day * DAY_MS);
  const n = new Date(dayOf(now_ms, offset_min) * DAY_MS);
  const label = `${WEEKDAYS[d.getUTCDay()]} ${d.getUTCDate()} ${MONTHS[d.getUTCMonth()]}`;
  return d.getUTCFullYear() === n.getUTCFullYear() ? label : `${label} ${d.getUTCFullYear()}`;
}

/** HH:MM in the local clock. */
export function hhmm(ms: number, offset_min: number): string {
  const local = new Date(ms + offset_min * 60_000);
  const pad = (n: number): string => String(n).padStart(2, "0");
  return `${pad(local.getUTCHours())}:${pad(local.getUTCMinutes())}`;
}

// ---- the journal ------------------------------------------------------------------------------

/** One line of a drawn journal. */
export type JournalItem =
  | { readonly kind: "day"; readonly key: string; readonly label: string }
  | { readonly kind: "quiet"; readonly key: string; readonly ms: number; readonly label: string }
  | { readonly kind: "row"; readonly key: string; readonly row: JournalRow };

export interface JournalOptions {
  readonly filter: JournalFilter;
  /** Only this task's rows. */
  readonly task?: string;
  readonly now_ms: number;
  readonly offset_min: number;
}

/** "— 42m quiet —". */
export function quietLabel(ms: number): string {
  return `— ${spanText(ms)} quiet —`;
}

/**
 * `rows` (newest first) drawn as a journal: a day break before each day's first row, and a quiet row
 * wherever 30 minutes or more passed between two events. The gaps are measured over every row, not
 * only the shown ones, so hiding runs never invents a silence; where a filter hides the rows between
 * two gaps they are drawn as one, the longer.
 */
export function journal(rows: readonly JournalRow[], o: JournalOptions): JournalItem[] {
  const all: JournalItem[] = [];
  let newer: JournalRow | undefined;
  for (const row of rows) {
    if (newer !== undefined) {
      const gap = newer.at_ms - row.at_ms;
      if (gap >= QUIET_AFTER_MS) all.push({ kind: "quiet", key: `q:${row.key}`, ms: gap, label: quietLabel(gap) });
    }
    if (newer === undefined || dayOf(newer.at_ms, o.offset_min) !== dayOf(row.at_ms, o.offset_min)) {
      all.push({ kind: "day", key: `d:${dayOf(row.at_ms, o.offset_min)}`, label: dayLabel(row.at_ms, o.now_ms, o.offset_min) });
    }
    all.push({ kind: "row", key: row.key, row });
    newer = row;
  }
  // Filter the rows, then tidy what is left around them.
  const kept = all.filter((it) => it.kind !== "row" || rowShown(it.row, o.filter, o.task));
  const out: JournalItem[] = [];
  for (const it of kept) {
    if (it.kind === "quiet") {
      // Only between two shown rows: there must be one above it…
      if (!out.some((x) => x.kind === "row")) continue;
      // …and two gaps with nothing shown between them are one.
      const prev = lastNonDay(out);
      if (prev?.kind === "quiet") {
        if (it.ms > prev.ms) out[out.indexOf(prev)] = it;
        continue;
      }
    }
    if (it.kind === "day") {
      // A day whose rows are all hidden has no break.
      const prev = out[out.length - 1];
      if (prev?.kind === "day") out.pop();
    }
    out.push(it);
  }
  // …and one below it; and a trailing day break heads nothing.
  while (out.length > 0 && out[out.length - 1]!.kind !== "row") out.pop();
  return out.filter((it, i) => !(it.kind === "quiet" && !out.slice(i + 1).some((x) => x.kind === "row")));
}

function lastNonDay(items: readonly JournalItem[]): JournalItem | undefined {
  for (let i = items.length - 1; i >= 0; i -= 1) {
    const it = items[i] as JournalItem;
    if (it.kind !== "day") return it;
  }
  return undefined;
}

// ---- by task ----------------------------------------------------------------------------------

/** One task's block in *By task*. */
export interface TaskBlock {
  /** `null`: the session's own rows. */
  readonly uid: string | null;
  readonly title: string;
  readonly held: boolean;
  /** Newest first. */
  readonly rows: readonly JournalRow[];
}

/**
 * `rows` grouped one block per task: the session's tasks in jkb's order (held first), then any other
 * task a row is about, then the session's own rows. A task with no row is listed only while it is held.
 */
export function byTask(rows: readonly JournalRow[], tasks: readonly SessionTask[]): TaskBlock[] {
  const of = new Map<string | null, JournalRow[]>();
  for (const r of rows) of.set(r.task, [...(of.get(r.task) ?? []), r]);
  const blocks: TaskBlock[] = [];
  const listed = new Set<string>();
  for (const t of tasks) {
    listed.add(t.uid);
    const mine = of.get(t.uid) ?? [];
    if (mine.length > 0 || t.holds_claim) blocks.push({ uid: t.uid, title: t.title, held: t.holds_claim, rows: mine });
  }
  for (const [uid, mine] of of) {
    if (uid !== null && !listed.has(uid)) blocks.push({ uid, title: uid, held: false, rows: mine });
  }
  const own = of.get(null);
  if (own !== undefined) blocks.push({ uid: null, title: "The session", held: false, rows: own });
  return blocks;
}

// ---- lanes ------------------------------------------------------------------------------------

/** A mark on a lane: one row, at its time. */
export interface LaneMark {
  readonly key: string;
  readonly at_ms: number;
  readonly kind: JournalKind;
  readonly alert: boolean;
  /** The hover card's sentence. */
  readonly text: string;
}

export interface Lane {
  /** `null`: the session's own lane. */
  readonly uid: string | null;
  readonly title: string;
  readonly held: boolean;
  readonly marks: readonly LaneMark[];
}

export interface LaneTick {
  readonly at_ms: number;
  readonly label: string;
}

export interface DayBand {
  readonly start_ms: number;
  readonly end_ms: number;
  readonly label: string;
}

export interface Lanes {
  readonly lanes: readonly Lane[];
  readonly start_ms: number;
  readonly end_ms: number;
  readonly ticks: readonly LaneTick[];
  readonly days: readonly DayBand[];
}

/** The most hour ticks an axis draws: a longer span ticks every 2, 3, 6, 12 or 24 hours. */
export const MAX_TICKS = 12;
const HOUR_MS = 60 * 60 * 1000;
const TICK_STEPS_H = [1, 2, 3, 6, 12, 24] as const;

/**
 * *Lanes*: one lane per block of [`byTask`], each row a mark, over an axis from the oldest row to
 * `now_ms` with hour ticks (at most [`MAX_TICKS`]) and a band per local day, labelled.
 */
export function lanesOf(rows: readonly JournalRow[], tasks: readonly SessionTask[], now_ms: number, offset_min: number): Lanes {
  const lanes: Lane[] = byTask(rows, tasks).map((b) => ({
    uid: b.uid,
    title: b.title,
    held: b.held,
    marks: b.rows.map((r) => ({ key: r.key, at_ms: r.at_ms, kind: r.kind, alert: r.alert, text: `${hhmm(r.at_ms, offset_min)} ${rowText(r)}` })),
  }));
  const times = rows.map((r) => r.at_ms);
  const start_ms = times.length === 0 ? now_ms - HOUR_MS : Math.min(...times);
  const end_ms = Math.max(now_ms, start_ms + HOUR_MS, ...times);
  const off = offset_min * 60_000;
  const step = (TICK_STEPS_H.find((h) => (end_ms - start_ms) / (h * HOUR_MS) <= MAX_TICKS) ?? 24) * HOUR_MS;
  const ticks: LaneTick[] = [];
  for (let t = Math.ceil((start_ms + off) / step) * step - off; t <= end_ms; t += step) {
    ticks.push({ at_ms: t, label: hhmm(t, offset_min) });
  }
  const days: DayBand[] = [];
  for (let d = dayOf(start_ms, offset_min); d <= dayOf(end_ms, offset_min); d += 1) {
    const from = d * DAY_MS - off;
    days.push({ start_ms: Math.max(start_ms, from), end_ms: Math.min(end_ms, from + DAY_MS), label: dayLabel(from, now_ms, offset_min) });
  }
  return { lanes, start_ms, end_ms, ticks, days };
}

/** The rows from `from_ms` to `to_ms` (either order, both ends in): a range selected on the lanes. */
export function rowsBetween(rows: readonly JournalRow[], from_ms: number, to_ms: number): JournalRow[] {
  const lo = Math.min(from_ms, to_ms);
  const hi = Math.max(from_ms, to_ms);
  return rows.filter((r) => r.at_ms >= lo && r.at_ms <= hi);
}

// ---- the header -------------------------------------------------------------------------------

/** A held task in the strip: "title — phase — since 14:02". */
export function heldLine(
  h: { readonly title: string; readonly phase: string | null; readonly status: string | null; readonly claimed_at_ms: number | null },
  offset_min: number,
): string {
  const where = humanize(h.phase ?? h.status ?? "no phase");
  return h.claimed_at_ms === null ? `${h.title} — ${where}` : `${h.title} — ${where} — since ${hhmm(h.claimed_at_ms, offset_min)}`;
}

/** The session's state as the header says it: "stalled 42m" (an alert), "live", "ended". */
export function stateWords(s: {
  readonly state: string;
  readonly stalled: boolean;
  readonly stalled_for_ms: number | null;
}): { readonly text: string; readonly alert: boolean } {
  if (s.stalled) return { text: s.stalled_for_ms === null ? "stalled" : `stalled ${spanText(s.stalled_for_ms)}`, alert: true };
  return { text: s.state, alert: false };
}

/** The three views, and the one shown first. */
export type HistoryView = "journal" | "tasks" | "lanes";
export const HISTORY_VIEWS: readonly { readonly id: HistoryView; readonly label: string }[] = [
  { id: "journal", label: "Journal" },
  { id: "tasks", label: "By task" },
  { id: "lanes", label: "Lanes" },
];

/** A remembered view, or the journal for anything else. */
export function historyView(stored: string | null | undefined): HistoryView {
  return HISTORY_VIEWS.some((v) => v.id === stored) ? (stored as HistoryView) : "journal";
}
