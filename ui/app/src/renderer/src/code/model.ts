//! The Code tab's rules, as data (the Code tab design): which repositories and checkouts the picker
//! offers, how the changed files mark the tree and fold it to only themselves, which language colours a
//! file, and the remembered diff layout.
//
// Pure (no React, no DOM, no CodeMirror), so the tab's rules are tested without a window. Everything
// here is read from a repository the container can write: names are shown as text, never as markup.

import type { CodeChange, CodeWorktree, WorktreesAnswer } from "@jkb/core";

import type { CodeEntry, CodeListing } from "../../../shared/bridge";
import { hostPathOf, type TerminalRoots } from "../../../shared/terminal";

// ---- the picker -----------------------------------------------------------------------------------

/**
 * The repositories the picker offers: the directories directly under the repos directory (or links to
 * one inside it), sorted by name. A dot-directory is not offered: it is a tool's, not a repository.
 */
export function repoChoices(listing: CodeListing): readonly string[] {
  return listing.entries
    .filter((e) => !e.name.startsWith(".") && (e.kind === "dir" || (e.kind === "link" && e.leadsTo === "dir")))
    .map((e) => e.name);
}

/** One checkout the picker offers: where it is on the host, and how it is named. */
export interface CheckoutChoice {
  /** Its path on the host: what every read is asked with. */
  readonly path: string;
  /** Its branch, or `detached at <short head>`, or `no commit` for an empty one. */
  readonly label: string;
  /** The repository's own checkout (git lists it first), not one added beside it. */
  readonly main: boolean;
}

/**
 * The checkouts of a repository the Code tab can open: the ones the host can see, under the repos
 * directory. A checkout git cannot find from the host (`prunable`: made under a directory only the
 * container sees, or deleted), one outside the repos directory, and a bare repository (it has no
 * files) are not offered. The main checkout first, as git lists it; the rest by label.
 */
export function checkoutChoices(answer: WorktreesAnswer, roots: TerminalRoots): readonly CheckoutChoice[] {
  if (answer.state !== "listed") return [];
  const out: CheckoutChoice[] = [];
  answer.worktrees.forEach((w, i) => {
    if (w.prunable || w.bare) return;
    const path = hostPathOf(w.path, roots);
    if (path === undefined) return;
    out.push({ path, label: checkoutLabel(w), main: i === 0 });
  });
  const [first, ...rest] = out;
  if (first === undefined) return [];
  return first.main ? [first, ...rest.sort((a, b) => cmp(a.label, b.label) || cmp(a.path, b.path))] : out;
}

