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

/**
 * A "work autonomously" event in plain words: a reminder jkb sent the session because it sat idle
 * with ready work, or the operator switching it on, changing it or switching it off.
 */
export function autonomyWords(e: Pick<TimelineEvent, "event" | "detail">): string {
  const detail = e.detail === null || e.detail === "" ? "" : ` (${e.detail})`;
  switch (e.event) {
    case "nudge":
      return `jkb reminded the session to keep working: it sat idle with ready work${detail}`;
    case "autonomy_on":
      return `Work autonomously switched on${detail}`;
    case "autonomy_changed":
      return `Work autonomously changed${detail}`;
    case "autonomy_off":
      return "Work autonomously switched off";
    default:
      return `Work autonomously: ${humanize(e.event)}${detail}`;
  }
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
    case "autonomy":
      return { ...base, kind: "moves", alert: false, parts: [{ text: autonomyWords(e) }], link: null };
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
  /**
   * For a problem (`alert`): `open` while nothing later puts it right, `resolved` once a later row of
   * the same subject went through (`problemState`); `null` for a mark that is no problem.
   */
  readonly problem: "open" | "resolved" | null;
  /** The hover card's sentence. */
  readonly text: string;
}

export interface Lane {
  /** What the lane is keyed by: its task, `group:<group>` for a folded group, `session` for the session's own. */
  readonly key: string;
  /** The task it filters to; `null`: the session's own lane, or a folded group. */
  readonly uid: string | null;
  readonly title: string;
  readonly held: boolean;
  readonly marks: readonly LaneMark[];
  /** The group it is drawn under (`Hold.group`), when lanes are grouped. */
  readonly group: string | null;
  /** What its marks in the range are, by kind with a count: "3 runs · 2 prompts · 1 open problem". */
  readonly summary: string;
  /** A finished group folded into this one lane: its tasks, and how many of them landed. */
  readonly folded: { readonly titles: readonly string[]; readonly landed: number } | null;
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
  /** How many rows lie outside the range drawn: `before` it and `after` it together. */
  readonly outside: number;
  /** How many rows come before the range drawn. */
  readonly before: number;
  /** How many rows come after it (a zoom that ends before now). */
  readonly after: number;
  /** How many finished tasks get no lane: no mark in the range, and nothing open in their group. */
  readonly hidden: number;
}

/** The most hour ticks an axis draws: a longer span ticks every 2, 3, 6, 12 or 24 hours. */
export const MAX_TICKS = 12;
const HOUR_MS = 60 * 60 * 1000;
const TICK_STEPS_H = [1, 2, 3, 6, 12, 24] as const;

/** How much of a session the lanes show: the last 6 hours, 24 hours, 3 days, or all of it. */
export type LaneRange = "6h" | "24h" | "3d" | "all";
/** The ranges offered, in order; the default is `DEFAULT_LANE_RANGE`. */
export const LANE_RANGES: readonly LaneRange[] = ["6h", "24h", "3d", "all"];
export const DEFAULT_LANE_RANGE: LaneRange = "24h";
const RANGE_MS: Readonly<Record<Exclude<LaneRange, "all">, number>> = { "6h": 6 * HOUR_MS, "24h": 24 * HOUR_MS, "3d": 72 * HOUR_MS };

/** A range the window remembered, or the default for anything else. */
export function laneRange(stored: string | null | undefined): LaneRange {
  return (LANE_RANGES as readonly string[]).includes(stored ?? "") ? (stored as LaneRange) : DEFAULT_LANE_RANGE;
}

/** What lanes are grouped by: a session's holds, as `session.summary` carries them. */
export interface LaneHold {
  readonly uid: string;
  readonly title: string;
  /** `Hold.group`: the Work tree's key. */
  readonly group: string;
  readonly phase: string | null;
  readonly status: string | null;
}

