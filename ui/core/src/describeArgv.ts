//! What a run request's argv does, in one line, for the three command families the Sessions
//! workspace summarizes: approving a design passage, moving or landing a task, and pushing a branch.
//! Minus the window: the grammars, the summary text, and the approval peek.
//
// The grammars are STRICT. A family is recognised only when every token is one its grammar knows:
// any other flag (`--db`, `--find`, `--force`, `--mirror`, `--delete`, `-c`, `-C`, …), any refspec
// that is not a plain branch name (`+ref`, `a:b`, `:dst`), a program spelt any other way, or an
// environment prefix yields no summary, and the card shows the raw argv. A summary is never drawn
// from the session's own reason: a session could describe `git push --force` as a harmless push.
//
// What the references name (a span's design and words, a task's title and phase) is looked up by
// `exec.describe`, which resolves tokens exactly as written (its one parse, `approve`, is not read
// here); a transition's target phase is the task's own workflow graph (`workflow.graph {uid}`). A
// reference the lookups did not resolve is shown by its escaped uid, never guessed at.

import { escapeArg, type ExecDescription, type ExecSpanRef, type ExecTaskRef } from "./exec.js";
import type { WorkflowGraph } from "./workflows.js";

/** A command a grammar understood, before any lookup. */
export type ParsedCommand =
  | { readonly family: "design.approve"; readonly span: string; readonly base: string }
  | { readonly family: "task.fire"; readonly task: string; readonly event: string; readonly to?: string }
  | { readonly family: "task.status"; readonly task: string; readonly status: string }
  | { readonly family: "task.land"; readonly task: string }
  | { readonly family: "task.landed"; readonly branch: string; readonly onto: string }
  | { readonly family: "git.push"; readonly remote: string; readonly branch: string; readonly upstream: boolean };

/** The facts a summary names: `exec.describe`'s answer, and the graphs of the tasks it fires on. */
export interface ArgvFacts {
  readonly description?: ExecDescription;
  /** A task's workflow graph (`workflow.graph {uid}`), by task uid. */
  readonly graphs?: ReadonlyMap<string, WorkflowGraph>;
}

/** Where *Jump* goes: the passage in its design, or the task. */
export type ArgvJump =
  | { readonly kind: "span"; readonly design: string; readonly span: string }
  | { readonly kind: "task"; readonly task: string };

/**
 * An approval's *peek*: the passage as the request read it, and whether it has changed since or is
 * already approved. `text` is `null` when the span was not anchored in that version.
 */
export interface ApprovalPeek {
  readonly design: string;
  readonly designTitle: string;
  readonly span: string;
  readonly text: string | null;
  readonly changedSince: boolean;
  readonly alreadyApproved: boolean;
  /** The span's state now: `PROPOSED`, `APPROVED`, `STAGED` or `IMPLEMENTED`. */
  readonly state: string;
}

/** A command in the operator's words. */
export interface ArgvSummary {
  readonly command: ParsedCommand;
  /** One line, every argv-derived or session-written part escaped (`escapeArg`). */
  readonly text: string;
  readonly jump?: ArgvJump;
  readonly peek?: ApprovalPeek;
}

// ---- the grammars ----------------------------------------------------------------------------

/** `jkb` on the PATH, or the binary `setup.sh` installs (`~/.cargo/bin/jkb`), and nothing else. */
const JKB_PROGRAM = /^(?:jkb|\/(?:Users|home)\/[A-Za-z0-9._-]+\/\.cargo\/bin\/jkb)$/;
/** `git` on the PATH, or the places a host installs it. */
const GIT_PROGRAM = /^(?:git|\/usr\/bin\/git|\/usr\/local\/bin\/git|\/opt\/homebrew\/bin\/git)$/;

const SPAN_UID = /^span:[0-9a-z]+$/;
const TASK_UID = /^task:[0-9A-Za-z._-]+$/;
/** A design version token, as `jkb design cat` prints it: `<seq>.<base64url>`. */
const VERSION = /^[0-9]+\.[A-Za-z0-9_-]+$/;
/** A workflow event or phase name. */
const WORD = /^[a-z][a-z_]*$/;
/** The statuses `jkb task set --status` takes (`blocked` is derived and rejected). */
const STATUSES = ["open", "in_progress", "needs_review", "done", "cancelled"] as const;
/**
 * A branch name with nothing a refspec could read as more: ASCII letters, digits and `._/-`, no
 * leading `-`, `.` or `/`, no `..`, no `//`, no trailing `/`, `.` or `.lock`. So never `+ref`, `a:b`,
 * `:dst`, `HEAD~1` or `@{u}`.
 */
function isBranch(s: string): boolean {
  return (
    /^[A-Za-z0-9][A-Za-z0-9._/-]*$/.test(s) && !s.includes("..") && !s.includes("//") && !/[/.]$/.test(s) && !s.endsWith(".lock") && s !== "HEAD"
  );
}
/** A remote's name: a word, no path or URL. */
const REMOTE = /^[A-Za-z0-9][A-Za-z0-9._-]*$/;

