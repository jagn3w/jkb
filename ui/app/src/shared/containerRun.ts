//! A Container tab action run headless, as main and the renderer both see it (the integrated terminal
//! design, "The drawer is gone: shells have their own tab, and Container actions run headless"): its
//! status row, and its output followed without a terminal.
//
// Pure (no Node, no DOM), so the row's words and the following rule are tested directly.

import type { ContainerAction } from "@jkb/core";

/** One action's run, as its status row shows it. */
export interface ContainerRunView {
  /** Main's id for the run, unique while the app runs. */
  readonly id: number;
  readonly action: ContainerAction;
  /** The action's button label. */
  readonly label: string;
  /** Unix ms. */
  readonly startedAt: number;
  /** Unix ms; `null` while it runs. */
  readonly endedAt: number | null;
  /** Its exit; `null` while it runs, or when it did not start. */
  readonly exitCode: number | null;
  readonly signal: number | null;
  /** Why it did not start; `null` when it did. */
  readonly error: string | null;
  /** *Stop* was pressed: it is being, or was, stopped. */
  readonly stopped: boolean;
}

/**
 * Main's word about the runs:
 * - `run`: a run started, or ended (its whole row, as it now stands);
 * - `output`: more of a run's output, `from` being how many characters of it came before.
 */
export type ContainerRunEvent =
  | { readonly kind: "run"; readonly run: ContainerRunView }
  | { readonly kind: "output"; readonly id: number; readonly from: number; readonly data: string };

/** A run's output as main keeps it: its last `OUTPUT_MAX` characters, and how many came in all. */
export interface ContainerOutput {
  readonly text: string;
  /** How many characters the run has written, the dropped head included. */
  readonly end: number;
  /** The head was dropped: `text` is only the tail. */
  readonly truncated: boolean;
}

/** How much of a run's output main keeps: the tail, as a run request's row does. */
export const OUTPUT_MAX = 256 * 1024;

/** `output` with `data` (written from character `from` on) appended, keeping the last `OUTPUT_MAX`. */
export function appendOutput(output: ContainerOutput, from: number, data: string): ContainerOutput {
  // What the snapshot already holds is not added twice: an event sent before the snapshot was read
  // arrives after it.
  const fresh = from >= output.end ? data : data.slice(output.end - from);
  if (fresh === "" && from + data.length <= output.end) return output;
  const joined = output.text + fresh;
  const over = joined.length - OUTPUT_MAX;
  return {
    text: over > 0 ? joined.slice(over) : joined,
    end: Math.max(output.end, from + data.length),
    truncated: output.truncated || over > 0,
  };
}

export const NO_OUTPUT: ContainerOutput = { text: "", end: 0, truncated: false };

/**
 * A run's output as *Output* reads it, with no terminal to draw it: colour and cursor sequences
 * dropped, and each line as a terminal would leave it after its carriage returns (a progress bar
 * redrawn in place is its last state, not every frame).
 */
export function plainOutput(text: string): string {
  return text
    .replace(/\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g, "")
    .replace(/\x1b\[[0-?]*[ -/]*[@-~]/g, "")
    .replace(/\x1b[@-Z\\-_]/g, "")
    .split("\n")
    .map((line) => {
      const parts = line.replace(/\r+$/, "").split("\r");
      return parts[parts.length - 1] ?? "";
    })
    .join("\n");
}

/** A duration as a status row says it: "45s", "3m 05s", "1h 02m". */
export function duration(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${String(s % 60).padStart(2, "0")}s`;
  return `${Math.floor(m / 60)}h ${String(m % 60).padStart(2, "0")}m`;
}

/** A run's status row: what it is doing or how it ended, and whether that is a failure. */
export interface RunRow {
  readonly state: "running" | "ok" | "failed";
  readonly text: string;
}

export function runRow(run: ContainerRunView, now: number): RunRow {
  if (run.error !== null) return { state: "failed", text: `did not start: ${run.error}` };
  if (run.endedAt === null) return { state: "running", text: `${run.stopped ? "stopping" : "running"} · ${duration(now - run.startedAt)}` };
  const took = duration(run.endedAt - run.startedAt);
  if (run.stopped) return { state: "failed", text: `stopped · ${took}` };
  if (run.signal !== null) return { state: "failed", text: `ended by signal ${run.signal} · ${took}` };
  return { state: run.exitCode === 0 ? "ok" : "failed", text: `exit ${run.exitCode ?? "?"} · ${took}` };
}
