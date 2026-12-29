//! The Code tab's reads in main (the Code tab design, "What is shown, and who reads it").
//
// The window never reads the disk: it names a directory under the repos directory and a path in it,
// and main reads. Two kinds of read, kept apart on purpose:
//
// - **Files**, read here: a directory's entries and a file's bytes, each path resolved inside the
//   chosen directory and refused when it leads out of it — a symbolic link to `~/.ssh` is not
//   followed out. A file too large, or not text, is named as such and its bytes are not sent.
// - **Git**, read by the host `jkb` (`jkb code worktrees|changes|file`), never by a raw `git` here:
//   a repository under the repos mount is writable from the container, so its config and hooks are
//   not something a host process may run. Those commands open no database. Each is held to the
//   repos directory (`--within`), so git's discovery never climbs past it to a repository above
//   (a dotfiles repository at `~`), and each answer's top is checked again here: a top whose real
//   path is not under the repos directory's, or that does not contain the chosen directory, is
//   refused rather than shown.
//
// The containment check and the read are separate steps (node has no `openat`), so a directory the
// container swaps for a link between them would be followed. The read is therefore held to the
// path as it resolves AFTER the open: the same real path, and the same file (device and inode) as
// the one opened; a swap is refused rather than read. What is left — a swap and a swap back, both
// between two system calls — reaches only the operator's own window: nothing read here is sent to
// any process.

import { closeSync, constants, fstatSync, lstatSync, openSync, readdirSync, readSync, realpathSync, type Dirent } from "node:fs";
import { join, posix } from "node:path";

import {
  parseChangesOutput,
  parseFileOutput,
  parseWorktreesOutput,
  type BaseAnswer,
  type FileSide,
  type FileSidesAnswer,
  type WorktreesAnswer,
} from "@jkb/core";

import type { CodeChangesAnswer, CodeEntry, CodeListing } from "../shared/bridge";
import { hostPathOf, type TerminalResult, type TerminalRoots } from "../shared/terminal";
import { BASE_TIMEOUT_MS, HOST_JKB_IN_HOME, PIN_TIMEOUT_MS, hostJkbOk, isDir } from "./execRun";
import { clean, under } from "./gitPlace";
import type { RunFile } from "./update";

/** The most bytes of a file main sends the window: past it the file is named too large. */
export const CODE_FILE_MAX_BYTES = 1024 * 1024;

/** The most entries of one directory listed. */
export const CODE_DIR_MAX_ENTRIES = 5000;

/** How long `jkb code worktrees` may take. */
export const CODE_WORKTREES_TIMEOUT_MS = 30_000;

const bad = <T>(error: string): TerminalResult<T> => ({ ok: false, error });

function real(path: string): string | undefined {
  try {
    return realpathSync.native(path);
  } catch {
    return undefined;
  }
}

/**
 * The directory the Code tab reads, on the host: one under the repos directory (either side's
 * spelling of it), still under the repos directory's real path once its links are resolved. Answered
 * in the host's own spelling, which is what every later read and `jkb code` call is asked with.
 */
export function codeRoot(dir: unknown, roots: TerminalRoots): TerminalResult<string> {
  if (typeof dir !== "string") return bad("a directory is a string");
  const asked = clean(dir);
  const hostRepos = clean(roots.hostRepos);
  if (asked === undefined || hostRepos === undefined) return bad(`${String(dir)} is not an absolute path`);
  const host = hostPathOf(asked, roots);
  if (host === undefined || !under(host, hostRepos)) return bad(`${asked} is outside the repos directory, so the app does not read it`);
  const reposReal = real(hostRepos);
  if (reposReal === undefined) return bad(`the repos directory ${hostRepos} cannot be resolved`);
  const resolved = real(host);
  if (resolved === undefined) return bad(`${asked} does not exist`);
  if (!under(resolved, reposReal)) return bad(`${asked} leads outside the repos directory through a link`);
  if (!isDir(resolved)) return bad(`${asked} is not a directory`);
  return { ok: true, value: host };
}

/**
 * `rel` inside `root` (a `codeRoot` answer): its absolute path, and its real path, which must be
 * the root's real path or under it. `rel` is relative and `/`-separated, every component a name
 * (`""` is the root itself).
 */
