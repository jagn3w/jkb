//! *Re-rank* as a terminal spec: a Claude session in the container started with the prompt
//! `queue.prompt` built — the text `jkb queue prompt` prints. Claude reads the queue and submits a
//! proposal with `jkb queue propose`; the operator accepts it in the Queue tab. Nothing is ranked
//! until the operator clicks, and nothing is accepted without them.
//
// Pure, so the command it runs is pinned by a test. The prompt is never assembled here, and the
// session id and the prompt are positional parameters, never spliced into the script.

import type { TerminalRoots, TerminalSpec } from "../../../shared/terminal";
import { FULLSCREEN_CLAUDE, repoDir, titled } from "../design/launch";

/** Become Claude with the prompt: `$1` the session uuid, `$2` the prompt. */
export const RERANK_SCRIPT = `set -euo pipefail; ${FULLSCREEN_CLAUDE}; exec claude --session-id "$1" "$2"`;

/**
 * The terminal *Re-rank* opens: Claude in the queue's repo (the repos folder for the global queue),
 * with the ranking prompt.
 */
export function rerankSpec(prompt: string, repo: string | null, roots: TerminalRoots, sessionUuid: string): TerminalSpec {
  const title = titled("Re-rank", repo ?? "every repository");
  return {
    target: "container",
    cwd: repo === null ? roots.containerRepos : repoDir(roots, repo),
    argv: ["/bin/bash", "-lc", RERANK_SCRIPT, "claude", sessionUuid, prompt],
    title,
    sessionUuid,
  };
}
