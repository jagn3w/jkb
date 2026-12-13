//! *Ask a session…* (the Code tab design, "Ask a session about a selection"): selected text, in Code
//! or in a design's document, sent to a Claude session with a question.
//
// The message is the operator's own words, so it goes in as the operator typing: into a running
// session's terminal as one prompt, or as a new session's first prompt. It never goes through the
// run-request inbox, which carries jkb's results to a session, not the operator's words. It carries
// the reference first (the file, its lines and the commit, or the design, its version), then the
// selected text, then the question.
//
// Pure (no React, no DOM, no bridge), so every rule is pinned by tests.

import type { NotifyRecord } from "@jkb/core";

import { FULLSCREEN_CLAUDE, titled } from "../design/launch";
import type { TerminalEntry } from "../terminal/state";
import type { TerminalSpec } from "../../../shared/terminal";

/**
 * The most a message may hold, in UTF-16 units. A new session takes it as one argument (main takes
 * at most 64 KiB of arguments), and a running one reads it as one paste; past this the selection is
 * too long to ask about, and the operator is told to select less rather than have it cut.
 */
export const ASK_MAX_CHARS = 32_000;

/**
 * How long after the pasted message its Enter is typed. Claude Code reads a paste as one piece of
 * text; the Enter is a key of its own, sent once the paste has arrived, as a person's would be.
 */
export const ENTER_DELAY_MS = 150;

/** The glyph *Ask a session…* carries beside a selection, in Code and in the Design document alike. */
export const ASK_GLYPH = "➜";

/** What the selection is in: a file of a checkout, or a design's text. */
export type AskReference =
  | {
      readonly kind: "code";
      /** The checkout's directory, as a session in the container sees it. */
      readonly dir: string;
      /** The file, relative to the checkout. */
      readonly path: string;
      /** The selection's first and last lines, 1-based. */
      readonly fromLine: number;
      readonly toLine: number;
      /**
       * `now`: the file as it is in the checkout, whose HEAD is `commit`. `base`: the diff's base side,
       * the file at `commit`.
       */
      readonly side: "now" | "base";
      /** `undefined` when it is not known (a folder that is not a repository, say). */
      readonly commit: string | undefined;
    }
  | {
      readonly kind: "design";
      readonly uid: string;
      readonly title: string;
      /** The version whose text the selection was made in (`jkb design cat` prints the same token). */
      readonly version: string;
    };

/** A document as `selectedLines` reads it: CodeMirror's `Text`. */
export interface Lines {
  lineAt(pos: number): { readonly number: number; readonly from: number };
}

/**
 * The lines a selection `from`..`to` covers, 1-based. A selection ending at the start of a line (a
 * whole line picked by dragging down to the next) does not take that line.
 */
export function selectedLines(doc: Lines, from: number, to: number): { readonly fromLine: number; readonly toLine: number } {
  const [a, b] = from <= to ? [from, to] : [to, from];
  const first = doc.lineAt(a).number;
  const end = doc.lineAt(b);
  const last = b > a && end.from === b && end.number > first ? end.number - 1 : end.number;
  return { fromLine: first, toLine: last };
}

/** The selection's lines as a reference names them: `line 4`, or `lines 4–9`. */
export function linesWords(fromLine: number, toLine: number): string {
  return fromLine === toLine ? `line ${fromLine}` : `lines ${fromLine}–${toLine}`;
}

/** The reference, in one sentence, as the message's first line. */
export function referenceWords(ref: AskReference): string {
  if (ref.kind === "design") return `In the design "${ref.title}" (${ref.uid}), at version ${ref.version}, this passage`;
  const lines = linesWords(ref.fromLine, ref.toLine);
  if (ref.side === "base") {
    return ref.commit === undefined
      ? `In ${ref.path}, ${lines} at the diff's base, in the checkout ${ref.dir}`
      : `In ${ref.path}, ${lines} at commit ${ref.commit} (the diff's base), in the checkout ${ref.dir}`;
  }
  return ref.commit === undefined
    ? `In ${ref.path}, ${lines} as the file is now, in ${ref.dir}`
    : `In ${ref.path}, ${lines} as the file is now in the checkout ${ref.dir}, at commit ${ref.commit}`;
}

/** A short name for what is asked about: the file and its lines, or the design. Titles a new session. */
export function referenceName(ref: AskReference): string {
  if (ref.kind === "design") return ref.title;
  return `${ref.path}:${ref.fromLine === ref.toLine ? ref.fromLine : `${ref.fromLine}-${ref.toLine}`}`;
}

/**
 * `text` with nothing in it that a terminal would read as a key: every control character but a
 * newline and a tab goes (an escape could close the paste early and type the rest as keys), and
 * `\r\n` or a lone `\r` is a newline. The selection is a file's bytes, which an agent may have
 * written; the operator asks about the words, never sends keys.
 */
export function cleanText(text: string): string {
  return text.replace(/\r\n?/g, "\n").replace(/[\u0000-\u0008\u000b-\u001f\u007f-\u009f]/g, "");
}