function contained(root: string, rel: unknown): TerminalResult<{ readonly abs: string; readonly real: string }> {
  if (typeof rel !== "string") return bad("a path is a string");
  if (rel !== "") {
    const parts = rel.split("/");
    if (rel.includes("\0") || parts.some((p) => p === "" || p === "." || p === "..")) {
      return bad(`${JSON.stringify(rel)} is not a path inside the directory`);
    }
  }
  const rootReal = real(root);
  if (rootReal === undefined) return bad(`${root} cannot be resolved`);
  const abs = rel === "" ? root : posix.join(root, rel);
  const resolved = real(abs);
  if (resolved === undefined) return bad(`${rel} does not exist`);
  if (!under(resolved, rootReal)) return bad(`${rel} leads outside ${root} through a link, which is not followed`);
  return { ok: true, value: { abs, real: resolved } };
}

/** What `rel` in `root` resolves to, for a link's `leadsTo`. */
function leadsTo(rootReal: string, path: string): NonNullable<CodeEntry["leadsTo"]> {
  const resolved = real(path);
  if (resolved === undefined) return "missing";
  if (!under(resolved, rootReal)) return "outside";
  try {
    const st = lstatSync(resolved);
    return st.isDirectory() ? "dir" : st.isFile() ? "file" : "other";
  } catch {
    return "missing";
  }
}

/** The entries of directory `rel` in `root`, for the file tree. */
export function listCodeDir(root: unknown, rel: unknown, roots: TerminalRoots): TerminalResult<CodeListing> {
  const top = codeRoot(root, roots);
  if (!top.ok) return top;
  const at = contained(top.value, rel);
  if (!at.ok) return at;
  const rootReal = real(top.value);
  if (rootReal === undefined) return bad(`${top.value} cannot be resolved`);
  let dirents: Dirent[];
  try {
    dirents = readdirSync(at.value.real, { withFileTypes: true });
  } catch (e) {
    return bad(`${String(rel)} cannot be listed: ${e instanceof Error ? e.message : String(e)}`);
  }
  dirents.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  const entries: CodeEntry[] = dirents.slice(0, CODE_DIR_MAX_ENTRIES).map((d) => {
    if (d.isSymbolicLink()) return { name: d.name, kind: "link", leadsTo: leadsTo(rootReal, join(at.value.real, d.name)) };
    return { name: d.name, kind: d.isDirectory() ? "dir" : d.isFile() ? "file" : "other" };
  });
  return { ok: true, value: { entries, truncated: dirents.length > CODE_DIR_MAX_ENTRIES } };
}

/** Text when it is UTF-8 with no NUL byte, else binary — as `jkb code file` decides. */
function classify(bytes: Buffer, size: number): FileSide {
  if (bytes.includes(0)) return { kind: "binary", size };
  try {
    return { kind: "text", text: new TextDecoder("utf-8", { fatal: true }).decode(bytes), size };
  } catch {
    return { kind: "binary", size };
  }
}

/**
 * File `rel` in `root`, for the viewer: its text, or what it is when it is not drawn (too large, not
 * text, not a file). A link inside the directory is read through; one that leads out is refused.
 */
