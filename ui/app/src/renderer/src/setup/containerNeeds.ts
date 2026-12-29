//! Whether the container needs the operator, and how the Setup tab's dots hear it (the shell design,
//! "A dot when the container needs you"): the container being stopped, or the last verify failing,
//! used to be visible as the Container tab itself. Inside Setup it would be hidden, so the Setup tab
//! and its Container section each carry a dot then.
//
// The rule is pure (no React, no DOM), so it is tested without a window. The Container section is
// the one reader of `run.sh --status` and of the action runs; it reports what it read through
// `ContainerNeedsContext`, and the dots draw that. Nothing is polled for it (D53.1): the section reads
// the status when it mounts, which is when the window opens, and again when an action ends.

import { createContext, useContext } from "react";

import type { ContainerStatus } from "@jkb/core";

import type { ContainerRunView } from "../../../shared/containerRun";

/**
 * What about the container needs the operator, or is under way:
 * - `docker`: the docker daemon is not reachable, so no container runs;
 * - `building`: a Build run of this window is in progress — not a failure, so it is drawn in the
 *   in-progress colour, never the alert one, whatever the container's state while it builds;
 * - `build`: the last Build that ran to its end failed;
 * - `missing`: there is no container;
 * - `stopped`: the container exists but is not running (exited, created, paused…);
 * - `verify`: the last Verify that ran to its end failed.
 */
export type ContainerNeed = "docker" | "building" | "build" | "missing" | "stopped" | "verify";

/**
 * What needs the operator now, or `undefined` when nothing does. `status` is the last `--status` read
 * (`undefined` when none has been, or it could not be: not knowing is not a need, and the section
 * says why it could not read it). `runs` are the action runs, newest first. A build under way comes
 * before what it is fixing (a container that is missing or stopped while it is rebuilt is not
 * broken); a failed build before the missing container it left; a container that does not run before
 * a failed verify: it is the one to act on first.
 */
export function containerNeed(status: ContainerStatus | undefined, runs: readonly ContainerRunView[]): ContainerNeed | undefined {
  if (status?.docker === "unreachable") return "docker";
  if (runs.some((r) => r.action === "build" && r.endedAt === null)) return "building";
  if (failed(runs, "build")) return "build";
  if (status !== undefined) {
    if (status.container === null) return "missing";
    if (status.container.state !== "running") return "stopped";
  }
  return failed(runs, "verify") ? "verify" : undefined;
}

/** Whether a need is work under way rather than a fault: drawn in the in-progress colour. */
export function inProgress(need: ContainerNeed | undefined): boolean {
  return need === "building";
}

/**
 * Whether a need is a run that failed (the last Build or Verify): drawn in failed's red, as every
 * failure is. The others (no Docker, no container, a stopped one) wait on the operator: yellow.
 */
export function failedRun(need: ContainerNeed | undefined): boolean {
  return need === "build" || need === "verify";
}

/**
 * Whether the newest run of `action` that has ended failed: a non-zero exit, or ended by a signal.
 * One the operator stopped, or that did not start, did nothing, so it says nothing either way; one
 * still running leaves the last answer standing until it ends.
 */
function failed(runs: readonly ContainerRunView[], action: "build" | "verify"): boolean {
  const last = runs.find((r) => r.action === action && r.endedAt !== null);
  if (last === undefined || last.error !== null || last.stopped) return false;
  return last.signal !== null || last.exitCode !== 0;
}

/** The container's need as the Container section last reported it, and how it reports it. */
export interface ContainerNeeds {
  readonly need: ContainerNeed | undefined;
  report(need: ContainerNeed | undefined): void;
}

export const ContainerNeedsContext = createContext<ContainerNeeds>({ need: undefined, report: () => undefined });

export function useContainerNeeds(): ContainerNeeds {
  return useContext(ContainerNeedsContext);
}