/** A fence longer than any run of backticks in `text`, so the selection can never close it. */
export function fenceFor(text: string): string {
  let longest = 0;
  for (const run of text.match(/`+/g) ?? []) longest = Math.max(longest, run.length);
  return "`".repeat(Math.max(3, longest + 1));
}

/**
 * The message: the reference, the selected text fenced, then the question. `undefined` with why,
 * when there is no selection, no question, or the whole is too long.
 */
export function askMessage(
  ref: AskReference,
  selection: string,
  question: string,
): { readonly ok: true; readonly message: string } | { readonly ok: false; readonly why: string } {
  const text = cleanText(selection).replace(/\n+$/, "");
  const asked = cleanText(question).trim();
  if (text.trim() === "") return { ok: false, why: "Nothing is selected." };
  if (asked === "") return { ok: false, why: "Write the question first." };
  const fence = fenceFor(text);
  const message = `${referenceWords(ref)}:\n\n${fence}\n${text}\n${fence}\n\n${asked}`;
  if (message.length > ASK_MAX_CHARS) {
    return { ok: false, why: `The selection is too long to ask about (${message.length} characters, at most ${ASK_MAX_CHARS}): select less.` };
  }
  return { ok: true, message };
}

/** How a running session stands for an ask: at its prompt, asking to use a tool, or not known. */
export type AskWaiting = { readonly kind: "prompt" } | { readonly kind: "permission"; readonly tool: string } | { readonly kind: "unknown" };

/** A session the app is running that a question can be typed into. */
export interface AskTarget {
  /** Its terminal. */
  readonly key: number;
  readonly session: string;
  readonly title: string;
  readonly waiting: AskWaiting;
}

/**
 * The sessions this app is running that can be asked: each terminal of the Sessions pane running a
 * Claude session (it names one), whose program is running. A terminal still starting is left out: what
 * is typed before Claude reads its input would be lost or read by the shell. How each stands comes
 * from its notification, when it has one.
 */
export function askTargets(entries: readonly TerminalEntry[], records: readonly NotifyRecord[]): AskTarget[] {
  const bySession = new Map(records.map((r) => [r.session, r]));
  return entries.flatMap((e): AskTarget[] => {
    const session = e.spec.sessionUuid;
    if (e.placement !== "pane" || session === undefined || e.status.kind !== "running") return [];
    const record = bySession.get(session);
    const waiting: AskWaiting =
      record?.state === "awaiting_user"
        ? { kind: "prompt" }
        : record?.state === "awaiting_tool"
          ? { kind: "permission", tool: record.tool === "" ? "a tool" : record.tool }
          : { kind: "unknown" };
    return [{ key: e.key, session, title: e.spec.title, waiting }];
  });
}

/**
 * Why `target` cannot be asked now, or `undefined` when it can. A session asking to use a tool has a
 * choice on its screen, and the Enter that ends the question would answer it: the operator answers
 * that first.
 */
export function askBlocked(target: AskTarget): string | undefined {
  return target.waiting.kind === "permission"
    ? `It is asking you to allow ${target.waiting.tool}: answer that in its terminal first, or ask another session.`
    : undefined;
}

/**
 * What the app says once the question is typed in, instead of waiting for an answer. A session at its
 * prompt reads it now; one in the middle of a turn reads it when the turn ends, as Claude Code does
 * with anything typed then.
 */
export function sentWords(target: Pick<AskTarget, "title" | "waiting">): string {
  return target.waiting.kind === "prompt"
    ? `Typed into ${target.title}. It was waiting at its prompt, so it reads your question now.`
    : `Typed into ${target.title}. If it is in the middle of a turn, it reads your question when that turn ends.`;
}

/**
 * Start Claude with the message as its first prompt: `$1` the session uuid, `$2` the message. Both are
 * positional parameters, never spliced into the script.
 */
export const ASK_NEW_SCRIPT = `set -euo pipefail; ${FULLSCREEN_CLAUDE}; exec claude --session-id "$1" "$2"`;

/**
 * A new session asked `message`, in the Sessions pane: in the container, in `cwd` (the code's checkout,
 * or the design's repository, as the container spells it), with the message as its first prompt.
 * `sessionUuid` is minted by the caller, so the terminal and the session are the same thing to every
 * later lookup.
 */
export function askNewSpec(ref: AskReference, cwd: string, message: string, sessionUuid: string): TerminalSpec {
  const title = titled("Ask", referenceName(ref));
  return {
    target: "container",
    cwd,
    argv: ["/bin/bash", "-lc", ASK_NEW_SCRIPT, "claude", sessionUuid, message],
    title,
    sessionUuid,
  };
}

/** The terminal a question is typed into, as `typeQuestion` needs it. */
export interface Keyboard {
  /** Its program's id now; `undefined` once nothing runs. */
  id(): number | undefined;
  /** Whether its program asked for bracketed paste: Claude Code at its input does. */
  bracketed(): boolean;
  /** Type `data` as keys into the program `id`, if it still runs there. */
  keys(id: number, data: string): void;
  /** Run `fn` after `ms`. */
  later(fn: () => void, ms: number): void;
}

/**
 * `text` as a terminal pastes it to a program that asked for bracketed paste (xterm's own spelling):
 * line ends as the Return a terminal sends, between the start and end markers. `text` must already be
 * clean (`cleanText`), so nothing in it can end the paste early.
 */
export function bracketedPaste(text: string): string {
  return `\x1b[200~${text.replace(/\r?\n/g, "\r")}\x1b[201~`;
}

/**
 * Type `message` into a running session as one prompt: pasted whole, then Enter. A program that has
 * not asked for bracketed paste is not at Claude Code's input (it would read each line as its own
 * Enter), so nothing is typed. The paste and the Enter go only to the program that was asked.
 */
export function typeQuestion(keyboard: Keyboard, message: string): { readonly ok: true } | { readonly ok: false; readonly why: string } {
  const id = keyboard.id();
  if (id === undefined) return { ok: false, why: "Its terminal is not running." };
  if (!keyboard.bracketed()) {
    return { ok: false, why: "It is not reading a prompt now (its program has not asked for pasted text), so nothing was typed." };
  }
  keyboard.keys(id, bracketedPaste(cleanText(message)));
  keyboard.later(() => {
    if (keyboard.id() === id) keyboard.keys(id, "\r");
  }, ENTER_DELAY_MS);
  return { ok: true };
}
