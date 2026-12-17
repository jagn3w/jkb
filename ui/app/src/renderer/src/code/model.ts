//! The Code tab's rules, as data (the Code tab design): which repositories and checkouts the picker
//! offers, how the changed files mark the tree and fold it to only themselves, which language colours a
//! file, and the remembered diff layout.
//
// Pure (no React, no DOM, no CodeMirror), so the tab's rules are tested without a window. Everything
// here is read from a repository the container can write: names are shown as text, never as markup.

import type { CodeChange, CodeWorktree, SessionCard, WorktreesAnswer } from "@jkb/core";

import type { CodeEntry, CodeListing, ExecPinCheck } from "../../../shared/bridge";
import { hostPathOf, type TerminalRoots } from "../../../shared/terminal";
import { clock } from "../executions/review";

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

/** A task a checkout is known by: the one a running session in it works on. */
export interface CheckoutTask {
  readonly uid: string;
  readonly title: string;
}

/** One checkout the picker offers: where it is on the host, and how it is named. */
export interface CheckoutChoice {
  /** Its path on the host: what every read is asked with. */
  readonly path: string;
  /** Its branch, else its task's title, else its directory's name: never a commit id. */
  readonly name: string;
  /** Shown muted beside the name: its directory's name, or `detached at <short head>`. */
  readonly detail: string;
  /** The task a session in it works on, when the app knows one. */
  readonly task?: CheckoutTask;
  /**
   * Every commit it holds is on the verified default branch (`true`: removing it would lose no
   * commit), or it holds commits that are not (`false`); `null` when not known, and always for the
   * repository's own checkout, which is never stale.
   */
  readonly landed: boolean | null;
  /** The repository's own checkout (git lists it first), not one added beside it. */
  readonly main: boolean;
}

/** A session the app knows of, by the checkout it runs in (in the host's spelling). */
export interface CheckoutSession {
  readonly dir: string;
  readonly task: CheckoutTask;
}

/**
 * The task a session works on, as its summary names it: the task rung of its name, else its main
 * agent's task. `undefined` for a session working on no task, or one not summarized yet.
 */
export function sessionTask(card: SessionCard | undefined): CheckoutTask | undefined {
  if (card === undefined) return undefined;
  if (card.name.rung === "task") return { uid: card.name.uid, title: card.name.title };
  const main = card.agents.find((a) => a.agent_id === null && a.task !== null);
  return main?.task == null ? undefined : { uid: main.task, title: main.task_title ?? main.task };
}

/** A session as the Sessions tab lists it: where it runs (either side's spelling), and its task. */
export interface SessionPlace {
  readonly cwd: string;
  readonly live: boolean;
  readonly task: CheckoutTask | undefined;
}

/**
 * The sessions that name a checkout by its task, in the host's spelling: one per directory, a live
 * session's task before an ended one's. A session with no task, no directory, or one outside the
 * repos folder names nothing.
 */
export function checkoutSessions(sessions: readonly SessionPlace[], roots: TerminalRoots): readonly CheckoutSession[] {
  const out = new Map<string, CheckoutSession>();
  for (const s of [...sessions].sort((a, b) => Number(b.live) - Number(a.live))) {
    if (s.task === undefined || s.cwd === "") continue;
    const dir = hostPathOf(s.cwd, roots)?.replace(/\/+$/, "");
    if (dir === undefined || out.has(dir)) continue;
    out.set(dir, { dir, task: s.task });
  }
  return [...out.values()];
}

/** The checkouts of a repository, grouped as the picker shows them. */
export interface CheckoutGroups {
  /** The repository's own checkout, when the host can see it. */
  readonly own: CheckoutChoice | undefined;
  /** The other checkouts: on a branch, by name; then the detached ones, by directory. */
  readonly checkouts: readonly CheckoutChoice[];
  /**
   * Claude Code's agent copies (`.claude/worktrees/agent-<hex>` under the repository's own
   * checkout): the unlanded first (they hold work), then the landed, each by name. `landed` counts
   * the landed ones; `hidden` the ones the host cannot find, which are counted and never offered.
   */
  readonly agents: { readonly choices: readonly CheckoutChoice[]; readonly landed: number; readonly hidden: number };
}

export const NO_CHECKOUTS: CheckoutGroups = { own: undefined, checkouts: [], agents: { choices: [], landed: 0, hidden: 0 } };