/** How `lanesOf` draws: over a range of the session's time, and grouped by its holds' groups. */
export interface LanesOptions {
  /**
   * The range: a named one, ending at `now_ms` for a live session (`live`) and at the newest row for
   * an ended one, never starting before the oldest row; or an explicit window (a zoom). Absent: all
   * of it, as a task's or plan's timeline is drawn.
   */
  readonly range?: LaneRange | { readonly from_ms: number; readonly to_ms: number };
  /** The session is live: a named range ends now. */
  readonly live?: boolean;
  /** Group the lanes by these holds' groups, folding finished groups. Absent: one lane per task. */
  readonly groups?: readonly LaneHold[];
  /** The folded groups the operator opened. */
  readonly opened?: ReadonlySet<string>;
}

/** Whether a hold's task has finished: the Work view's rule. */
function finishedHold(h: Pick<LaneHold, "phase" | "status">): boolean {
  return h.phase === "landed" || h.phase === "cancelled" || h.status === "done" || h.status === "cancelled";
}

/** Whether a task finished, by the hold when there is one, else by its status now. */
function finishedTask(uid: string, holds: ReadonlyMap<string, LaneHold>, tasks: readonly SessionTask[]): boolean {
  const h = holds.get(uid);
  if (h !== undefined) return finishedHold(h);
  const status = tasks.find((t) => t.uid === uid)?.status ?? null;
  return status === "done" || status === "cancelled";
}

const newestOf = (l: Pick<Lane, "marks">): number => l.marks.reduce((m, k) => Math.max(m, k.at_ms), Number.NEGATIVE_INFINITY);

/**
 * *Lanes*: one lane per block of [`byTask`], each row a mark, over an axis with hour ticks (at most
 * [`MAX_TICKS`]) and a band per local day, labelled.
 *
 * With `o.range`, only that window is drawn: its axis, ticks and bands span the window alone, so recent
 * work fills the width, and `outside` counts the rows past it. With `o.groups`, lanes are grouped by
 * `Hold.group` (the Work tree's keys): a group with an open task has one lane per task, open first,
 * then by newest mark; a group whose every task finished is folded into ONE lane holding all its marks
 * (unless opened); a finished task with no mark in the window and nothing open in its group gets no
 * lane (`hidden` counts them). Groups with an open task come first, newest mark first, then folded
 * groups, newest mark first, then the session's own lane. Nothing here depends on the pointer, so the
 * order is fixed for a reading.
 */
