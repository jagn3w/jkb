//! The Code tab's host reads (the Code tab design): what `jkb code worktrees|changes|file --json`
//! print, parsed. The host `jkb` reads git — never a raw `git` in the app, so a repository's own
//! config and hooks never run on the host — and opens no database. Everything here is untrusted
//! text from a repository the container can write: parsed strictly, shown escaped.

import { isPin, type ExecPin } from "./exec.js";
import { DEFAULT_TRUNKS } from "./generated/wire.js";

const OID = /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/;

function lastJson(stdout: string): Record<string, unknown> | undefined {
  const line = stdout.trim().split("\n").pop() ?? "";
  try {
    const v: unknown = JSON.parse(line);
    return typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : undefined;
  } catch {
    return undefined;
  }
}

function failure(verb: string, code: number | null, stderr: string): string {
  const why = stderr.trim().split("\n").slice(-6).join("\n");
  return `jkb code ${verb} ${code === null ? "did not finish" : `failed (exit ${code})`}${why ? `: ${why}` : ""}`;
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

// ---- worktrees ---------------------------------------------------------------------------------

/** One checkout of a repository, as git recorded it. */
export interface CodeWorktree {
  /** Its path as git recorded it: on whichever side of the repos mount made it. */
  readonly path: string;
  readonly head: string | null;
  /** The branch checked out, or `null` when detached or bare. */
  readonly branch: string | null;
  readonly detached: boolean;
  readonly bare: boolean;
  readonly locked: boolean;
  /** Git cannot find it from the host: made under a directory only the container sees, or deleted. */
  readonly prunable: boolean;
  /**
   * Every commit it holds is on the verified default branch (`true`), or it holds commits that are
   * not (`false`); `null` when that was not asked or could not be known (an older host jkb, no
   * verified base, no head, or not found from the host).
   */
  readonly landed: boolean | null;
}

/** What `jkb code worktrees --json` answered. */
export type WorktreesAnswer =
  | { readonly state: "listed"; readonly worktrees: readonly CodeWorktree[] }
  | { readonly state: "no_repo" }
  | { readonly state: "error"; readonly message: string };

export function parseWorktreesOutput(code: number | null, stdout: string, stderr: string): WorktreesAnswer {
  const o = lastJson(stdout);
  if (code === 0 && o !== undefined) {
    if ("repo" in o && o["repo"] === null) return { state: "no_repo" };
    const list = o["worktrees"];
    if (Array.isArray(list) && list.every((w) => isRecord(w) && typeof w["path"] === "string")) {
      const str = (v: unknown): string | null => (typeof v === "string" ? v : null);
      return {
        state: "listed",
        worktrees: (list as Record<string, unknown>[]).map((w) => ({
          path: w["path"] as string,
          head: typeof w["head"] === "string" && OID.test(w["head"]) ? w["head"] : null,
          branch: str(w["branch"]),
          detached: w["detached"] === true,
          bare: w["bare"] === true,
          locked: w["locked"] === true,
          prunable: w["prunable"] === true,
          landed: typeof w["landed"] === "boolean" ? w["landed"] : null,
        })),
      };
    }
  }
  return { state: "error", message: failure("worktrees", code, stderr) };
}

// ---- changed files -----------------------------------------------------------------------------

/**
 * One changed path: `A` added, `M` modified, `D` deleted, `R` renamed (from `oldPath`), `C` copied,
 * `T` its type changed, `I` tracked by the base but ignored here (outside the pin).
 */
export interface CodeChange {
  readonly status: string;
  readonly path: string;
  readonly oldPath?: string;
}

/** What `jkb code changes --json` answered. */
export type ChangesAnswer =
  | {
      readonly state: "listed";
      readonly top: string;
      readonly pin: ExecPin;
      /** The verified commit asked with, when `base` is where the checkout left it (`--fork`). */
      readonly tip?: string;
      /** The commit the files are diffed against. */
      readonly base: string;
      readonly files: readonly CodeChange[];
      readonly filesTruncated: boolean;
      /**
       * The sandbox's mask placeholders: empty, untracked files it mounts over at a fixed set of
       * paths, on disk but not changes, so not in `files`. Empty from a host jkb older than them.
       */
      readonly masks: readonly string[];
    }
  | { readonly state: "no_repo" }
  | { readonly state: "refused"; readonly reason: string; readonly message: string }
  | { readonly state: "error"; readonly message: string };

export function parseChangesOutput(code: number | null, stdout: string, stderr: string): ChangesAnswer {
  const o = lastJson(stdout);
  if (o !== undefined) {
    const r = o["refused"];
    if (isRecord(r) && typeof r["reason"] === "string") {
      return { state: "refused", reason: r["reason"], message: String(r["message"] ?? "") };
    }
    if (code === 0 && "repo" in o && o["repo"] === null) return { state: "no_repo" };
    const files = o["files"];
    const pin = o["pin"];
    const base = o["base"];
    const tip = o["tip"];
    const masks = o["masks"] ?? [];
    if (
      code === 0 &&
      Array.isArray(masks) &&
      masks.every((m) => typeof m === "string") &&
      isPin(pin) &&
      typeof base === "string" &&
      OID.test(base) &&
      (tip === null || tip === undefined || (typeof tip === "string" && OID.test(tip))) &&
      Array.isArray(files) &&
      files.every(
        (f) =>
          isRecord(f) &&
          typeof f["status"] === "string" &&
          typeof f["path"] === "string" &&
          (f["old_path"] === null || f["old_path"] === undefined || typeof f["old_path"] === "string"),
      )
    ) {
      return {
        state: "listed",
        top: String(o["top"] ?? ""),
        pin,
        ...(typeof tip === "string" ? { tip } : {}),
        base,
        files: (files as Record<string, unknown>[]).map((f) => ({
          status: f["status"] as string,
          path: f["path"] as string,
          ...(typeof f["old_path"] === "string" ? { oldPath: f["old_path"] } : {}),
        })),
        filesTruncated: o["files_truncated"] === true,
        masks: masks as string[],
      };
    }
  }
  return { state: "error", message: failure("changes", code, stderr) };
}

// ---- staging branches --------------------------------------------------------------------------

/** Whether `name` is one of `DEFAULT_TRUNKS` (generated from `jkb_types::DEFAULT_TRUNKS`), in any case — never a land target. */
export function isDefaultTrunk(name: string): boolean {
  return DEFAULT_TRUNKS.some((t) => t.toLowerCase() === name.toLowerCase());
}

/** How a branch's work reached trunk, as the repository tells it (`jkb code branches`). */
export type MergeEvidence = "merge_commit" | "content" | "at_trunk" | "none" | "unknown";

/** Whether a branch shares history with trunk, as `jkb code branches` reads it. */
export type BranchHistory = "shared" | "unrelated" | "unknown";

/** A branch's pull request as GitHub tells it: `number` is `null` when it could not be asked. */
export interface BranchPr {
  readonly number: number | null;
  readonly state: "open" | "merged" | "closed" | "unknown";
  readonly reason: string | null;
}

/** What the repository says of one branch: `jkb code branches --json`'s entry. */
export interface BranchFacts {
  readonly name: string;
  readonly local: string | null;
  readonly remote: string | null;
  readonly exists: "local" | "remote" | "both" | "none" | "unknown";
  /** Commits whose patch is not on trunk; `null` when not known, or when it shares no history with trunk. */
  readonly ahead: number | null;
  /**
   * Whether it shares history with trunk (`git merge-base`): `unrelated` is a branch cut on a history
   * trunk no longer has, so nothing on it can merge. Absent from an older jkb, read as not known.
   */
  readonly history?: BranchHistory;
  /** Commits not pushed; `null` with no local tip, or when not known. */
  readonly unpushed: number | null;
  readonly merged: {
    readonly evidence: MergeEvidence;
    readonly commit: string | null;
    readonly pr: number | null;
    readonly reason: string | null;
  };
  /** `null` when not asked, or when no pull request is known. */
  readonly pr: BranchPr | null;
}

/** What `jkb code branches --json` answered. */
export type BranchesAnswer =
  | {
      readonly state: "read";
      readonly top: string;
      /** The trunk branches are judged against (`origin/<name>` when that exists); `null` when none. */
      readonly trunk: { readonly name: string; readonly ref: string } | null;
      readonly branches: readonly BranchFacts[];
    }
  | { readonly state: "no_repo" }
  | { readonly state: "error"; readonly message: string };

const EXISTS = ["local", "remote", "both", "none", "unknown"] as const;
const EVIDENCE = ["merge_commit", "content", "at_trunk", "none", "unknown"] as const;
const PR_STATES = ["open", "merged", "closed", "unknown"] as const;
const HISTORY = ["shared", "unrelated", "unknown"] as const;

const count = (v: unknown): number | null | undefined =>
  v === null || v === undefined ? null : typeof v === "number" && Number.isSafeInteger(v) && v >= 0 ? v : undefined;
const optText = (v: unknown): string | null | undefined => (v === null || v === undefined ? null : typeof v === "string" ? v : undefined);
const oid = (v: unknown): string | null | undefined => (v === null || v === undefined ? null : typeof v === "string" && OID.test(v) ? v : undefined);
const oneOf = <T extends string>(set: readonly T[], v: unknown): T | undefined => (set as readonly unknown[]).includes(v) ? (v as T) : undefined;

/** One entry, checked; `undefined` when any field is malformed, so nothing half-read is drawn. */
function branchFacts(v: unknown): BranchFacts | undefined {
  if (!isRecord(v) || typeof v["name"] !== "string" || !isRecord(v["merged"])) return undefined;
  const m = v["merged"];
  const exists = oneOf(EXISTS, v["exists"]);
  const evidence = oneOf(EVIDENCE, m["evidence"]);
  const [local, remote, commit] = [oid(v["local"]), oid(v["remote"]), oid(m["commit"])];
  const [ahead, unpushed, mergedPr] = [count(v["ahead"]), count(v["unpushed"]), count(m["pr"])];
  const reason = optText(m["reason"]);
  if (exists === undefined || evidence === undefined || local === undefined || remote === undefined || commit === undefined) return undefined;
  if (ahead === undefined || unpushed === undefined || mergedPr === undefined || reason === undefined) return undefined;
  // Absent from an older jkb: left out, which reads as not known. A word this app does not know is malformed.
  const history = v["history"] === undefined ? undefined : oneOf(HISTORY, v["history"]);
  if (v["history"] !== undefined && history === undefined) return undefined;
  let pr: BranchPr | null = null;
  const p = v["pr"];
  if (p !== null && p !== undefined) {
    if (!isRecord(p)) return undefined;
    const state = oneOf(PR_STATES, p["state"]);
    const number = count(p["number"]);
    const why = optText(p["reason"]);
    if (state === undefined || number === undefined || why === undefined) return undefined;
    pr = { number, state, reason: why };
  }
  return {
    name: v["name"],
    local,
    remote,
    exists,
    ahead,
    ...(history === undefined ? {} : { history }),
    unpushed,
    merged: { evidence, commit, pr: mergedPr, reason },
    pr,
  };
}

export function parseBranchesOutput(code: number | null, stdout: string, stderr: string): BranchesAnswer {
  const o = lastJson(stdout);
  if (code === 0 && o !== undefined) {
    if ("repo" in o && o["repo"] === null) return { state: "no_repo" };
    const t = o["trunk"];
    const trunk = isRecord(t) && typeof t["name"] === "string" && typeof t["ref"] === "string" ? { name: t["name"], ref: t["ref"] } : t === null ? null : undefined;
    const list = o["branches"];
    if (trunk !== undefined && Array.isArray(list)) {
      const branches = list.map(branchFacts);
      if (branches.every((b): b is BranchFacts => b !== undefined)) {
        return { state: "read", top: String(o["top"] ?? ""), trunk, branches };
      }
    }
  }
  return { state: "error", message: failure("branches", code, stderr) };
}

// ---- one file's two sides ----------------------------------------------------------------------

/** One side of a file. Only `text` is drawn; the rest are named. */
export type FileSide =
  | { readonly kind: "text"; readonly text: string; readonly size: number }
  | { readonly kind: "binary"; readonly size: number }
  | { readonly kind: "too_large"; readonly size: number }
  | { readonly kind: "link"; readonly target: string }
  | { readonly kind: "absent" }
  | { readonly kind: "other" };

/** `v` as a side, or `undefined` when it is not one. */
export function asFileSide(v: unknown): FileSide | undefined {
  if (!isRecord(v)) return undefined;
  const size = v["size"];
  const sized = typeof size === "number" && Number.isSafeInteger(size) && size >= 0;
  switch (v["kind"]) {
    case "text":
      return typeof v["text"] === "string" && sized ? { kind: "text", text: v["text"], size: size as number } : undefined;
    case "binary":
    case "too_large":
      return sized ? { kind: v["kind"], size: size as number } : undefined;
    case "link":
      return typeof v["target"] === "string" ? { kind: "link", target: v["target"] } : undefined;
    case "absent":
    case "other":
      return { kind: v["kind"] };
    default:
      return undefined;
  }
}

/** What `jkb code file --json` answered. */
export type FileSidesAnswer =
  | {
      readonly state: "read";
      readonly top: string;
      /** The commit the old side was read from; absent when none was asked for. */
      readonly base?: string;
      readonly old?: FileSide;
      readonly new: FileSide;
    }
  | { readonly state: "no_repo" }
  | { readonly state: "error"; readonly message: string };

export function parseFileOutput(code: number | null, stdout: string, stderr: string): FileSidesAnswer {
  const o = lastJson(stdout);
  if (code === 0 && o !== undefined) {
    if ("repo" in o && o["repo"] === null) return { state: "no_repo" };
    const now = asFileSide(o["new"]);
    const base = o["base"];
    const hasBase = typeof base === "string" && OID.test(base);
    const old = hasBase ? asFileSide(o["old"]) : undefined;
    const top = String(o["top"] ?? "");
    if (now !== undefined && hasBase && old !== undefined) return { state: "read", top, base, old, new: now };
    if (now !== undefined && (base === null || base === undefined)) return { state: "read", top, new: now };
  }
  return { state: "error", message: failure("file", code, stderr) };
}