/** Every choice of `groups`, in the order the picker shows them. */
export function allChoices(groups: CheckoutGroups): readonly CheckoutChoice[] {
  return [...(groups.own === undefined ? [] : [groups.own]), ...groups.checkouts, ...groups.agents.choices];
}

/** Claude Code's name for an agent's copy: `agent-` and a hex id. */
const AGENT_NAME = /^agent-[0-9a-f]+$/;

/** Whether `path` is one of Claude Code's agent copies of the checkout at `top`. */
export function isAgentCopy(path: string, top: string | undefined): boolean {
  if (top === undefined) return false;
  const prefix = `${top.replace(/\/+$/, "")}/.claude/worktrees/`;
  return path.startsWith(prefix) && AGENT_NAME.test(path.slice(prefix.length));
}

/**
 * The checkouts of a repository the Code tab can open, grouped: the repository's own checkout (git's
 * first), the other checkouts, and Claude Code's agent copies folded apart, since they pile up. Only
 * the ones the host can see under the repos directory are offered: a checkout git cannot find from
 * the host (`prunable`: made under a directory only the container sees, or deleted), one outside
 * the repos directory, and a bare repository (it has no files) are not; an agent copy the host
 * cannot find is counted in `agents.hidden`.
 *
 * Each is named by its branch, else the task a session in it works on (`sessions`), else its
 * directory's name, so no name is a commit id; the short head goes to the muted detail.
 */
export function checkoutGroups(answer: WorktreesAnswer, roots: TerminalRoots, sessions: readonly CheckoutSession[] = []): CheckoutGroups {
  if (answer.state !== "listed") return NO_CHECKOUTS;
  const [first] = answer.worktrees;
  const top = first === undefined ? undefined : hostPathOf(first.path, roots);
  let own: CheckoutChoice | undefined;
  const branches: CheckoutChoice[] = [];
  const detached: CheckoutChoice[] = [];
  const agents: CheckoutChoice[] = [];
  let hidden = 0;
  answer.worktrees.forEach((w, i) => {
    if (w.bare) return;
    const path = hostPathOf(w.path, roots);
    if (path === undefined) return;
    const agent = i !== 0 && isAgentCopy(path, top);
    if (w.prunable) {
      if (agent) hidden += 1;
      return;
    }
    const choice = checkoutChoice(w, path, i === 0, sessions);
    if (i === 0) own = choice;
    else if (agent) agents.push(choice);
    else if (w.branch !== null) branches.push(choice);
    else detached.push(choice);
  });
  const byName = (a: CheckoutChoice, b: CheckoutChoice): number => cmp(a.name, b.name) || cmp(a.path, b.path);
  const byDir = (a: CheckoutChoice, b: CheckoutChoice): number => cmp(baseName(a.path), baseName(b.path)) || cmp(a.path, b.path);
  const unlandedFirst = (a: CheckoutChoice, b: CheckoutChoice): number => Number(a.landed === true) - Number(b.landed === true) || byName(a, b);
  return {
    own,
    checkouts: [...branches.sort(byName), ...detached.sort(byDir)],
    agents: { choices: agents.sort(unlandedFirst), landed: agents.filter((c) => c.landed === true).length, hidden },
  };
}

