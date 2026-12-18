//! *Onboard* on a repository (the repo-onboarding design): the run request that sets the repository up
//! on the host, and the drafting session the app starts for it.
//
// Pure, so the requests and the script are pinned by tests. The prompt is never assembled here: the
// script asks `jkb onboard prompt` for it in the repository's own directory, as every launch asks
// the CLI (D53.5). Everything that varies is a positional parameter, never spliced into a script.

import { onboardOps, type OpRequest, type OpResponse, type Outcome } from "@jkb/core";

import type { TerminalRoots, TerminalSpec } from "../../../shared/terminal";
import { FULLSCREEN_CLAUDE, repoDir, titled } from "../design/launch";

/**
 * The drafting session: build the prompt (`jkb onboard prompt`, in the repository's directory), record
 * the session under the design it works (`$1`), then become Claude with session id `$2`. `$3` is the
 * record's title. A refusal of either `jkb` stops the script before Claude starts, its message left on
 * the terminal.
 */
export const ONBOARD_SCRIPT =
  'set -euo pipefail; p=$(jkb onboard prompt .); ' +
  'jkb design prompt record "$1" --session "$2" --launch new --subject "" --title "$3" >/dev/null; ' +
  `${FULLSCREEN_CLAUDE}; exec claude --session-id "$2" "$p"`;

/** The terminal the drafting session runs in: the container, in the repository's directory. */
export function onboardSpec(repo: string, design: string, roots: TerminalRoots, sessionUuid: string): TerminalSpec {
  const title = titled("Onboard", repo);
  return {
    target: "container",
    cwd: repoDir(roots, repo),
    argv: ["/bin/bash", "-lc", ONBOARD_SCRIPT, "claude", design, sessionUuid, title],
    title,
    sessionUuid,
  };
}

/**
 * The run request that sets `repo` up: `jkb onboard <repo> --apply`, on the host, from the repos
 * folder. A request, not a run: the operator reads the command in Requests and runs it there, as
 * `jkb mount` is run — it binds a host directory, which nothing in the container may do.
 */
export function setupRequest(repo: string, hostRepos: string): OpRequest {
  return {
    op: "exec.request",
    target: "host",
    dir: hostRepos,
    dir_side: "host",
    argv: ["jkb", "onboard", repo, "--apply"],
    reason: `Set ${repo} up for jkb: its namespace, a read-only mount of its README and docs, and its triage step. Nothing in the repository is written; only a task file named with --tasks gets an ^id appended to its lines, once.`,
  };
}

/**
 * Register the session the app is about to start as a designer of `repo`'s designs, before its
 * terminal opens. Answers why it failed, or `undefined`: a launch whose registration failed must not
 * start, or its session would act as the container's coordinator.
 */
export async function registerRepoDesigner(
  op: (request: OpRequest) => Promise<Outcome<OpResponse>>,
  sessionUuid: string,
  repo: string,
): Promise<string | undefined> {
  const answer = await op(onboardOps.repoDesigner(sessionUuid, repo));
  return answer.ok ? undefined : `The session was not started: registering it as ${repo}'s designer failed (${answer.error.message}).`;
}
