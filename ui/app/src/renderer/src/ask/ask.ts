//! *Ask a session…* (the Code tab design, "Ask a session about a selection"): selected text, in Code
//! or in a design's document, sent to a Claude session with a question.
//
// The message is the operator's own words, so it goes in as the operator typing: pasted into a running
// session's input as one prompt, which the operator sends with their own Enter in its terminal, or as
// a new session's first prompt. The app never presses Enter in a running session: Claude Code may be
// showing a choice (a permission prompt, a question of its own) where an Enter picks an answer the
// operator never saw, and nothing the app can read tells every such choice apart from its input
// (operator decision, 2026-12-13, after two review rounds of guards that each missed one).
//
// It never goes through the run-request inbox, which carries jkb's results to a session, not the
// operator's words. It carries the reference first (the file, its lines and the commit, or the design, its version), then the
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

/** A word's character: a letter, a digit or an underscore, in any script. */
const WORD = /^[\p{L}\p{N}_]$/u;

/** The character (a whole code point) ending at `i`, or `""` at the text's start. */
function charBefore(text: string, i: number): string {
  if (i <= 0) return "";
  const lo = text.charCodeAt(i - 1);
  return i >= 2 && lo >= 0xdc00 && lo <= 0xdfff ? text.slice(i - 2, i) : text.slice(i - 1, i);
}

/** The character (a whole code point) starting at `i`, or `""` at the text's end. */
function charAt(text: string, i: number): string {
  const c = text.codePointAt(i);
  return c === undefined ? "" : String.fromCodePoint(c);
}

const isWord = (c: string): boolean => WORD.test(c);

/**
 * A selection `from`..`to` of `text` widened to whole words: an end that falls inside a word (a word
 * character on both sides of it) moves out to that word's edge. Whitespace and punctuation stop it, so
 * a selection already on word boundaries is unchanged. Either order of `from` and `to` is taken; the
 * answer is ordered. A design's passage is quoted this way, so the dialog, the quote and the message
 * all hold whole words, and what the session receives is exactly what the dialog shows.
 */
export function wholeWords(text: string, from: number, to: number): { readonly from: number; readonly to: number } {
  let [a, b] = from <= to ? [from, to] : [to, from];
  a = Math.max(0, Math.min(a, text.length));
  b = Math.max(0, Math.min(b, text.length));
  if (isWord(charBefore(text, a)) && isWord(charAt(text, a))) {
    while (isWord(charBefore(text, a))) a -= charBefore(text, a).length;
  }
  if (isWord(charBefore(text, b)) && isWord(charAt(text, b))) {
    while (isWord(charAt(text, b))) b += charAt(text, b).length;
  }
  return { from: a, to: b };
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

/** A session the app is running that a question can be typed into. */
export interface AskTarget {
  /** Its terminal. */
  readonly key: number;
  readonly session: string;
  readonly title: string;
  /** Where its terminal runs, as the container spells it: the checkout its session works in. */
  readonly cwd: string;
}

/**
 * The sessions this app is running that can be asked: each terminal of the Sessions pane running a
 * Claude session (it names one), whose program is running. A terminal still starting is left out: what
 * is typed before Claude reads its input would be lost or read by the shell.
 */
export function askTargets(entries: readonly TerminalEntry[]): AskTarget[] {
  return entries.flatMap((e): AskTarget[] => {
    const session = e.spec.sessionUuid;
    if (e.placement !== "pane" || session === undefined || e.status.kind !== "running") return [];
    return [{ key: e.key, session, title: e.spec.title, cwd: e.spec.cwd }];
  });
}

/**
 * Why `session` is not typed into now, by its latest notification, or `undefined`. A courtesy, not a
 * guard (the app presses no Enter, so a paste answers nothing): a session asking to allow a tool has
 * that question up, and the operator answers it before asking another. Read through a getter at the
 * paste (`typeQuestion`'s `blocked`), not once at the click.
 */
export function notifyBlocked(session: string, records: readonly NotifyRecord[]): string | undefined {
  const record = records.find((r) => r.session === session);
  return record?.state === "awaiting_tool"
    ? `It is asking you to allow ${record.tool === "" ? "a tool" : record.tool}: answer that in its terminal first, or ask another session.`
    : undefined;
}

/**
 * What the dialog says before a running session is asked: the question is typed into its input and
 * waits there for the operator's own Enter, in its terminal, which the app switches to.
 */
export const TYPED_WAITS =
  "Your question is typed into the session's input, and the app switches to its terminal: press Enter there to send it. A session in the middle of a turn reads it when that turn ends.";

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
 * Type `message` into a running session's input as one paste, and nothing else: no Enter, ever. The
 * operator sends it with their own Enter in the session's terminal. Nothing is typed into a program
 * that has not asked for bracketed paste (it is not at Claude Code's input, and would read each line
 * as its own Enter), nor while `blocked` (the latest notifications, `notifyBlocked`) says why not.
 */
export function typeQuestion(
  keyboard: Keyboard,
  message: string,
  blocked: () => string | undefined,
): { readonly ok: true; readonly id: number } | { readonly ok: false; readonly why: string } {
  const id = keyboard.id();
  if (id === undefined) return { ok: false, why: "Its terminal is not running." };
  if (!keyboard.bracketed()) {
    return { ok: false, why: "It is not reading a prompt now (its program has not asked for pasted text), so nothing was typed." };
  }
  const why = blocked();
  if (why !== undefined) return { ok: false, why: `${why} Nothing was typed.` };
  keyboard.keys(id, bracketedPaste(cleanText(message)));
  return { ok: true, id };
}

/**
 * Ask a running session: its terminal's keyboard takes the question as one paste (`typeQuestion`),
 * then `show` brings that terminal forward, focused, so the operator reads what was typed and presses
 * Enter there. Nothing is shown when nothing was typed.
 */
export function askRunning(
  target: AskTarget,
  keyboard: Keyboard,
  message: string,
  blocked: () => string | undefined,
  show: (key: number) => void,
): { readonly ok: true } | { readonly ok: false; readonly why: string } {
  const typed = typeQuestion(keyboard, message, blocked);
  if (!typed.ok) return typed;
  show(target.key);
  return { ok: true };
}
