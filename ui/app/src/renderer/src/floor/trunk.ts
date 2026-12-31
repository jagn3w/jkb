//! What the repository's own git says of the floor's lanes, joined in by the floor itself so no view
//! that draws it has a read to remember: each lane's state line (ahead of trunk, not pushed, its pull
//! request and CI) and each repository's trunk strip (which staging branches have a pull request into
//! trunk and its state, and how many tasks landed straight onto trunk in the last 24 hours). Read by main through the host
//! jkb (`window.jkb.code.branches`, `jkb code branches --prs`), answered from main's cache unless a ref
//! moved: no new git read. Pure here; `useRepoReads` in `WorkFloor.tsx` asks.

import type { BranchFacts, FloorLane, LandedOnto, RepoFloor } from "@jkb/core";

/** What the repository said of the floor's lanes: their facts and its trunk, or why it could not. */
export type RepoRead = { readonly kind: "reading" } | { readonly kind: "read"; readonly trunk: string | null; readonly facts: ReadonlyMap<string, BranchFacts> } | { readonly kind: "unread"; readonly why: string };

/** The most branches one read names (`jkb code branches`' own bound, `branchReads.ts`). */
export const MAX_READ_BRANCHES = 64;

/** The branches to read for a repository: its lanes' and its retired branches', each once, bounded. */
export function branchesToRead(repo: Pick<RepoFloor, "lanes" | "retired">): readonly string[] {
  return [...new Set([...repo.lanes.map((l) => l.branch), ...repo.retired.map((r) => r.branch)])].sort().slice(0, MAX_READ_BRANCHES);
}

/** The checkout a repository's branches are read in: its main checkout under the repos folder. */
export function repoDir(hostRepos: string, repo: string): string | undefined {
  if (repo === "" || repo.includes("/") || repo === "." || repo === "..") return undefined;
  return `${hostRepos.replace(/\/+$/, "")}/${repo}`;
}

/** One part of a lane's state line: its words, and which explanation goes with them. */
export type StatePart =
  | { readonly kind: "ahead"; readonly words: string }
  | { readonly kind: "unpushed"; readonly words: string }
  | { readonly kind: "pr"; readonly words: string; readonly state: "open" | "merged" | "closed" | "unknown" }
  | { readonly kind: "no_pr"; readonly words: string }
  | { readonly kind: "pr_unknown"; readonly words: string; readonly why: string }
  | { readonly kind: "ci"; readonly words: string; readonly ci: "green" | "red" | "pending" }
  | { readonly kind: "unread"; readonly words: string; readonly why: string };

const plural = (n: number, one: string, many: string): string => `${n} ${n === 1 ? one : many}`;

/** A lane's state line: ahead of trunk, not pushed, its pull request, its CI. */
export function laneState(lane: Pick<FloorLane, "branch" | "ci">, read: RepoRead | undefined): readonly StatePart[] {
  const parts: StatePart[] = [];
  // No read at all (a render with no window): the git facts are simply not drawn.
  if (read === undefined) {
    // nothing
  } else if (read.kind === "reading") parts.push({ kind: "unread", words: "reading its branch…", why: "The repository's branches are being read." });
  else if (read.kind === "unread") parts.push({ kind: "unread", words: "branch not read", why: read.why });
  else {
    const trunk = read.trunk ?? "trunk";
    const f = read.facts.get(lane.branch);
    if (f === undefined) parts.push({ kind: "unread", words: "branch not read", why: "The repository did not answer for this branch." });
    else {
      if (f.history !== "unrelated")
        parts.push({ kind: "ahead", words: f.ahead === null ? `how far ahead of ${trunk} is not known` : f.ahead === 0 ? `nothing to bring into ${trunk}` : `${plural(f.ahead, "commit", "commits")} not in ${trunk} yet` });
      if (f.unpushed !== null && f.unpushed > 0) parts.push({ kind: "unpushed", words: `${f.unpushed} not pushed` });
      if (f.pr === null) parts.push({ kind: "no_pr", words: "no pull request yet" });
      else if (f.pr.number === null) parts.push({ kind: "pr_unknown", words: "pull request not known", why: f.pr.reason ?? "GitHub did not say" });
      else parts.push({ kind: "pr", words: `PR #${f.pr.number}${f.pr.state === "unknown" ? "" : ` ${f.pr.state}`}`, state: f.pr.state });
    }
  }
  const ci = lane.ci;
  if (ci !== null) {
    if (ci.red !== null) parts.push({ kind: "ci", ci: "red", words: ci.red.length === 0 ? "CI red" : `CI red: ${ci.red.join(", ")}` });
    else if (ci.verified_through !== null && ci.verified_through >= ci.landings) parts.push({ kind: "ci", ci: "green", words: `CI green on all ${plural(ci.landings, "landing", "landings")}` });
    else parts.push({ kind: "ci", ci: "pending", words: ci.verified_through === null ? `CI has verified none of ${plural(ci.landings, "landing", "landings")} yet` : `CI green through landing ${ci.verified_through} of ${ci.landings}` });
  }
  return parts;
}

/** One staging branch's pull request into trunk, for the strip. */
export interface TrunkPr {
  readonly branch: string;
  readonly number: number;
  readonly state: "open" | "merged" | "closed" | "unknown";
}

/** A repository's trunk strip: its trunk, the pull requests into it, and what landed straight on it in 24 h. */
export interface TrunkStrip {
  readonly trunk: string | null;
  readonly prs: readonly TrunkPr[];
  readonly reached: LandedOnto | null;
  /** Why the pull requests are not known, when the repository was not read. */
  readonly unread: string | null;
}

/**
 * The trunk strip of `repo`, from its read: the open pull requests first, then by branch. Only a lane
 * that lands on trunk itself has a pull request into trunk: a lane landing on another lane opens its
 * pull request into that lane, and the read names a branch's newest pull request whatever its base.
 */
export function trunkStrip(repo: { readonly lanes: readonly Pick<FloorLane, "branch" | "onto_lane">[]; readonly landed_onto: RepoFloor["landed_onto"] }, read: RepoRead | undefined): TrunkStrip {
  if (read === undefined || read.kind !== "read") return { trunk: null, prs: [], reached: null, unread: read === undefined ? null : read.kind === "reading" ? "The repository's branches are being read." : read.why };
  const prs: TrunkPr[] = [];
  for (const l of repo.lanes) {
    if (l.onto_lane !== null) continue;
    const pr = read.facts.get(l.branch)?.pr;
    if (pr !== undefined && pr !== null && pr.number !== null) prs.push({ branch: l.branch, number: pr.number, state: pr.state });
  }
  const rank = (s: TrunkPr["state"]): number => (s === "open" ? 0 : s === "unknown" ? 1 : s === "merged" ? 2 : 3);
  prs.sort((a, b) => rank(a.state) - rank(b.state) || a.branch.localeCompare(b.branch));
  const reached = read.trunk === null ? null : (repo.landed_onto.find((l) => l.onto === read.trunk) ?? null);
  return { trunk: read.trunk, prs, reached, unread: null };
}
