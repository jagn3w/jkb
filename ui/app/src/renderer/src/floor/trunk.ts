//! What the repository's own git says of the floor's lanes, joined in by the floor itself so no view
//! that draws it has a read to remember: each lane's state line (ahead of trunk, not pushed, its pull
//! request and CI) and each repository's trunk strip (which staging branches have a pull request into
//! trunk and its state, and how many tasks landed straight onto trunk in the last 24 hours). Read by main through the host
//! jkb (`window.jkb.code.branches`, `jkb code branches --prs`), answered from main's cache unless a ref
//! moved: no new git read. Pure here; `useRepoReads` in `WorkFloor.tsx` asks.

import { laneCards, type BranchFacts, type FloorCard, type FloorLane, type FloorStage, type FloorVerdict, type LandedOnto, type RepoFloor, type RetiredLane } from "@jkb/core";

/** What the repository said of the floor's lanes: their facts and its trunk, or why it could not. */
export type RepoRead = { readonly kind: "reading" } | { readonly kind: "read"; readonly trunk: string | null; readonly facts: ReadonlyMap<string, BranchFacts> } | { readonly kind: "unread"; readonly why: string };

/** The most branches one read names (`jkb code branches`' own bound, `branchReads.ts`). */
export const MAX_READ_BRANCHES = 64;

/** The verdicts of an agent moving its task now (`floor.ts`'s `isLive`). */
const LIVE_VERDICTS: readonly FloorVerdict[] = ["working", "quiet", "waiting_on_you", "stuck"];

/** The stages of built work: a card here whose own branch is in trunk is flagged (`cardFlags`). */
const BUILT: readonly FloorStage[] = ["review", "ready", "landing"];

/**
 * The branches to read for a repository: its lanes' and its retired branches' first, then its built
 * cards' own branches, each once, bounded. Lanes come first, so an overflow costs a card's flag, never
 * a lane's state line.
 */
export function branchesToRead(repo: Pick<RepoFloor, "lanes" | "retired"> & Partial<Pick<RepoFloor, "unbranched" | "released">>): readonly string[] {
  const lanes = [...new Set([...repo.lanes.map((l) => l.branch), ...repo.retired.map((r) => r.branch)])].sort();
  const cards: readonly FloorCard[] = [...repo.lanes.flatMap((l) => laneCards(l)), ...(repo.unbranched ?? []), ...(repo.released ?? [])];
  const taken = new Set(lanes);
  const built = [...new Set(cards.filter((c) => c.branch !== null && BUILT.includes(c.stage)).map((c) => c.branch as string))].filter((b) => !taken.has(b)).sort();
  return [...lanes, ...built].slice(0, MAX_READ_BRANCHES);
}

/**
 * `repo`'s lanes and retired branches as its read tells them: a lane whose branch git says shares no
 * history with trunk is retired, with its open cards, as the daemon's own list would have it once the
 * staging listing records it — unless an agent is on one of its cards or a run request waits on it:
 * that lane stays drawn, its state line saying it shares no history with trunk (`laneState`). `now`
 * stands for when git said so; `pending` names the branches a request waits on.
 */
export function retiredByRead(
  repo: Pick<RepoFloor, "lanes" | "retired">,
  read: RepoRead | undefined,
  now: number,
  pending: ReadonlySet<string> = new Set(),
): { readonly lanes: readonly FloorLane[]; readonly retired: readonly RetiredLane[] } {
  if (read === undefined || read.kind !== "read") return { lanes: repo.lanes, retired: repo.retired };
  const retire = (l: FloorLane): boolean => read.facts.get(l.branch)?.history === "unrelated" && !pending.has(l.branch) && !laneCards(l).some((c) => c.workers.some((w) => LIVE_VERDICTS.includes(w.verdict)));
  const known = new Set(repo.retired.map((r) => r.branch));
  const moved = repo.lanes.filter((l) => retire(l) && !known.has(l.branch)).map((l): RetiredLane => ({ branch: l.branch, read_at_ms: now, open: laneCards(l).map((c) => ({ uid: c.uid, title: c.title })) }));
  return { lanes: repo.lanes.filter((l) => !retire(l)), retired: [...repo.retired, ...moved] };
}

