//! Staging-branch rows: the portable half of the In Flight view (design D38.8).
//
// The shapes mirror `jkb staging ls --json` exactly, and the formatters turn a row into the
// text a host shows. Kept here rather than in the VS Code adapter so a future web host
// renders the same labels — the same reason `summary.ts` lives here.

/** Where a task sits in the pipeline. Derived by the CLI, never stored. */
export type StagedState = "implementing" | "review" | "landed" | "dropped";

/** One task on a staging branch. */
/**
 * A three-valued answer about the world outside the program, mirroring the CLI's `Fact`
 * (`crates/jkb-fsm/src/fact.rs`). `"unknown"` means *not established* — never *no*.
 */
export type Fact = "yes" | "no" | "unknown";

export interface StagedTask {
  readonly uid: string;
  readonly title: string;
  readonly status: string;
  readonly state: StagedState;
  /** The session branch (`task/<session>`), when one is recorded. */
  readonly branch: string | null;
  readonly worktree: string | null;
  /**
   * Whether the session checkout has uncommitted changes.
   *
   * THREE-VALUED, mirroring the CLI's `Fact`: `"unknown"` is a checkout git could not read,
   * which `jkb task land` refuses. It was a boolean, which forced that third answer to be
   * spelled as the clean, landable one — the defect the CLI-side type exists to prevent. A
   * plain truthiness test is wrong on this: every one of the three values is a non-empty
   * string, so `if (t.dirty)` reads `"no"` as dirty.
   */
  readonly dirty: Fact;
  /**
   * Commits the session branch has that the staging branch does not; `null` when the two share no
   * history ({@link StagedTask.unrelated_history}), where a count would be the branch's whole old history.
   */
  readonly commits: number | null;
  /**
   * The task's branch shares no history with the staging branch: it was cut before the history was
   * rewritten, and nothing on it can land. Absent from a CLI that predates it.
   */
  readonly unrelated_history?: boolean;
  /** The branch HEAD a review ran against. */
  readonly reviewed: string | null;
  /**
   * **Every** namespace holding findings recorded for this task. All of them, because the
   * land gate unions them: offering only one means opening a clean namespace while the
   * blocking count came from another.
   */
  readonly review_nss: readonly string[];
  /** A recorded `--no-review` override. */
  readonly review_waived: string | null;
  readonly open_must_fix: number;
  /**
   * Whether the **review** half of the land gate passes: a review is recorded and its
   * findings are in the KB with nothing must-fix outstanding. Separate from
   * {@link StagedTask.land_blocked}, which also covers session and git preconditions.
   */
  readonly review_ok: boolean;
  /**
   * Why `jkb task land` would refuse this task, computed by the CLI, or `null` if it would
   * go ahead. Rendered, never re-derived — see {@link landBlocker}.
   */
  readonly land_blocked: string | null;
  /**
   * What `jkb task land` would warn about and land anyway: the rest of the repo's unplanned tasks,
   * as a count. A note, never a hold — the hold is {@link StagedTask.land_blocked}. Absent from a
   * CLI that predates it.
   */
  readonly land_note?: string | null;
}

/** A failing CI job on a staging branch's red post (`jkb staging ls --json`'s `ci.red.failing`). */
export interface StagingCiFailure {
  readonly job: string;
  readonly url?: string | null;
  readonly excerpt?: string | null;
}

/**
 * What CI said about a staging branch's landings (`ci` in `jkb staging ls --json`; absent from a CLI
 * that predates it). jkb derives it: this only renders it.
 */
export interface StagingCi {
  /** Landings CI has not verified yet. */
  readonly unverified: number;
  /** The newest landing's post CI found green, if any. */
  readonly verified_post?: string | null;
  /** Set while CI is red: fast landings onto the branch are paused. */
  readonly red?: {
    readonly seq: number;
    readonly post: string;
    readonly failing: readonly StagingCiFailure[];
  } | null;
}

/** One staging branch and the tasks landing on it. */
export interface StagingBranch {
  readonly branch: string;
  readonly merged: boolean;
  /** Commits it has that trunk does not; `null` when it shares no history with trunk. */
  readonly ahead: number | null;
  /** It shares no history with trunk. Absent from a CLI that predates it. */
  readonly unrelated_history?: boolean;
  readonly checkout: string | null;
  readonly tasks: readonly StagedTask[];
  readonly ci?: StagingCi | null;
}

/**
 * The CI line of a staging branch, or `null` when there is nothing to say: red names the failing
 * jobs and says fast landings are paused; otherwise how many landings CI has not checked yet.
 */
export function formatBranchCi(b: StagingBranch): string | null {
  const ci = b.ci;
  if (ci === undefined || ci === null) return null;
  if (ci.red) {
    const jobs = ci.red.failing.map((f) => f.job).join(", ");
    return `CI failed in ${jobs || "a job"} at ${ci.red.post.slice(0, 12)}; fast landings paused`;
  }
  if (ci.unverified > 0) return `${plural(ci.unverified, "landing")} not yet checked by CI`;
  return ci.verified_post ? `checked by CI through ${ci.verified_post.slice(0, 12)}` : null;
}

/** The dim text beside a staging branch: `3 tasks · 7 commits · merged`. */
export function formatBranchSummary(b: StagingBranch): string {
  const parts = [plural(b.tasks.length, "task"), b.ahead === null ? "shares no history with trunk" : plural(b.ahead, "commit")];
  if (b.merged) parts.push("merged");
  const ci = formatBranchCi(b);
  if (ci !== null) parts.push(ci);
  return parts.join(" · ");
}

/**
 * The dim text beside a task: its state, then whatever is *holding* it.
 *
 * Saying what holds a row is the point. A task blocked on must-fix findings that rendered
 * identically to a landable one would be worse than showing no row at all — the same lesson
 * as the subtask count in D35.
 */
export function formatTaskSummary(t: StagedTask): string {
  const parts: string[] = [t.state];
  if (t.commits === null) parts.push("no shared history");
  else if (t.commits > 0) parts.push(plural(t.commits, "commit"));
  if (t.dirty === "yes") parts.push("uncommitted");
  else if (t.dirty === "unknown") parts.push("unreadable checkout");
  if (t.open_must_fix > 0) parts.push(`${t.open_must_fix} must-fix open`);
  // Keyed on the REVIEW verdict, not on `land_blocked`. A `reviewed=` sha whose findings never
  // reached the KB must not read as reviewed — but `land_blocked` also fires for uncommitted
  // changes, no commits, a dirty target and a finished task, and using it here dropped the
  // label from properly reviewed rows for reasons that have nothing to do with the review.
  else if (t.reviewed && t.review_ok) parts.push("reviewed");
  if (t.review_waived) parts.push("review waived");
  if (t.land_note) parts.push(t.land_note);
  return parts.join(" · ");
}

/**
 * Why this task cannot land right now, or `null` when it can.
 *
 * This **renders** the CLI's verdict; it does not compute one. The previous version restated
 * the rule here, and a projection of a row cannot express two of `jkb task land`'s
 * preconditions — whether a session worktree still exists, and whether the recorded review
 * namespace holds any findings at all — so a row read "Landable" for tasks the CLI refused
 * outright (every abandoned session, and every swarm task in the view). The rule lives in
 * `staging::land_blocker` beside `land_preflight`, which is the code that enforces it.
 */
export function landBlocker(t: StagedTask): string | null {
  return t.land_blocked ?? null;
}

function plural(n: number, noun: string): string {
  return `${n} ${noun}${n === 1 ? "" : "s"}`;
}