export function readCodeFile(root: unknown, rel: unknown, roots: TerminalRoots, max = CODE_FILE_MAX_BYTES): TerminalResult<FileSide> {
  const top = codeRoot(root, roots);
  if (!top.ok) return top;
  if (rel === "") return bad("a file is named by a path inside the directory");
  const at = contained(top.value, rel);
  if (!at.ok) return at;
  let fd: number | undefined;
  try {
    // O_NONBLOCK: a FIFO would otherwise hold `open` until a writer came, which the container can
    // simply never provide. O_NOFOLLOW: the real path has no link left at its end.
    fd = openSync(at.value.real, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
    const st = fstatSync(fd);
    if (!st.isFile()) return { ok: true, value: { kind: "other" } };
    // Held to the path as it resolves now: the same real path, and that path the same file.
    const again = contained(top.value, rel);
    if (!again.ok) return again;
    let now;
    try {
      now = lstatSync(again.value.real);
    } catch {
      now = undefined;
    }
    if (again.value.real !== at.value.real || now === undefined || now.dev !== st.dev || now.ino !== st.ino) {
      return bad(`${String(rel)} changed while it was read`);
    }
    if (st.size > max) return { ok: true, value: { kind: "too_large", size: st.size } };
    const buf = Buffer.alloc(st.size + 1);
    let n = 0;
    while (n < buf.length) {
      const got = readSync(fd, buf, n, buf.length - n, n);
      if (got === 0) break;
      n += got;
    }
    if (n > max) return { ok: true, value: { kind: "too_large", size: n } };
    return { ok: true, value: classify(buf.subarray(0, n), n) };
  } catch (e) {
    return bad(`${String(rel)} cannot be read: ${e instanceof Error ? e.message : String(e)}`);
  } finally {
    if (fd !== undefined) closeSync(fd);
  }
}

// ---- git, by the host jkb -----------------------------------------------------------------------

const OID = /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/;

/** What main's Code reads ask of the machine; the real one by default, a stand-in in tests. */
export interface CodeGit {
  /** Each read is held to `within` (`jkb code --within`): no repository whose top is outside it is read. */
  worktrees(hostDir: string, within: string): Promise<WorktreesAnswer>;
  /**
   * The files `hostDir` changes: against `base` as given (the base a review used), or, without one,
   * against where its `HEAD` left the verified default branch (`jkb exec base`, then `--fork`).
   */
  changes(hostDir: string, within: string, base?: string): Promise<CodeChangesAnswer>;
  /** One file's two sides: the work tree's, and `base`'s (at `oldPath` for a rename) when given. */
  file(hostDir: string, within: string, path: string, oldPath?: string, base?: string): Promise<FileSidesAnswer>;
}

/**
 * The Code tab's git reads by the host jkb at `home`'s `HOST_JKB_IN_HOME`, run by `run`, with the
 * clean clone (`cloneDir`) offered as a source of the base's objects, and `base` (`machineBase`)
 * verifying the default branch a fork point is taken from.
 */
export function machineCodeGit(
  home: string,
  run: RunFile,
  cloneDir: string,
  base: (hostDir: string) => Promise<BaseAnswer>,
): CodeGit {
  const jkb = join(home, HOST_JKB_IN_HOME);
  const noJkb = `no jkb at ${jkb} — scripts/setup.sh installs it`;
  const objects = (): string[] => (isDir(cloneDir) ? ["--objects-from", cloneDir] : []);
  return {
    async worktrees(hostDir, within) {
      if (!hostJkbOk(jkb)) return { state: "error", message: noJkb };
      // Each checkout is marked landed against the verified default branch the Changes read uses;
      // with none verified, the list is asked without it, so nothing is called landed.
      const b = await base(hostDir).catch(() => undefined);
      const landed = b?.state === "verified" && OID.test(b.sha) ? ["--base", b.sha, ...objects()] : [];
      const r = await run(jkb, ["--json", "code", "worktrees", "--dir", hostDir, "--within", within, ...landed], CODE_WORKTREES_TIMEOUT_MS);
      return parseWorktreesOutput(r.code, r.stdout, r.stderr);
    },
    async changes(hostDir, within, against) {
      if (!hostJkbOk(jkb)) return { state: "error", message: noJkb };
      let args: string[];
      if (against !== undefined) {
        if (!OID.test(against)) return { state: "error", message: `${against} is not a commit id` };
        args = ["--base", against];
      } else {
        const b = await base(hostDir);
        if (b.state === "no_repo") return { state: "no_repo" };
        if (b.state === "unverified") return { state: "unverified", message: b.message };
        args = ["--base", b.sha, "--fork"];
      }
      const r = await run(jkb, ["--json", "code", "changes", "--dir", hostDir, "--within", within, ...args, ...objects()], PIN_TIMEOUT_MS);
      return parseChangesOutput(r.code, r.stdout, r.stderr);
    },
    async file(hostDir, within, path, oldPath, against) {
      if (!hostJkbOk(jkb)) return { state: "error", message: noJkb };
      if (against !== undefined && !OID.test(against)) return { state: "error", message: `${against} is not a commit id` };
      const r = await run(
        jkb,
        [
          // `--path=…`: a file may be named `-x`, which as its own argument would be read as a flag.
          "--json", "code", "file", "--dir", hostDir, "--within", within, `--path=${path}`, "--max", String(CODE_FILE_MAX_BYTES),
          ...(oldPath === undefined ? [] : [`--old-path=${oldPath}`]),
          ...(against === undefined ? [] : ["--base", against, ...objects()]),
        ],
        BASE_TIMEOUT_MS,
      );
      return parseFileOutput(r.code, r.stdout, r.stderr);
    },
  };
}

/** A path argument from the window: relative, `/`-separated, every component a name. */
function relPath(v: unknown): string | undefined {
  if (typeof v !== "string" || v === "" || v.includes("\0")) return undefined;
  return v.split("/").every((p) => p !== "" && p !== "." && p !== "..") ? v : undefined;
}

/**
 * An answer's `top` held to the repos directory: its real path under the repos directory's, and the
 * chosen directory `dir` (a `codeRoot` answer) under it. What `jkb code --within` already holds it
 * to, checked again where the answer is used, so a host jkb that did not would still show nothing
 * outside the repos directory.
 */
function heldTop(top: string, dir: string, roots: TerminalRoots): TerminalResult<void> {
  const reposReal = real(roots.hostRepos);
  const topReal = real(top);
  const dirReal = real(dir);
  if (reposReal === undefined || topReal === undefined || dirReal === undefined || !under(topReal, reposReal) || !under(dirReal, topReal)) {
    return bad(`git answered ${top} for ${dir}, which is not a repository inside the repos directory, so the app does not read it`);
  }
  return { ok: true, value: undefined };
}

/**
 * File `path` (absolute, the program a chain's `base` step names) as commit `sha` has it, read by the
 * Code tab's reader from `hostDir`'s repository (`jkb code file --base`), never from the disk: what a
 * step that runs only on a clean checkout of `sha` will run. `--path` is relative to the repository's
 * top, which is `hostDir` unless the first answer names another; then it is asked again from there.
 * The base side is the answer's `old`.
 */
export async function fileAtCommit(reads: Pick<CodeReads, "file">, hostDir: string, path: string, sha: string): Promise<FileSidesAnswer> {
  const relTo = (top: string): string | undefined => (path.startsWith(`${top}/`) ? path.slice(top.length + 1) : undefined);
  const ask = async (rel: string): Promise<FileSidesAnswer> => {
    const a = await reads.file(hostDir, rel, undefined, sha);
    return a.ok ? a.value : { state: "error", message: a.error };
  };
  const first = relTo(hostDir);
  if (first === undefined) return { state: "error", message: `${path} is not under ${hostDir}` };
  const answer = await ask(first);
  if (answer.state !== "read" || answer.top === hostDir) return answer;
  const rel = relTo(answer.top);
  return rel === undefined ? { state: "error", message: `${path} is not in the repository at ${answer.top}` } : ask(rel);
}

/** What the window may ask of git, each argument checked here before the host jkb sees it. */
export class CodeReads {
  constructor(
    private readonly git: CodeGit,
    private readonly roots: TerminalRoots,
  ) {}

  /** The bound every git read is held to: the repos directory, in the host's spelling. */
  private get within(): string {
    return this.roots.hostRepos;
  }

  async worktrees(dir: unknown): Promise<TerminalResult<WorktreesAnswer>> {
    const top = codeRoot(dir, this.roots);
    if (!top.ok) return top;
    return { ok: true, value: await this.git.worktrees(top.value, this.within) };
  }

  async changes(dir: unknown, base: unknown): Promise<TerminalResult<CodeChangesAnswer>> {
    const top = codeRoot(dir, this.roots);
    if (!top.ok) return top;
    if (base !== undefined && (typeof base !== "string" || !OID.test(base))) return bad("a base is a full commit id");
    const answer = await this.git.changes(top.value, this.within, base);
    if (answer.state === "listed") {
      const held = heldTop(answer.top, top.value, this.roots);
      if (!held.ok) return held;
    }
    return { ok: true, value: answer };
  }

  async file(dir: unknown, path: unknown, oldPath: unknown, base: unknown): Promise<TerminalResult<FileSidesAnswer>> {
    const top = codeRoot(dir, this.roots);
    if (!top.ok) return top;
    const p = relPath(path);
    if (p === undefined) return bad(`${JSON.stringify(path)} is not a path inside the directory`);
    const old = oldPath === undefined ? undefined : relPath(oldPath);
    if (oldPath !== undefined && old === undefined) return bad(`${JSON.stringify(oldPath)} is not a path inside the directory`);
    if (base !== undefined && (typeof base !== "string" || !OID.test(base))) return bad("a base is a full commit id");
    const answer = await this.git.file(top.value, this.within, p, old, base);
    if (answer.state === "read") {
      const held = heldTop(answer.top, top.value, this.roots);
      if (!held.ok) return held;
    }
    return { ok: true, value: answer };
  }
}
