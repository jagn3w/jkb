//! The Code tab's host reads (the Code tab design): what `jkb code worktrees|changes|file --json`
//! print, parsed. The host `jkb` reads git — never a raw `git` in the app, so a repository's own
//! config and hooks never run on the host — and opens no database. Everything here is untrusted
//! text from a repository the container can write: parsed strictly, shown escaped.

import { isPin, type ExecPin } from "./exec.js";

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
