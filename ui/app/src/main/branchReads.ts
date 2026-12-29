//! The Work tab's staging-branch facts, read in main (the Work tab design, "Repository facts").
//
// What a branch's state is — where it exists, how far ahead of trunk, merged and by what evidence, its
// pull request — is the repository's and GitHub's to say, so it is read by the host `jkb` (`jkb code
// branches`), never by a raw `git` here: a repository under the repos mount is writable from the
// container, and its config and hooks are not something a host process may run. The read is held to
// the repos directory (`--within`), as every `jkb code` read is.
//
// TWO CACHES, so a redraw costs nothing:
// - **the git facts**, keyed by the refs they depend on: each asked branch's local and `origin/` ref
//   files, trunk's, `origin/HEAD`, and `packed-refs`' identity. Refs are read from the files the way
//   `gitPlace.ts` reads `HEAD` — a few bytes each, never followed out by a final link, never sent
//   anywhere — so a redraw caused by a database write spawns nothing unless a ref moved. Refresh
//   re-reads regardless.
// - **the pull requests**, at most once per branch per five minutes (`PR_EVERY_MS`), Refresh
//   included: GitHub is asked only for the branches due, in their own read, and the rest keep their
//   last answer.

import { constants, closeSync, fstatSync, openSync, readSync, statSync } from "node:fs";
import { join, posix } from "node:path";

import { DEFAULT_TRUNKS, parseBranchesOutput, type BranchesAnswer, type BranchFacts, type BranchPr } from "@jkb/core";

import { hostPathOf, type TerminalResult, type TerminalRoots } from "../shared/terminal";
import { HOST_JKB_IN_HOME, hostJkbOk } from "./execRun";
import { gitDirs } from "./gitPlace";
import type { RunFile } from "./update";

/** How long `jkb code branches` may take. */
export const BRANCHES_TIMEOUT_MS = 60_000;

/** How often one branch's pull request may be asked of GitHub. */
export const PR_EVERY_MS = 5 * 60_000;

/** The most branches one read asks about (`jkb code branches`' own bound). */
export const MAX_BRANCHES = 64;


/** A branch name this read passes on: what `describeArgv`'s `isBranch` takes, so never a flag or a path that climbs. */
export function isBranchName(s: unknown): s is string {
  return (
    typeof s === "string" &&
    s.length <= 255 &&
    /^[A-Za-z0-9][A-Za-z0-9._/-]*$/.test(s) &&
    !s.includes("..") &&
    !s.includes("//") &&
    !/[/.]$/.test(s) &&
    !s.endsWith(".lock")
  );
}

/** What the cache reads of the refs; the real filesystem by default, a stand-in in tests. */
export interface RefFs {
  /** At most `max` bytes of a regular file, not following a final link and never blocking; `undefined` when absent. */
  read(path: string, max: number): string | undefined;
  /** A file's identity (size, mtime, inode), or `undefined` when absent. */
  stamp(path: string): string | undefined;
}

export const machineRefFs: RefFs = {
  read(path, max) {
    let fd: number | undefined;
    try {
      fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
      if (!fstatSync(fd).isFile()) return undefined;
      const buf = Buffer.alloc(max);
      const n = readSync(fd, buf, 0, max, 0);
      return buf.subarray(0, n).toString("utf8");
    } catch {
      return undefined;
    } finally {
      if (fd !== undefined) closeSync(fd);
    }
  },
  stamp(path) {
    try {
      const st = statSync(path);
      return `${st.size}:${st.mtimeMs}:${st.ino}`;
    } catch {
      return undefined;
    }
  },
};

/**
 * The cache key of `branches` in the repository whose common git directory is `common`: every ref
 * file the answer depends on, read as it stands now. Two reads with the same key would answer the
 * same, so the second spawns nothing.
 */
export function refsKey(common: string, branches: readonly string[], fs: RefFs): string {
  const parts: string[] = [];
  const ref = (rel: string): void => {
    parts.push(`${rel}=${(fs.read(posix.join(common, rel), 128) ?? "").trim()}`);
  };
  // Every default trunk's refs too, whichever this repository has: trunk moving changes "merged".
  for (const b of [...new Set([...branches, ...DEFAULT_TRUNKS])].sort()) {
    ref(`refs/heads/${b}`);
    ref(`refs/remotes/origin/${b}`);
  }
  ref("refs/remotes/origin/HEAD");
  parts.push(`packed-refs=${fs.stamp(posix.join(common, "packed-refs")) ?? ""}`);
  return parts.join("\n");
}

/** What main asks of the machine; the host jkb by default, a stand-in in tests. */
export interface BranchesGit {
  read(hostDir: string, within: string, branches: readonly string[], prs: boolean): Promise<BranchesAnswer>;
}

