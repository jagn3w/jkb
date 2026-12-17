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
 * What about the container needs the operator:
 * - `docker`: the docker daemon is not reachable, so no container runs;
 * - `missing`: there is no container;
 * - `stopped`: the container exists but is not running (exited, created, paused…);
 * - `verify`: the last Verify that ran to its end failed.
 */
export type ContainerNeed = "docker" | "missing" | "stopped" | "verify";

/**
 * What needs the operator now, or `undefined` when nothing does. `status` is the last `--status` read
 * (`undefined` when none has been, or it could not be: not knowing is not a need, and the section
 * says why it could not read it). `runs` are the action runs, newest first. A container that does not
 * run comes before a failed verify: it is the one to act on first.
 */
export function containerNeed(status: ContainerStatus | undefined, runs: readonly ContainerRunView[]): ContainerNeed | undefined {
  if (status !== undefined) {
    if (status.docker === "unreachable") return "docker";
    if (status.container === null) return "missing";
    if (status.container.state !== "running") return "stopped";
  }
  return verifyFailed(runs) ? "verify" : undefined;
}

/**
 * Whether the newest Verify that has ended failed: a non-zero exit, or ended by a signal. One the
 * operator stopped, or that did not start, checked nothing, so it says nothing either way; a Verify
 * still running leaves the last answer standing until it ends.
 */
function verifyFailed(runs: readonly ContainerRunView[]): boolean {
  const last = runs.find((r) => r.action === "verify" && r.endedAt !== null);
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
