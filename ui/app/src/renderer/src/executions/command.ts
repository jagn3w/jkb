//! How a run request is shown in a session's side panel (the Sessions tab design, "A request is shown
//! by its command"), kept apart from React so it is tested without a window: the command line, the
//! directory's tail, a history row's exit code and duration.

import { durationText, execExitCode, outcomeText, showArg, type ArgvSummary, type ExecView } from "@jkb/core";

/** The longest command line a card shows before it is ellipsized. */
export const COMMAND_CHARS = 160;

/**
 * A request's command in one line: the summary when the parser understood every argument, else the
 * argv, each argument as the queue shows it (`showArg`: escaped, non-ASCII spelt out), ellipsized.
 * `…` is non-ASCII, so it is never part of shown argument text.
 */
export function commandLine(argv: readonly string[], summary: ArgvSummary | undefined, max = COMMAND_CHARS): string {
  if (summary !== undefined) return summary.text;
  const line = argv.map((a) => showArg(a).text).join(" ");
  return line.length > max ? `${line.slice(0, max)}…` : line;
}

/** The last two segments of a request's directory, escaped as an argument is. */
export function dirTailShown(dir: string): string {
  const parts = dir.split("/").filter((p) => p !== "");
  // `…` is added after escaping: it is non-ASCII, so it is never part of shown text.
  return parts.length <= 2 ? showArg(dir).text : `…/${showArg(parts.slice(-2).join("/")).text}`;
}

/** How long a run took, or has been running; `undefined` when it never started. */
export function runDuration(v: Pick<ExecView, "started_at" | "ended_at">, now: number): string | undefined {
  if (v.started_at === undefined) return undefined;
  return durationText(Math.max(0, (v.ended_at ?? now) - v.started_at));
}

/**
 * A history row's status: the exit code a run ended with (`alert` when it is not 0), or the outcome
 * of a request that never ran to an exit of its own (declined, refused, expired).
 */
export function historyStatus(v: Pick<ExecView, "state" | "outcome" | "exit_status" | "refuse_reason" | "expire_reason">): {
  readonly text: string;
  readonly alert: boolean;
} {
  if (v.state === "finished" && v.outcome === "exited") {
    const code = execExitCode(v) ?? 1;
    return { text: `exit ${code}`, alert: code !== 0 };
  }
  if (v.state === "finished") return { text: outcomeText(v), alert: true };
  return { text: outcomeText(v), alert: false };
}