function checkoutLabel(w: CodeWorktree): string {
  if (w.branch !== null) return w.branch.replace(/^refs\/heads\//, "");
  if (w.head !== null) return `detached at ${w.head.slice(0, 10)}`;
  return "no commit";
}

const cmp = (a: string, b: string): number => (a < b ? -1 : a > b ? 1 : 0);

/** The last component of a path: how a checkout's directory is named beside its branch. */
export function baseName(path: string): string {
  const parts = path.replace(/\/+$/, "").split("/");
  return parts[parts.length - 1] ?? path;
}

// ---- changed files ----------------------------------------------------------------------------------

/** The statuses jkb reports, and the word each is shown as. Anything else is shown as its letter. */
export const STATUS_WORDS: Readonly<Record<string, string>> = {
  A: "added",
  M: "modified",
  D: "deleted",
  R: "renamed",
  C: "copied",
  T: "type changed",
  I: "ignored",
};

/** A status's one letter, as the tree draws it: the first letter of what jkb said, upper-cased. */
export function statusLetter(status: string): string {
  return (status[0] ?? "?").toUpperCase();
}

/** The changed files, looked up by path; and every directory that holds one, by its path. */
export interface ChangeIndex {
  readonly files: ReadonlyMap<string, CodeChange>;
  readonly dirs: ReadonlySet<string>;
}

export const NO_CHANGES: ChangeIndex = { files: new Map(), dirs: new Set() };

export function indexChanges(changes: readonly CodeChange[]): ChangeIndex {
  const files = new Map<string, CodeChange>();
  const dirs = new Set<string>();
  for (const c of changes) {
    files.set(c.path, c);
    const parts = c.path.split("/");
    for (let i = 1; i < parts.length; i++) dirs.add(parts.slice(0, i).join("/"));
  }
  return { files, dirs };
}

/** `rel` joined under directory `dir` (`""` is the top). */
export function childPath(dir: string, name: string): string {
  return dir === "" ? name : `${dir}/${name}`;
}

/** One row of the tree: an entry of a directory, or a changed file that is no longer on disk. */
export interface TreeEntry {
  readonly name: string;
  readonly path: string;
  readonly kind: CodeEntry["kind"];
  readonly leadsTo?: CodeEntry["leadsTo"];
  /** Its change, when it is a changed file. */
  readonly change?: CodeChange;
  /** A directory holding a changed file. */
  readonly holdsChanges: boolean;
  /** A changed file that is not on disk (deleted): listed from the changes, not the directory. */
  readonly gone: boolean;
}

/** Directories first, then files, each by name. */
function treeOrder(a: TreeEntry, b: TreeEntry): number {
  const ad = a.kind === "dir" || (a.kind === "link" && a.leadsTo === "dir");
  const bd = b.kind === "dir" || (b.kind === "link" && b.leadsTo === "dir");
  if (ad !== bd) return ad ? -1 : 1;
  return cmp(a.name, b.name);
}

/**
 * Directory `dir`'s rows: its entries as main listed them, each marked with its change, and the
 * changed files directly in it that are no longer on disk (a deletion, or a rename's old side is not
 * listed: the rename is its new path).
 */
export function treeEntries(dir: string, listing: CodeListing, changes: ChangeIndex): readonly TreeEntry[] {
  const rows: TreeEntry[] = listing.entries.map((e) => {
    const path = childPath(dir, e.name);
    const change = e.kind === "dir" ? undefined : changes.files.get(path);
    return {
      name: e.name,
      path,
      kind: e.kind,
      ...(e.leadsTo === undefined ? {} : { leadsTo: e.leadsTo }),
      ...(change === undefined ? {} : { change }),
      holdsChanges: e.kind === "dir" && changes.dirs.has(path),
      gone: false,
    };
  });
  const listed = new Set(listing.entries.map((e) => e.name));
  for (const c of changes.files.values()) {
    const slash = c.path.lastIndexOf("/");
    const parent = slash === -1 ? "" : c.path.slice(0, slash);
    const name = c.path.slice(slash + 1);
    if (parent !== dir || listed.has(name)) continue;
    rows.push({ name, path: c.path, kind: "file", change: c, holdsChanges: false, gone: true });
  }
  return rows.sort(treeOrder);
}

/**
 * The tree folded to the changed files alone (the filter): directory `dir`'s rows, built from the
 * changes and nothing else, so a deleted file is listed beside the rest, marked gone.
 */
export function changedEntries(dir: string, changes: ChangeIndex): readonly TreeEntry[] {
  const prefix = dir === "" ? "" : `${dir}/`;
  const dirs = new Set<string>();
  const rows: TreeEntry[] = [];
  for (const c of changes.files.values()) {
    if (!c.path.startsWith(prefix)) continue;
    const rest = c.path.slice(prefix.length);
    const slash = rest.indexOf("/");
    if (slash === -1) {
      rows.push({ name: rest, path: c.path, kind: "file", change: c, holdsChanges: false, gone: statusLetter(c.status) === "D" });
    } else {
      dirs.add(rest.slice(0, slash));
    }
  }
  for (const name of dirs) rows.push({ name, path: childPath(dir, name), kind: "dir", holdsChanges: true, gone: false });
  return rows.sort(treeOrder);
}

// ---- languages --------------------------------------------------------------------------------------

/** The languages the viewer colours. A file of any other type is drawn plain. */
export type LanguageKey =
  | "javascript"
  | "jsx"
  | "typescript"
  | "tsx"
  | "rust"
  | "json"
  | "markdown"
  | "css"
  | "html"
  | "python"
  | "yaml"
  | "sql"
  | "shell"
  | "toml"
  | "go"
  | "dockerfile"
  | "diff";

const BY_EXTENSION: Readonly<Record<string, LanguageKey>> = {
  js: "javascript",
  mjs: "javascript",
  cjs: "javascript",
  jsx: "jsx",
  ts: "typescript",
  mts: "typescript",
  cts: "typescript",
  tsx: "tsx",
  rs: "rust",
  json: "json",
  jsonc: "json",
  md: "markdown",
  markdown: "markdown",
  css: "css",
  html: "html",
  htm: "html",
  py: "python",
  yml: "yaml",
  yaml: "yaml",
  sql: "sql",
  sh: "shell",
  bash: "shell",
  zsh: "shell",
  toml: "toml",
  go: "go",
  diff: "diff",
  patch: "diff",
};

const BY_NAME: Readonly<Record<string, LanguageKey>> = {
  Dockerfile: "dockerfile",
  "Cargo.lock": "toml",
  ".zshrc": "shell",
  ".bashrc": "shell",
  ".profile": "shell",
};

/** The language that colours `path`, by its name or extension, or `undefined` to draw it plain. */
export function languageKey(path: string): LanguageKey | undefined {
  const name = baseName(path);
  const named = Object.hasOwn(BY_NAME, name) ? BY_NAME[name] : undefined;
  if (named !== undefined) return named;
  if (name.startsWith("Dockerfile.")) return "dockerfile";
  const dot = name.lastIndexOf(".");
  if (dot <= 0) return undefined;
  const ext = name.slice(dot + 1).toLowerCase();
  return Object.hasOwn(BY_EXTENSION, ext) ? BY_EXTENSION[ext] : undefined;
}

// ---- the diff's layout, remembered ------------------------------------------------------------------

/** Two columns side by side (the default), or one unified column. */
export type DiffLayout = "split" | "unified";

/** Where the layout is kept: once for the window, so it holds across files and checkouts. */
export const DIFF_LAYOUT_KEY = "jkb.app.code.diffLayout";

/** A stored layout read back: anything but `unified` is side by side. */
export function parseDiffLayout(stored: string | null): DiffLayout {
  return stored === "unified" ? "unified" : "split";
}

// ---- what the viewer shows --------------------------------------------------------------------------

/**
 * What a chosen file opens as: its diff when it is a changed file and a base is known to diff against,
 * else the file. A deleted file has no file to show, so it is its diff or nothing.
 */
export function opensAs(change: CodeChange | undefined, base: string | undefined): "diff" | "file" {
  return change !== undefined && base !== undefined ? "diff" : "file";
}