export function lanesOf(rows: readonly JournalRow[], tasks: readonly SessionTask[], now_ms: number, offset_min: number, o: LanesOptions = {}): Lanes {
  const times = rows.map((r) => r.at_ms);
  const oldest = times.length === 0 ? now_ms - HOUR_MS : Math.min(...times);
  const newest = times.length === 0 ? now_ms : Math.max(...times);
  let start_ms: number;
  let end_ms: number;
  if (o.range === undefined || o.range === "all") {
    start_ms = oldest;
    end_ms = Math.max(o.live === false ? newest : now_ms, start_ms + HOUR_MS, ...times);
  } else if (typeof o.range === "object") {
    start_ms = Math.min(o.range.from_ms, o.range.to_ms);
    end_ms = Math.max(o.range.from_ms, o.range.to_ms, start_ms + 1);
  } else {
    end_ms = o.live === false ? newest : Math.max(now_ms, newest);
    start_ms = Math.min(end_ms - HOUR_MS, Math.max(oldest, end_ms - RANGE_MS[o.range]));
  }
  const inWindow = (r: JournalRow): boolean => o.range === undefined || o.range === "all" || (r.at_ms >= start_ms && r.at_ms <= end_ms);
  const shown = rows.filter(inWindow);
  const problems = problemStates(rows);
  const laneOf = (b: TaskBlock, group: string | null): Lane => {
    const marks = b.rows
      .filter(inWindow)
      .map((r) => ({ key: r.key, at_ms: r.at_ms, kind: r.kind, alert: r.alert, problem: problems.get(r.key) ?? null, text: `${hhmm(r.at_ms, offset_min)} ${rowText(r)}` }));
    return { key: b.uid ?? "session", uid: b.uid, title: b.title, held: b.held, group, folded: null, marks, summary: marksSummary(marks) };
  };
  const blocks = byTask(rows, tasks);
  let lanes: Lane[];
  let hidden = 0;
  if (o.groups === undefined) {
    lanes = blocks.map((b) => laneOf(b, null));
  } else {
    const holds = new Map(o.groups.map((h) => [h.uid, h]));
    const groups = new Map<string, Lane[]>();
    for (const b of blocks) {
      if (b.uid === null) continue;
      const g = holds.get(b.uid)?.group ?? `task:${b.uid}`;
      groups.set(g, [...(groups.get(g) ?? []), laneOf(b, g)]);
    }
    const open: { readonly newest: number; readonly lanes: Lane[] }[] = [];
    const folded: { readonly newest: number; readonly lane: Lane }[] = [];
    for (const [g, members] of groups) {
      const isOpen = (l: Lane): boolean => l.uid !== null && !finishedTask(l.uid, holds, tasks);
      if (members.some(isOpen)) {
        const ordered = [...members].sort((a, b) => Number(isOpen(b)) - Number(isOpen(a)) || newestOf(b) - newestOf(a));
        open.push({ newest: Math.max(...ordered.map(newestOf)), lanes: ordered });
        continue;
      }
      const marked = members.filter((l) => l.marks.length > 0);
      hidden += members.length - marked.length;
      if (marked.length === 0) continue;
      if (o.opened?.has(g) === true) {
        const ordered = [...marked].sort((a, b) => newestOf(b) - newestOf(a));
        folded.push({ newest: newestOf(ordered[0] as Lane), lane: ordered[0] as Lane });
        for (const l of ordered.slice(1)) folded.push({ newest: newestOf(ordered[0] as Lane), lane: l });
        continue;
      }
      const marks = marked.flatMap((l) => l.marks).sort((a, b) => a.at_ms - b.at_ms);
      const landed = members.filter((l) => {
        const h = l.uid === null ? undefined : holds.get(l.uid);
        return h === undefined ? true : h.phase === "landed" || h.status === "done";
      }).length;
      const lane: Lane = {
        key: `group:${g}`,
        uid: null,
        title: members.length === 1 ? (members[0] as Lane).title : `${members.length} finished tasks`,
        held: false,
        group: g,
        folded: { titles: members.map((l) => l.title), landed },
        marks,
        summary: marksSummary(marks),
      };
      folded.push({ newest: newestOf(lane), lane });
    }
    open.sort((a, b) => b.newest - a.newest);
    // A stable sort keeps an opened group's lanes together, in the order pushed.
    folded.sort((a, b) => b.newest - a.newest);
    lanes = [...open.flatMap((g) => g.lanes), ...folded.map((f) => f.lane)];
    const own = blocks.find((b) => b.uid === null);
    if (own !== undefined) lanes.push(laneOf(own, null));
  }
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
  const ranged = o.range !== undefined && o.range !== "all";
  const before = ranged ? rows.filter((r) => r.at_ms < start_ms).length : 0;
  const after = ranged ? rows.filter((r) => r.at_ms > end_ms).length : 0;
  return { lanes, start_ms, end_ms, ticks, days, outside: rows.length - shown.length, before, after, hidden };
}

/** A row's subject, for telling whether a later row put its problem right: a run's command, else the kind on its task. */
function problemSubject(r: JournalRow): string {
  if (r.kind === "runs") return `runs:${argvLine(r.events[0]?.argv ?? [])}`;
  return `${r.kind}:${r.task ?? ""}`;
}

/**
 * Each problem row's state: `resolved` when a later row of the same subject went through (for a run,
 * the same command finished cleanly; else the same kind on the same task without a problem), else
 * `open`. Keyed by row.
 */
export function problemStates(rows: readonly JournalRow[]): ReadonlyMap<string, "open" | "resolved"> {
  const out = new Map<string, "open" | "resolved">();
  for (const r of rows) {
    if (!r.alert) continue;
    const subject = problemSubject(r);
    const fixed = rows.some(
      (l) => !l.alert && l.at_ms > r.at_ms && problemSubject(l) === subject && (l.kind !== "runs" || l.events[0]?.event === "finished"),
    );
    out.set(r.key, fixed ? "resolved" : "open");
  }
  return out;
}