/** `jkb --json code branches` by the host jkb at `home`'s `HOST_JKB_IN_HOME`, run by `run`. */
export function machineBranchesGit(home: string, run: RunFile): BranchesGit {
  const jkb = join(home, HOST_JKB_IN_HOME);
  return {
    async read(hostDir, within, branches, prs) {
      if (!hostJkbOk(jkb)) return { state: "error", message: `no jkb at ${jkb} — scripts/setup.sh installs it` };
      const args = ["--json", "code", "branches", "--dir", hostDir, "--within", within, ...branches.map((b) => `--branch=${b}`), ...(prs ? ["--prs"] : [])];
      const r = await run(jkb, args, BRANCHES_TIMEOUT_MS);
      return parseBranchesOutput(r.code, r.stdout, r.stderr);
    },
  };
}

const bad = <T>(error: string): TerminalResult<T> => ({ ok: false, error });

/**
 * The staging-branch reads the window may ask for: a checkout under the repos directory and the
 * branches to read, each checked here before the host jkb sees it.
 */
export class BranchReads {
  /** The last git answer per repository, and the refs it was read at. */
  private readonly facts = new Map<string, { readonly key: string; readonly answer: BranchesAnswer }>();
  /** Each branch's last pull-request answer, per repository, and when it was asked. */
  private readonly prs = new Map<string, { readonly at: number; readonly pr: BranchPr | null }>();

  constructor(
    private readonly git: BranchesGit,
    private readonly roots: TerminalRoots,
    private readonly fs: RefFs = machineRefFs,
    private readonly now: () => number = Date.now,
  ) {}

  /**
   * The facts of `branches` in the checkout at `dir` (a path under the repos directory, either
   * side's spelling). Spawns only when a ref they depend on moved since the last read, or on
   * `refresh`; asks GitHub only for the branches whose pull request is due.
   */
  async read(dir: unknown, branches: unknown, refresh: unknown): Promise<TerminalResult<BranchesAnswer>> {
    if (!Array.isArray(branches) || branches.length > MAX_BRANCHES || !branches.every(isBranchName)) {
      return bad(`a read names at most ${MAX_BRANCHES} branches, each a plain branch name`);
    }
    const names = [...new Set(branches as string[])].sort();
    const found = gitDirs(dir, this.roots);
    if (!found.ok) return found;
    const root = found.value.place.root;
    const host = hostPathOf(root, this.roots) ?? root;
    const within = this.roots.hostRepos;
    const key = refsKey(found.value.common, names, this.fs);
    const cacheKey = `${found.value.common}\u0000${names.join("\u0000")}`;
    const held = this.facts.get(cacheKey);
    let answer: BranchesAnswer;
    if (refresh !== true && held !== undefined && held.key === key) {
      answer = held.answer;
    } else {
      answer = await this.git.read(host, within, names, false);
      // A failed read is answered once and never kept: the next read asks again, refs moved or not.
      if (answer.state === "error") this.facts.delete(cacheKey);
      else this.facts.set(cacheKey, { key, answer });
    }
    if (answer.state !== "read") return { ok: true, value: answer };
    return { ok: true, value: await this.withPrs(found.value.common, host, within, answer) };
  }

  /** `answer` with each branch's pull request: asked now for the ones due, kept from before for the rest. */
  private async withPrs(common: string, host: string, within: string, answer: Extract<BranchesAnswer, { state: "read" }>): Promise<BranchesAnswer> {
    const now = this.now();
    const prKey = (b: string): string => `${common}\u0000${b}`;
    // Only a pushed branch no merge commit shows merged has a pull request worth asking about.
    const askable = (b: BranchFacts): boolean => b.remote !== null && b.merged.evidence !== "merge_commit";
    const due = answer.branches.filter((b) => askable(b) && !((this.prs.get(prKey(b.name))?.at ?? -Infinity) > now - PR_EVERY_MS)).map((b) => b.name);
    if (due.length > 0) {
      const asked = await this.git.read(host, within, due, true);
      if (asked.state === "read") {
        for (const name of due) this.prs.set(prKey(name), { at: now, pr: asked.branches.find((b) => b.name === name)?.pr ?? null });
      } else {
        // The read itself failed: said for this read alone, and asked again on the next.
        const why = asked.state === "error" ? asked.message : "the checkout is in no repository";
        const failed: BranchPr = { number: null, state: "unknown", reason: why };
        return { ...answer, branches: answer.branches.map((b) => (due.includes(b.name) ? { ...b, pr: failed } : askable(b) ? { ...b, pr: this.prs.get(prKey(b.name))?.pr ?? null } : b)) };
      }
    }
    return {
      ...answer,
      branches: answer.branches.map((b) => (askable(b) ? { ...b, pr: this.prs.get(prKey(b.name))?.pr ?? null } : b)),
    };
  }
}