/** The checkout a repository's branches are read in: its main checkout under the repos folder. */
export function repoDir(hostRepos: string, repo: string): string | undefined {
  if (repo === "" || repo.includes("/") || repo === "." || repo === "..") return undefined;
  return `${hostRepos.replace(/\/+$/, "")}/${repo}`;
}

/** One part of a lane's state line: its words, and which explanation goes with them. */
export type StatePart =
  | { readonly kind: "ahead"; readonly words: string }
  | { readonly kind: "in_trunk"; readonly words: string }
  | { readonly kind: "unrelated"; readonly words: string }
  | { readonly kind: "unpushed"; readonly words: string }
  | { readonly kind: "pr"; readonly words: string; readonly state: "open" | "merged" | "closed" | "unknown" }
  | { readonly kind: "no_pr"; readonly words: string }
  | { readonly kind: "pr_unknown"; readonly words: string; readonly why: string }
  | { readonly kind: "ci"; readonly words: string; readonly ci: "green" | "red" | "pending" }
  | { readonly kind: "unread"; readonly words: string; readonly why: string };

const plural = (n: number, one: string, many: string): string => `${n} ${n === 1 ? one : many}`;

/**
 * A lane's state line: ahead of trunk, not pushed, its pull request, its CI. A branch with nothing
 * trunk lacks says only that, with a known pull request and red CI: never a pull request or CI still
 * to come, which would contradict it.
 */
export function laneState(lane: Pick<FloorLane, "branch" | "ci">, read: RepoRead | undefined): readonly StatePart[] {
  const parts: StatePart[] = [];
  let allIn = false;
  // No read at all (a render with no window): the git facts are simply not drawn.
  if (read === undefined) {
    // nothing
  } else if (read.kind === "reading") parts.push({ kind: "unread", words: "reading its branch…", why: "The repository's branches are being read." });
  else if (read.kind === "unread") parts.push({ kind: "unread", words: "branch not read", why: read.why });
  else {
    const trunk = read.trunk ?? "trunk";
    const f = read.facts.get(lane.branch);
    if (f === undefined) parts.push({ kind: "unread", words: "branch not read", why: "The repository did not answer for this branch." });
    else if (f.history !== "unrelated" && f.ahead === 0) {
      // Everything here is in trunk: one part, its pull request only when one is known, and CI only
      // when red. No "no pull request yet" or "CI has verified none" nag on a branch with nothing to bring.
      allIn = true;
      parts.push({ kind: "in_trunk", words: `everything here is in ${trunk}` });
      if (f.pr !== null && f.pr.number !== null) parts.push({ kind: "pr", words: `PR #${f.pr.number}${f.pr.state === "unknown" ? "" : ` ${f.pr.state}`}`, state: f.pr.state });
    } else {
      if (f.history === "unrelated") parts.push({ kind: "unrelated", words: `shares no history with ${trunk}` });
      else parts.push({ kind: "ahead", words: f.ahead === null ? `how far ahead of ${trunk} is not known` : `${plural(f.ahead, "commit", "commits")} not in ${trunk} yet` });
      if (f.unpushed !== null && f.unpushed > 0) parts.push({ kind: "unpushed", words: `${f.unpushed} not pushed` });
      if (f.pr === null) parts.push({ kind: "no_pr", words: "no pull request yet" });
      else if (f.pr.number === null) parts.push({ kind: "pr_unknown", words: "pull request not known", why: f.pr.reason ?? "GitHub did not say" });
      else parts.push({ kind: "pr", words: `PR #${f.pr.number}${f.pr.state === "unknown" ? "" : ` ${f.pr.state}`}`, state: f.pr.state });
    }
  }
  const ci = lane.ci;
  if (ci !== null) {
    if (ci.red !== null) parts.push({ kind: "ci", ci: "red", words: ci.red.length === 0 ? "CI red" : `CI red: ${ci.red.join(", ")}` });
    else if (allIn) {
      // Nothing to bring into trunk: whether CI verified its landings is no longer a step to wait on.
    } else if (ci.verified_through !== null && ci.verified_through >= ci.landings) parts.push({ kind: "ci", ci: "green", words: `CI green on all ${plural(ci.landings, "landing", "landings")}` });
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