const KIND_NOUN: Readonly<Record<JournalKind, readonly [string, string]>> = {
  moves: ["move", "moves"],
  reviews: ["review", "reviews"],
  runs: ["run", "runs"],
  prompts: ["prompt", "prompts"],
};

/**
 * What a lane's marks are, by kind with a count, problems apart and said open or resolved: "3 runs ·
 * 2 prompts · 1 open problem". Empty for no marks.
 */
export function marksSummary(marks: readonly Pick<LaneMark, "kind" | "alert" | "problem">[]): string {
  const by = new Map<string, number>();
  const noun = (n: number, [one, many]: readonly [string, string]): string => `${n} ${n === 1 ? one : many}`;
  for (const m of marks) {
    const k = m.alert ? (m.problem === "resolved" ? "resolved" : "open") : m.kind;
    by.set(k, (by.get(k) ?? 0) + 1);
  }
  const parts: string[] = [];
  for (const kind of Object.keys(KIND_NOUN) as JournalKind[]) {
    const n = by.get(kind);
    if (n !== undefined) parts.push(noun(n, KIND_NOUN[kind]));
  }
  const open = by.get("open");
  if (open !== undefined) parts.push(noun(open, ["open problem", "open problems"]));
  const resolved = by.get("resolved");
  if (resolved !== undefined) parts.push(noun(resolved, ["resolved problem", "resolved problems"]));
  return parts.join(" · ");
}

/** The narrowest a mark is drawn, in pixels: marks closer than this merge into one counted mark. */
export const MIN_MARK_PX = 8;

/** Marks drawn as one: a single mark, or several too close to tell apart, counted. */
export interface MarkCluster {
  readonly key: string;
  /** Where it is drawn: its first mark's time. */
  readonly at_ms: number;
  readonly marks: readonly LaneMark[];
  /** The marks' kind when they share one, else `null`. */
  readonly kind: JournalKind | null;
  /** Any of them is a problem; `open` when any open one is among them. */
  readonly problem: "open" | "resolved" | null;
}

/**
 * A lane's marks as drawn on a track `width_px` wide spanning `start_ms`..`end_ms`: marks closer than
 * `min_px` (their own width) to the cluster's first merge into one, so two marks never overlap and a
 * burst reads as a count. Marks are taken in time order. Pure: the width is the caller's measure.
 */
export function mergeMarks(marks: readonly LaneMark[], start_ms: number, end_ms: number, width_px: number, min_px = MIN_MARK_PX): readonly MarkCluster[] {
  const span = Math.max(1, end_ms - start_ms);
  const x = (t: number): number => ((t - start_ms) / span) * Math.max(1, width_px);
  const out: LaneMark[][] = [];
  for (const m of [...marks].sort((a, b) => a.at_ms - b.at_ms)) {
    const last = out[out.length - 1];
    if (last !== undefined && x(m.at_ms) - x((last[0] as LaneMark).at_ms) < min_px) last.push(m);
    else out.push([m]);
  }
  return out.map((ms) => {
    const first = ms[0] as LaneMark;
    const kinds = new Set(ms.map((m) => m.kind));
    const problems = ms.map((m) => m.problem).filter((p) => p !== null);
    return {
      key: first.key,
      at_ms: first.at_ms,
      marks: ms,
      kind: kinds.size === 1 ? first.kind : null,
      problem: problems.includes("open") ? "open" : problems.length > 0 ? "resolved" : null,
    };
  });
}

/**
 * `text` cut to at most `max` characters at a word boundary, with an ellipsis; whole when it fits. A
 * single word longer than `max` is cut where it must be.
 */
export function cutAtWord(text: string, max: number): string {
  if (text.length <= max) return text;
  const room = text.slice(0, Math.max(1, max - 1));
  const space = room.lastIndexOf(" ");
  return `${(space > max / 3 ? room.slice(0, space) : room).trimEnd()}…`;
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