function checkoutChoice(w: CodeWorktree, path: string, main: boolean, sessions: readonly CheckoutSession[]): CheckoutChoice {
  const dir = baseName(path);
  const task = w.branch === null ? sessions.find((s) => s.dir.replace(/\/+$/, "") === path.replace(/\/+$/, ""))?.task : undefined;
  const name = w.branch !== null ? w.branch.replace(/^refs\/heads\//, "") : (task?.title ?? dir);
  const detail = main
    ? "the repository's own"
    : w.branch !== null
      ? dir
      : w.head !== null
        ? `${task === undefined ? "" : `${dir}, `}detached at ${w.head.slice(0, 10)}`
        : "no commit";
  // The repository's own checkout is never stale: it cannot be removed, and it is usually on main.
  return { path, name, detail, ...(task === undefined ? {} : { task }), landed: main ? null : w.landed, main };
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

/**
 * The changed files, looked up by path; every directory that holds one, by its path; and the
 * sandbox's mask placeholders, which are on disk but are not changes (`jkb code changes`' `masks`).
 */
export interface ChangeIndex {
  readonly files: ReadonlyMap<string, CodeChange>;
  readonly dirs: ReadonlySet<string>;
  readonly masks: ReadonlySet<string>;
}

export const NO_CHANGES: ChangeIndex = { files: new Map(), dirs: new Set(), masks: new Set() };

export function indexChanges(changes: readonly CodeChange[], masks: readonly string[] = []): ChangeIndex {
  const files = new Map<string, CodeChange>();
  const dirs = new Set<string>();
  for (const c of changes) {
    files.set(c.path, c);
    const parts = c.path.split("/");
    for (let i = 1; i < parts.length; i++) dirs.add(parts.slice(0, i).join("/"));
  }
  return { files, dirs, masks: new Set(masks) };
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
  /** One of the sandbox's mask placeholders: drawn muted, explained, and never marked a change. */
  readonly mask?: true;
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
    const mask = e.kind === "file" && change === undefined && changes.masks.has(path);
    return {
      name: e.name,
      path,
      kind: e.kind,
      ...(e.leadsTo === undefined ? {} : { leadsTo: e.leadsTo }),
      ...(change === undefined ? {} : { change }),
      holdsChanges: e.kind === "dir" && changes.dirs.has(path),
      gone: false,
      ...(mask ? { mask: true as const } : {}),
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

// ---- opened from a review ---------------------------------------------------------------------------
//
// The Code tab design, "Reached from a review": each path of a review opens its diff here, and *Open in
// Code* the whole change — the request's directory, against the base the review used, the changed files
// shown — under a banner saying whether the directory still matches the request's pin.

/**
 * The change a review's path is in Code: the change at that path, or the rename whose old side it is.
 * The review lists paths with renames off (a rename is its old path deleted and its new path added),
 * and Code finds renames, so a rename's old path is found through the rename.
 */
export function changeFor(index: ChangeIndex, path: string): CodeChange | undefined {
  const at = index.files.get(path);
  if (at !== undefined) return at;
  for (const c of index.files.values()) if (c.oldPath === path) return c;
  return undefined;
}

/** The folders that hold `path`, outermost first: what is opened so the file shows in the tree. */
export function ancestors(path: string): readonly string[] {
  const parts = path.split("/");
  const out: string[] = [];
  for (let i = 1; i < parts.length; i++) out.push(parts.slice(0, i).join("/"));
  return out;
}

/** The repository a directory under the repos folder `reposDir` is in, as the picker names it. */
export function repoOf(dir: string, reposDir: string): string | undefined {
  const root = reposDir.replace(/\/+$/, "");
  if (!dir.startsWith(`${root}/`)) return undefined;
  const name = dir.slice(root.length + 1).split("/")[0];
  return name === undefined || name === "" ? undefined : name;
}

/** What the banner over a review's directory last found: checking, the check, or why none came back. */
export type PinState =
  | { readonly kind: "checking" }
  | { readonly kind: "checked"; readonly check: ExecPinCheck }
  | { readonly kind: "failed"; readonly error: string };

/** The banner's words, and its colour: the pin holds, it moved (Run will refuse), or neither is known. */
export interface PinBanner {
  readonly tone: "match" | "changed" | "unknown";
  readonly text: string;
}

/** How often the banner checks the pin again while the Code tab is on screen. */
export const PIN_RECHECK_MS = 10_000;

/**
 * The banner over a directory opened from request `id`'s review: whether the directory as it is now
 * still matches the request's pin. Run stays the review's, gated by its own re-check: the banner only
 * says what it found, and nothing in Code can enable Run.
 */
export function pinBanner(id: string, state: PinState): PinBanner {
  if (state.kind === "checking") return { tone: "unknown", text: `Checking this directory against ${id}'s pin…` };
  if (state.kind === "failed") return { tone: "unknown", text: `The pin could not be checked: ${state.error}` };
  const c = state.check;
  const at = clock(c.checkedAt);
  switch (c.state) {
    case "match":
      return { tone: "match", text: `Matches the request's pin, checked ${at}` };
    case "differs":
      return { tone: "changed", text: `Changed since the request's pin, checked ${at}: Run will refuse it` };
    case "not_pending":
      return { tone: "unknown", text: `${id} is ${c.requestState}, so nothing waits to run: this is the directory as it is now, checked ${at}` };
    case "unchecked":
      return { tone: "unknown", text: `The pin could not be checked at ${at}: ${c.message}` };
  }
}