/**
 * `args` as flags (each in `known`, given once, `--f v` or `--f=v`; `bool` ones take no value) and
 * positionals, or `undefined` for any token the grammar does not know.
 */
function scan(
  args: readonly string[],
  known: Readonly<Record<string, "value" | "bool">>,
): { readonly flags: ReadonlyMap<string, string>; readonly positional: readonly string[] } | undefined {
  const flags = new Map<string, string>();
  const positional: string[] = [];
  for (let i = 0; i < args.length; i++) {
    const a = args[i] as string;
    if (a === "--") return undefined;
    if (!a.startsWith("-")) {
      positional.push(a);
      continue;
    }
    const eq = a.indexOf("=");
    const name = eq < 0 ? a : a.slice(0, eq);
    const kind = known[name];
    if (kind === undefined || flags.has(name)) return undefined;
    if (kind === "bool") {
      if (eq >= 0) return undefined;
      flags.set(name, "");
      continue;
    }
    if (eq >= 0) {
      flags.set(name, a.slice(eq + 1));
      continue;
    }
    const v = args[i + 1];
    if (v === undefined || v.startsWith("-")) return undefined;
    flags.set(name, v);
    i++;
  }
  return { flags, positional };
}

function parseJkb(args: readonly string[]): ParsedCommand | undefined {
  const [noun, verb, ...rest] = args;
  if (noun === "design" && verb === "approve") {
    const s = scan(rest, { "--base": "value" });
    const base = s?.flags.get("--base");
    const span = s?.positional[0];
    if (s === undefined || s.positional.length !== 1 || base === undefined || span === undefined) return undefined;
    return SPAN_UID.test(span) && VERSION.test(base) ? { family: "design.approve", span, base } : undefined;
  }
  if (noun === "workflow" && verb === "fire") {
    const s = scan(rest, { "--reason": "value", "--to": "value" });
    if (s === undefined || s.positional.length !== 2) return undefined;
    const [task, event] = s.positional as [string, string];
    const to = s.flags.get("--to");
    if (!TASK_UID.test(task) || !WORD.test(event)) return undefined;
    // `--to` names the phase an override goes to, and only an override.
    if (to !== undefined && (event !== "override" || !WORD.test(to))) return undefined;
    if (event === "override" && to === undefined) return undefined;
    return to === undefined ? { family: "task.fire", task, event } : { family: "task.fire", task, event, to };
  }
  if (noun === "task" && verb === "set") {
    const s = scan(rest, { "--status": "value" });
    const status = s?.flags.get("--status");
    const task = s?.positional[0];
    if (s === undefined || s.positional.length !== 1 || status === undefined || task === undefined) return undefined;
    return TASK_UID.test(task) && (STATUSES as readonly string[]).includes(status) ? { family: "task.status", task, status } : undefined;
  }
  if (noun === "task" && verb === "land") {
    // Bare: every flag of `jkb task land` changes what a landing is (no gate, no review, the gate on
    // the host, a broken lock), and a summary that dropped it would read as an ordinary landing.
    if (rest.length !== 1 || !TASK_UID.test(rest[0] as string)) return undefined;
    return { family: "task.land", task: rest[0] as string };
  }
  if (noun === "task" && verb === "landed") {
    // The merge queue's record; `--head` pins the commit it grafted, and changes nothing shown.
    const s = scan(rest, { "--onto": "value", "--head": "value" });
    const onto = s?.flags.get("--onto");
    const head = s?.flags.get("--head");
    const branch = s?.positional[0];
    if (s === undefined || s.positional.length !== 1 || onto === undefined || branch === undefined) return undefined;
    if (head !== undefined && !/^[0-9a-f]{40}(?:[0-9a-f]{24})?$/.test(head)) return undefined;
    return isBranch(branch) && isBranch(onto) ? { family: "task.landed", branch, onto } : undefined;
  }
  return undefined;
}

function parseGit(args: readonly string[]): ParsedCommand | undefined {
  // `git -C <dir>`, `git -c k=v` and every other option before the verb are unknown: no summary.
  const [verb, ...rest] = args;
  if (verb !== "push") return undefined;
  let upstream = false;
  const positional: string[] = [];
  for (const a of rest) {
    if (a === "-u" || a === "--set-upstream") {
      if (upstream) return undefined;
      upstream = true;
    } else if (a.startsWith("-") || a.startsWith("+") || a.includes(":")) {
      return undefined;
    } else positional.push(a);
  }
  if (positional.length !== 2) return undefined;
  const [remote, branch] = positional as [string, string];
  return REMOTE.test(remote) && isBranch(branch) ? { family: "git.push", remote, branch, upstream } : undefined;
}

/** The command `argv` is, when a grammar knows every token of it; `undefined` otherwise. */
export function parseArgv(argv: readonly string[]): ParsedCommand | undefined {
  const [program, ...args] = argv;
  if (program === undefined) return undefined;
  if (JKB_PROGRAM.test(program)) return parseJkb(args);
  if (GIT_PROGRAM.test(program)) return parseGit(args);
  return undefined;
}

// ---- the words -------------------------------------------------------------------------------

/** How much of a passage the summary quotes. */
export const QUOTE_START_CHARS = 48;

/** The first words of a passage, on one line, escaped: what "Approve "<quote start>"" quotes. */
export function quoteStart(text: string, max = QUOTE_START_CHARS): string {
  const line = text.replace(/\s+/g, " ").replace(/^#+ /, "").trim();
  const chars = [...line];
  if (chars.length <= max) return escapeArg(line);
  // Cut at the last word boundary inside `max`, unless that loses more than half of it.
  const head = chars.slice(0, max + 1).join("");
  const space = head.lastIndexOf(" ");
  const cut = space > max / 2 ? head.slice(0, space) : chars.slice(0, max).join("");
  return escapeArg(`${cut.trimEnd()}…`);
}

function spanOf(facts: ArgvFacts, uid: string): ExecSpanRef | undefined {
  return facts.description?.spans.find((s) => s.uid === uid);
}

function taskOf(facts: ArgvFacts, uid: string): ExecTaskRef | undefined {
  return facts.description?.tasks.find((t) => t.uid === uid);
}

/** A task as the summary names it: its title, else its uid; escaped either way. */
function taskName(facts: ArgvFacts, uid: string): string {
  return escapeArg(taskOf(facts, uid)?.title ?? uid);
}

/** Where `event` takes `task` from its phase now, by its own graph; `undefined` when that is not known. */
function firedTo(facts: ArgvFacts, task: string, event: string, from: string | null): string | undefined {
  if (from === null) return undefined;
  const g = facts.graphs?.get(task);
  if (g === undefined) return undefined;
  const row = g.workflow.transitions.find((t) => t.from === from && t.event === event);
  return row?.to ?? undefined;
}

/** The peek of an approval: the passage at the request's version, against now. */
export function approvalPeek(span: ExecSpanRef, base: string): ApprovalPeek {
  const then = span.at.find((v) => v.version === base);
  const text = then === undefined ? null : then.text;
  return {
    design: span.design,
    designTitle: span.design_title,
    span: span.uid,
    text,
    changedSince: text === null || text !== span.text || !span.anchored,
    alreadyApproved: span.state !== "PROPOSED",
    state: span.state,
  };
}

/** `parsed` in the operator's words, naming what `facts` resolved. */
export function summarize(parsed: ParsedCommand, facts: ArgvFacts = {}): ArgvSummary {
  switch (parsed.family) {
    case "design.approve": {
      const span = spanOf(facts, parsed.span);
      if (span === undefined) return { command: parsed, text: `Approve ${escapeArg(parsed.span)}` };
      const peek = approvalPeek(span, parsed.base);
      const words = peek.text ?? span.text;
      return {
        command: parsed,
        text: `Approve "${quoteStart(words)}" in ${escapeArg(span.design_title)}`,
        jump: { kind: "span", design: span.design, span: span.uid },
        peek,
      };
    }
    case "task.fire": {
      const from = taskOf(facts, parsed.task)?.phase ?? null;
      const to = parsed.to ?? firedTo(facts, parsed.task, parsed.event, from);
      const move =
        from !== null && to !== undefined
          ? `${escapeArg(from)} → ${escapeArg(to)}${parsed.event === "override" ? " (override)" : ""}`
          : escapeArg(parsed.event);
      return { command: parsed, text: `${taskName(facts, parsed.task)}: ${move}`, jump: { kind: "task", task: parsed.task } };
    }
    case "task.status": {
      const from = taskOf(facts, parsed.task)?.status ?? null;
      const move = from === null ? `status → ${parsed.status}` : `${escapeArg(from)} → ${parsed.status}`;
      return { command: parsed, text: `${taskName(facts, parsed.task)}: ${move}`, jump: { kind: "task", task: parsed.task } };
    }
    case "task.land":
      return { command: parsed, text: `Land ${taskName(facts, parsed.task)}`, jump: { kind: "task", task: parsed.task } };
    case "task.landed":
      return { command: parsed, text: `Record ${parsed.branch} as landed onto ${parsed.onto}` };
    case "git.push":
      return { command: parsed, text: `Push ${parsed.branch} → ${parsed.remote}${parsed.upstream ? " (set upstream)" : ""}` };
  }
}

/**
 * A run request's argv in the operator's words, or `undefined` when a grammar does not know every
 * token of it (the card then shows the argv itself).
 */
export function describeArgv(argv: readonly string[], facts: ArgvFacts = {}): ArgvSummary | undefined {
  const parsed = parseArgv(argv);
  return parsed === undefined ? undefined : summarize(parsed, facts);
}

/** The task uids a parsed command fires a workflow event on: whose graphs a summary needs. */
export function graphsNeeded(parsed: ParsedCommand | undefined): readonly string[] {
  return parsed?.family === "task.fire" && parsed.to === undefined ? [parsed.task] : [];
}
