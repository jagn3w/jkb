//! The Code tab in the window (the Code tab design): which repositories and checkouts the picker
//! offers, how the changed files mark the tree and the filter folds it, which language colours a file,
//! the remembered diff layout, and what the tree and the viewer draw. Main's reads are code.test.mjs's.
//
// The renderer modules are bundled with esbuild and rendered with react-dom/server, as in
// shell.test.mjs: no Electron, no DOM.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-code-tab-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry, contents) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({
    ...(contents === undefined ? { entryPoints: [entry] } : { stdin: { contents, resolveDir: path.dirname(entry), loader: "tsx" } }),
    bundle: true,
    format: "cjs",
    platform: "node",
    jsx: "automatic",
    outfile,
    logLevel: "silent",
  });
  return require(outfile);
}

const src = path.join(here, "..", "src", "renderer", "src");
const m = await load(path.join(src, "code", "model.ts"));

const roots = { container: "jkb-dev", containerRepos: "/home/vscode/repos", hostRepos: "/Users/me/repos", hostReposReal: "/Users/me/repos", hostHome: "/Users/me" };
const H = "a".repeat(40);

test("the picker offers the folders under the repos folder, not a dot-folder, a file or a link out", () => {
  const listing = {
    entries: [
      { name: ".cache", kind: "dir" },
      { name: "README", kind: "file" },
      { name: "jkb", kind: "dir" },
      { name: "notes", kind: "link", leadsTo: "dir" },
      { name: "out", kind: "link", leadsTo: "outside" },
      { name: "zed", kind: "dir" },
    ],
    truncated: false,
  };
  assert.deepEqual(m.repoChoices(listing), ["jkb", "notes", "zed"]);
});

const wt = (over) => ({ path: "/Users/me/repos/jkb", head: H, branch: "refs/heads/main", detached: false, bare: false, locked: false, prunable: false, landed: null, ...over });
const B = "b".repeat(40);
const C = "c".repeat(40);

test("the checkouts offered are the ones the host can see, under the repos folder, the repository's own first", () => {
  const answer = {
    state: "listed",
    worktrees: [
      wt({ branch: "refs/heads/zzz-main" }),
      // Made in the container, under its spelling of the repos folder: read on the host's.
      wt({ path: "/home/vscode/repos/jkb/.claude/worktrees/zz", branch: "refs/heads/zz" }),
      wt({ path: "/Users/me/repos/jkb-wt/aa", branch: null, detached: true }),
      // Only the container sees it: git cannot find it from the host.
      wt({ path: "/home/vscode/.cache/jkb-wt/x", branch: "refs/heads/x", prunable: true }),
      // Outside the repos folder on either side.
      wt({ path: "/tmp/elsewhere", branch: "refs/heads/y" }),
      wt({ path: "/Users/me/repos/bare.git", branch: null, bare: true }),
    ],
  };
  const g = m.checkoutGroups(answer, roots);
  // The repository's own is git's first, whatever its name sorts as.
  assert.deepEqual(g.own, { path: "/Users/me/repos/jkb", name: "zzz-main", detail: "the repository's own", landed: null, main: true });
  assert.deepEqual(g.checkouts, [
    { path: "/Users/me/repos/jkb/.claude/worktrees/zz", name: "zz", detail: "zz", landed: null, main: false },
    { path: "/Users/me/repos/jkb-wt/aa", name: "aa", detail: `detached at ${H.slice(0, 10)}`, landed: null, main: false },
  ]);
  assert.deepEqual(g.agents, { choices: [], landed: 0, hidden: 0 });
  assert.deepEqual(m.checkoutGroups({ state: "error", message: "x" }, roots), m.NO_CHECKOUTS);
  assert.deepEqual(m.checkoutGroups({ state: "no_repo" }, roots), m.NO_CHECKOUTS);
  // The repository's own checkout gone from the host: the rest are offered, none called its own.
  const rest = m.checkoutGroups({ state: "listed", worktrees: [wt({ prunable: true }), wt({ path: "/Users/me/repos/b", branch: "refs/heads/b" })] }, roots);
  assert.equal(rest.own, undefined);
  assert.deepEqual(m.allChoices(rest).map((c) => c.path), ["/Users/me/repos/b"]);
});

test("the picker groups the checkouts: the repository's own, then branches by name, then detached ones by folder, then agent copies", () => {
  const agent = (hex, over) => wt({ path: `/home/vscode/repos/jkb/.claude/worktrees/agent-${hex}`, branch: null, detached: true, ...over });
  const answer = {
    state: "listed",
    worktrees: [
      wt({}),
      agent("aa01", { landed: true }),
      wt({ path: "/Users/me/repos/jkb-wt/zeta", branch: "refs/heads/alpha" }),
      agent("bb02", { landed: false, head: B }),
      wt({ path: "/Users/me/repos/jkb-wt/graft", branch: null, detached: true, head: C }),
      agent("cc03", { landed: null }),
      // Gone from the host: counted, never offered.
      agent("dd04", { prunable: true }),
      agent("ee05", { landed: true, branch: "refs/heads/worktree-agent-ee05" }),
      wt({ path: "/Users/me/repos/jkb-wt/beta", branch: "refs/heads/beta" }),
      wt({ path: "/Users/me/repos/jkb-wt/docs-export", branch: null, detached: true }),
      // Named like an agent's copy, but not where Claude Code puts them: a named checkout.
      wt({ path: "/Users/me/repos/jkb-wt/agent-ff06", branch: null, detached: true }),
      wt({ path: "/Users/me/repos/jkb/.claude/worktrees/agent-x", branch: null, detached: true }),
    ],
  };
  const g = m.checkoutGroups(answer, roots);
  assert.equal(g.own.path, "/Users/me/repos/jkb");
  assert.deepEqual(
    g.checkouts.map((c) => c.name),
    ["alpha", "beta", "agent-ff06", "agent-x", "docs-export", "graft"],
    "branches by name, then detached ones by their folder",
  );
  assert.deepEqual(
    g.agents.choices.map((c) => [c.name, c.landed]),
    [["agent-bb02", false], ["agent-cc03", null], ["agent-aa01", true], ["worktree-agent-ee05", true]],
    "the unlanded (they hold work) first, then the landed, each by name",
  );
  assert.equal(g.agents.landed, 2);
  assert.equal(g.agents.hidden, 1);
  assert.ok(!m.allChoices(g).some((c) => c.path.endsWith("agent-dd04")), "a copy the host cannot find is not offered");
  // No name is a commit id when a branch, a task or a folder names it: the head goes to the detail.
  for (const c of m.allChoices(g)) assert.doesNotMatch(c.name, /[0-9a-f]{10}/, c.name);
  assert.equal(g.agents.choices[0].detail, `detached at ${B.slice(0, 10)}`);
  // A session the app knows of names a detached copy by its task.
  const named = m.checkoutGroups(answer, roots, [{ dir: "/Users/me/repos/jkb/.claude/worktrees/agent-bb02", task: { uid: "task:t", title: "Fix the lexer" } }]);
  const lexer = named.agents.choices.find((c) => c.path.endsWith("agent-bb02"));
  assert.equal(lexer.name, "Fix the lexer");
  assert.deepEqual(lexer.task, { uid: "task:t", title: "Fix the lexer" });
  assert.equal(lexer.detail, `agent-bb02, detached at ${B.slice(0, 10)}`);
  // An agent copy is told by its place under the repository's own checkout, not its name alone.
  assert.equal(m.isAgentCopy("/r/jkb/.claude/worktrees/agent-0a1b", "/r/jkb"), true);
  assert.equal(m.isAgentCopy("/r/jkb/.claude/worktrees/agent-0a1b/sub", "/r/jkb"), false);
  assert.equal(m.isAgentCopy("/r/other/.claude/worktrees/agent-0a1b", "/r/jkb"), false);
  assert.equal(m.isAgentCopy("/r/jkb/.claude/worktrees/agent-XYZ", "/r/jkb"), false);
});

test("the repository's own checkout is never marked landed: it cannot be removed", () => {
  const g = m.checkoutGroups({ state: "listed", worktrees: [wt({ landed: true }), wt({ path: "/Users/me/repos/jkb-wt/b", branch: "refs/heads/b", landed: true })] }, roots);
  assert.equal(g.own.landed, null);
  assert.equal(g.checkouts[0].landed, true, "another checkout still is");
});

test("the sessions the Sessions tab read name their checkouts by task, a live one first, in the host's spelling", () => {
  const card = (over) => ({ name: { rung: "branch", branch: "x" }, agents: [], ...over });
  const agent = (over) => ({ agent_id: null, task: null, task_title: null, ...over });
  assert.deepEqual(m.sessionTask(card({ name: { rung: "task", uid: "task:a", title: "Fix the lexer", more: 0 } })), { uid: "task:a", title: "Fix the lexer" });
  assert.deepEqual(m.sessionTask(card({ agents: [agent({ agent_id: "sub", task: "task:s", task_title: "Sub" }), agent({ task: "task:m", task_title: "Main" })] })), { uid: "task:m", title: "Main" }, "the main agent's task, not a subagent's");
  assert.deepEqual(m.sessionTask(card({ agents: [agent({ task: "task:m" })] })), { uid: "task:m", title: "task:m" }, "a task with no title is named by its id");
  assert.equal(m.sessionTask(card({})), undefined);
  assert.equal(m.sessionTask(undefined), undefined, "not summarized yet");
  const t = (uid) => ({ uid, title: uid });
  const wt1 = "/home/vscode/repos/jkb/.claude/worktrees/agent-a1";
  assert.deepEqual(
    m.checkoutSessions(
      [
        { cwd: wt1, live: false, task: t("task:ended") },
        { cwd: `${wt1}/`, live: true, task: t("task:live") },
        { cwd: "/Users/me/repos/jkb-wt/b", live: true, task: undefined },
        { cwd: "", live: true, task: t("task:nowhere") },
        { cwd: "/tmp/elsewhere", live: true, task: t("task:outside") },
      ],
      roots,
    ),
    [{ dir: "/Users/me/repos/jkb/.claude/worktrees/agent-a1", task: t("task:live") }],
  );
});

test("the Code tab names checkouts by the sessions the Sessions tab publishes, through no read of its own", () => {
  const tab = fs.readFileSync(path.join(src, "tabs", "CodeTab.tsx"), "utf8");
  const sessionsTab = fs.readFileSync(path.join(src, "tabs", "SessionsTab.tsx"), "utf8");
  const app = fs.readFileSync(path.join(src, "App.tsx"), "utf8");
  const shared = fs.readFileSync(path.join(src, "code", "CheckoutSessions.tsx"), "utf8");
  // Code reads the published sessions and hands them to the grouping.
  assert.match(tab, /const sessions = useCheckoutSessions\(\);/);
  assert.match(tab, /groupsOf\(checkouts\.answer, checkouts\.repoDir, roots, sessions\)/);
  assert.match(tab, /\[checkouts, roots, sessions\]/, "and groups again when they change");
  assert.match(tab, /checkoutGroups\(answer, roots, sessions\)/);
  // The Sessions tab publishes what it already read: each row's directory and its summary's task.
  assert.match(sessionsTab, /publishCheckouts\(checkoutSessions\(named\.map\(\(r\) => \(\{ cwd: r\.cwd, live: r\.live, task: sessionTask\(cards\.get\(r\.session\)\) \}\)\), checkoutRoots\)\)/);
  // One provider holds them for both, around every tab.
  assert.match(app, /<CheckoutSessionsProvider>\s*<Shell /);
  assert.doesNotMatch(shared, /window\.jkb|\bop\(/, "nothing is read for it");
});

test("the checkout picker folds the agent copies under their count, and unfolds them for the open one", async () => {
  const { render, agentsShown } = await load(
    path.join(src, "checkout-picker-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { CheckoutPicker, agentsShown } from "./code/CheckoutPicker";
     export { agentsShown };
     export const render = (props) => renderToString(<CheckoutPicker disabled={false} onAgentsOpen={() => {}} onPick={() => {}} initiallyOpen {...props} />);`,
  );
  const agent = (hex, over) => wt({ path: `/Users/me/repos/jkb/.claude/worktrees/agent-${hex}`, branch: null, detached: true, ...over });
  const answer = { state: "listed", worktrees: [wt({}), wt({ path: "/Users/me/repos/jkb-wt/b", branch: "refs/heads/b" }), agent("a1", { landed: true }), agent("b2", { landed: false }), agent("c3", { prunable: true })] };
  const groups = m.checkoutGroups(answer, roots);
  const folded = render({ groups, value: "/Users/me/repos/jkb", agentsOpen: false }).replaceAll("<!-- -->", "");
  assert.match(folded, /role="listbox"/);
  assert.match(folded, /role="group"/);
  assert.match(folded, /aria-expanded="false"[^>]*>[\s\S]*?Agent copies[\s\S]*?>2[\s\S]*?1 landed[\s\S]*?1 not visible from here/, "folded, with the count, the landed and the hidden");
  assert.doesNotMatch(folded, />agent-a1</, "no agent copy is listed while folded");
  assert.match(folded, />main</);
  assert.match(folded, />b</);
  // Open on one of the copies: unfolded, so the open one is never hidden.
  const inside = render({ groups, value: "/Users/me/repos/jkb/.claude/worktrees/agent-a1", agentsOpen: false }).replaceAll("<!-- -->", "");
  assert.match(inside, /aria-expanded="true"/);
  assert.match(inside, /aria-selected="true"[^>]*data-landed="true"[^>]*>[\s\S]*?>agent-a1<[\s\S]*?landed/, "the open copy, marked landed");
  assert.match(inside, />agent-b2</);
  assert.equal(agentsShown(groups, "/Users/me/repos/jkb", false), false);
  assert.equal(agentsShown(groups, "/Users/me/repos/jkb", true), true, "as the operator left them");
  // A review's directory keeps a row of its own.
  const review = render({ groups, value: "/Users/me/repos/x", agentsOpen: false, extra: { path: "/Users/me/repos/x", name: "exec-7's directory", detail: "x" } }).replaceAll("<!-- -->", "");
  assert.match(review, /aria-selected="true"[^>]*>[\s\S]*?exec-7&#x27;s directory/);
  // The tab remembers the fold per repository, beside the checkout it last opened.
  const tab = fs.readFileSync(path.join(src, "tabs", "CodeTab.tsx"), "utf8");
  assert.match(tab, /const agentsOpenKey = \(repo: string\): string => `jkb\.app\.code\.agentsOpen\.\$\{repo\}`/);
  assert.match(tab, /store\(agentsOpenKey\(repo\), open \? "open" : "folded"\)/);
});

const changes = [
  { status: "M", path: "src/main.rs" },
  { status: "A", path: "src/new/mod.rs" },
  { status: "D", path: "src/old.rs" },
  { status: "R", path: "README.md", oldPath: "README" },
];

test("changed files mark their rows and the folders above them; a deleted one is listed where it was", () => {
  const index = m.indexChanges(changes);
  assert.deepEqual([...index.dirs].sort(), ["src", "src/new"]);
  const top = m.treeEntries("", { entries: [{ name: "README.md", kind: "file" }, { name: "Cargo.toml", kind: "file" }, { name: "src", kind: "dir" }], truncated: false }, index);
  assert.deepEqual(
    top.map((e) => [e.name, e.change?.status, e.holdsChanges, e.gone]),
    [["src", undefined, true, false], ["Cargo.toml", undefined, false, false], ["README.md", "R", false, false]],
    "folders first, then files, by name; the rename is its new path",
  );
  const srcRows = m.treeEntries("src", { entries: [{ name: "main.rs", kind: "file" }, { name: "lib.rs", kind: "file" }, { name: "new", kind: "dir" }], truncated: false }, index);
  assert.deepEqual(
    srcRows.map((e) => [e.path, e.change?.status, e.gone]),
    [["src/new", undefined, false], ["src/lib.rs", undefined, false], ["src/main.rs", "M", false], ["src/old.rs", "D", true]],
    "the deleted file is listed from the changes, marked gone",
  );
  // A folder never takes a file's change, even one at its own path.
  const odd = m.treeEntries("", { entries: [{ name: "x", kind: "dir" }], truncated: false }, m.indexChanges([{ status: "T", path: "x" }]));
  assert.equal(odd[0].change, undefined);
});

test("the filter folds the tree to the changed files alone, deleted ones included", () => {
  const index = m.indexChanges(changes);
  assert.deepEqual(
    m.changedEntries("", index).map((e) => [e.path, e.kind, e.change?.status]),
    [["src", "dir", undefined], ["README.md", "file", "R"]],
  );
  assert.deepEqual(
    m.changedEntries("src", index).map((e) => [e.path, e.kind, e.gone]),
    [["src/new", "dir", false], ["src/main.rs", "file", false], ["src/old.rs", "file", true]],
  );
  assert.deepEqual(m.changedEntries("", m.NO_CHANGES), []);
});

test("a status is its letter, explained in plain words; an unknown one says what git said", async () => {
  const { EXPLAIN } = await load(path.join(src, "explain.ts"));
  assert.equal(m.statusLetter("R100"), "R");
  assert.match(EXPLAIN.code.status("A"), /^Added/);
  assert.match(EXPLAIN.code.status("D"), /^Deleted/);
  assert.match(EXPLAIN.code.status("R", "old.rs"), /^Renamed.* From old\.rs\.$/);
  assert.match(EXPLAIN.code.status("I"), /ignore rules/);
  assert.match(EXPLAIN.code.status("X"), /as git says it: X\./);
});

test("the language is chosen by the file's name or extension; anything else is drawn plain", () => {
  const cases = {
    "src/main.rs": "rust",
    "ui/app/x.tsx": "tsx",
    "a.ts": "typescript",
    "b.MJS": "javascript",
    "c.jsx": "jsx",
    "Cargo.toml": "toml",
    "Cargo.lock": "toml",
    "x.json": "json",
    "docs/a.md": "markdown",
    "s.css": "css",
    "i.html": "html",
    "p.py": "python",
    ".github/ci.yml": "yaml",
    "q.sql": "sql",
    "scripts/check.sh": "shell",
    "Dockerfile": "dockerfile",
    ".container/Dockerfile.dev": "dockerfile",
    "m.go": "go",
    "fix.patch": "diff",
  };
  for (const [p, want] of Object.entries(cases)) assert.equal(m.languageKey(p), want, p);
  for (const p of ["LICENSE", ".gitignore", "a.unknown", "toString", "x.constructor"]) assert.equal(m.languageKey(p), undefined, p);
});

test("every language the viewer names is one it colours", async () => {
  const editor = await load(path.join(src, "code", "editor.ts"));
  for (const p of ["a.js", "a.jsx", "a.ts", "a.tsx", "a.rs", "a.json", "a.md", "a.css", "a.html", "a.py", "a.yml", "a.sql", "a.sh", "a.toml", "a.go", "Dockerfile", "a.diff"]) {
    const ext = editor.languageFor(p);
    assert.ok(!(Array.isArray(ext) && ext.length === 0), `${p} is coloured`);
  }
  assert.deepEqual(editor.languageFor("LICENSE"), [], "plain");
});

test("the diff layout is side by side unless unified was chosen, and the choice is kept for the window", () => {
  assert.equal(m.parseDiffLayout(null), "split");
  assert.equal(m.parseDiffLayout("unified"), "unified");
  assert.equal(m.parseDiffLayout("split"), "split");
  assert.equal(m.parseDiffLayout("garbage"), "split");
  // The tab reads it once and writes it on every change, under the one key.
  const tab = fs.readFileSync(path.join(src, "tabs", "CodeTab.tsx"), "utf8");
  assert.match(tab, /useState<DiffLayout>\(\(\) => parseDiffLayout\(stored\(DIFF_LAYOUT_KEY\) \?\? null\)\)/);
  assert.match(tab, /const pickLayout = useCallback\(\(next: DiffLayout\) => \{\s*store\(DIFF_LAYOUT_KEY, next\);\s*setLayout\(next\);/);
});

test("a changed file opens as its diff when there is a base, else as the file", () => {
  assert.equal(m.opensAs({ status: "M", path: "a" }, "d".repeat(40)), "diff");
  assert.equal(m.opensAs({ status: "M", path: "a" }, undefined), "file", "no base: nothing to diff against");
  assert.equal(m.opensAs(undefined, "d".repeat(40)), "file");
});

test("the tree draws statuses, a gone file struck, a link out not followed, and folders being read", async () => {
  const { render } = await load(
    path.join(src, "code-tree-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { CodeTree } from "./code/CodeTree";
     export const render = (props) => renderToString(<CodeTree onToggle={() => {}} onPick={() => {}} {...props} />);`,
  );
  const index = m.indexChanges(changes);
  const listings = new Map([
    ["", { kind: "listed", listing: { entries: [{ name: "src", kind: "dir" }, { name: "key", kind: "link", leadsTo: "outside" }, { name: "README.md", kind: "file" }], truncated: true } }],
    ["src", { kind: "loading" }],
  ]);
  const full = render({ listings, open: new Set(["src"]), changes: index, changedOnly: false, selected: "README.md" }).replaceAll("<!-- -->", "");
  assert.match(full, /<ul class="code-tree" role="tree" aria-label="Files">/);
  assert.match(full, /more not listed/, "a folder cut short says so");
  assert.match(full, /aria-expanded="true"[^>]*><button[^>]*data-changed="true"[^>]*>[\s\S]*?>src</, "the open folder holds changes");
  assert.match(full, /Reading…/, "an open folder still being read");
  assert.match(full, /<button[^>]*disabled=""[^>]*>[\s\S]*?>key<[\s\S]*?→ outside/, "a link out is not opened");
  assert.match(full, /data-selected="true"[^>]*>[\s\S]*?README\.md[\s\S]*?data-status="R"[^>]*>R<span[^>]*hidden="">Renamed[^<]*From README\./);
  const filtered = render({ listings: new Map(), open: new Set(), changes: index, changedOnly: true, selected: undefined }).replaceAll("<!-- -->", "");
  assert.match(filtered, /data-gone="true"[^>]*>[\s\S]*?old\.rs[\s\S]*?data-status="D"/, "the deleted file, struck, in the filter");
  assert.match(filtered, /mod\.rs[\s\S]*?data-status="A"/, "every folder open in the filter");
  assert.doesNotMatch(filtered, /Reading…/, "the filter reads nothing: it is built from the changes");
  const none = render({ listings: new Map(), open: new Set(), changes: m.NO_CHANGES, changedOnly: true, selected: undefined });
  assert.match(none, /No changed files\./);
});

test("a sandbox mask placeholder is listed muted and explained, never marked a change nor counted", async () => {
  const { render } = await load(
    path.join(src, "code-tree-mask-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { CodeTree } from "./code/CodeTree";
     export const render = (props) => renderToString(<CodeTree onToggle={() => {}} onPick={() => {}} {...props} />);`,
  );
  const { EXPLAIN } = await load(path.join(src, "explain.ts"));
  const index = m.indexChanges([{ status: "A", path: "new.txt" }], [".bashrc", ".claude/settings.json"]);
  // The count and the filter come from the changes alone: the placeholders are not among them.
  assert.equal(index.files.size, 1);
  assert.deepEqual(m.changedEntries("", index).map((e) => e.path), ["new.txt"]);
  const rows = m.treeEntries("", { entries: [{ name: ".bashrc", kind: "file" }, { name: "new.txt", kind: "file" }, { name: ".claude", kind: "dir" }], truncated: false }, index);
  const bashrc = rows.find((e) => e.name === ".bashrc");
  assert.equal(bashrc.mask, true);
  assert.equal(bashrc.change, undefined);
  assert.equal(rows.find((e) => e.name === ".claude").holdsChanges, false, "a folder holding only a placeholder holds no change");
  assert.equal(rows.find((e) => e.name === "new.txt").mask, undefined);
  const listings = new Map([["", { kind: "listed", listing: { entries: [{ name: ".bashrc", kind: "file" }, { name: "new.txt", kind: "file" }], truncated: false } }]]);
  const out = render({ listings, open: new Set(), changes: index, changedOnly: false, selected: undefined }).replaceAll("<!-- -->", "");
  const row = out.match(/<button[^>]*data-mask="true"[^>]*>[\s\S]*?<\/button>/)?.[0];
  assert.ok(row, "the placeholder's row is marked a placeholder");
  assert.doesNotMatch(row, /data-changed|data-status/, "and carries no change mark");
  assert.ok(row.includes(EXPLAIN.code.mask.replaceAll("'", "&#x27;")), "it explains itself on hover");
  assert.match(out, /new\.txt[\s\S]*?data-status="A"/);
  // The tab hands the placeholders to the index with the files, and counts only the files.
  const tab = fs.readFileSync(path.join(src, "tabs", "CodeTab.tsx"), "utf8");
  assert.match(tab, /indexChanges\(listed\.files, listed\.masks\)/);
  assert.match(tab, /\{listed\.files\.length\}\{listed\.filesTruncated \? "\+" : ""\}/);
});

test("a file too large or not text is named and not drawn; an absent side diffs as empty", async () => {
  const v = await load(
    path.join(src, "code-viewer-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { CodeViewer, diffText, sideWords } from "./code/CodeViewer";
     export { diffText, sideWords };
     export const render = (content) => renderToString(<CodeViewer path="a.bin" content={content} layout="split" />);`,
  );
  assert.match(v.render({ kind: "file", side: { kind: "binary", size: 2048 } }), /a\.bin is not text \(2\.0 KB\), so it is not drawn\./);
  assert.match(v.render({ kind: "file", side: { kind: "too_large", size: 3 * 1024 * 1024 } }), /too large to show \(3\.0 MB\)/);
  assert.match(
    v.render({ kind: "diff", old: { kind: "text", text: "x", size: 1 }, now: { kind: "link", target: "../t" } }),
    /not drawn: at the base it is text, and now it is a link to \.\.\/t\./,
  );
  assert.match(v.render({ kind: "file", side: { kind: "text", text: "fn main() {}", size: 12 } }), /<div class="code-editor"><\/div>/, "text is drawn by the editor, once mounted");
  assert.match(v.render({ kind: "diff", old: { kind: "absent" }, now: { kind: "text", text: "x", size: 1 } }), /<div class="code-editor" data-layout="split"><\/div>/);
  assert.match(v.render({ kind: "failed", error: "a.bin leads outside" }), /class="code-viewer-note code-error">a\.bin leads outside/);
  assert.equal(v.diffText({ kind: "absent" }), "");
  assert.equal(v.diffText({ kind: "binary", size: 1 }), undefined);
});

test("the tab reads only through the bridge, and nothing in it edits", () => {
  const tab = fs.readFileSync(path.join(src, "tabs", "CodeTab.tsx"), "utf8");
  const editor = fs.readFileSync(path.join(src, "code", "editor.ts"), "utf8");
  for (const call of ["list", "read", "worktrees", "changes", "file"]) assert.match(tab, new RegExp(`window\\.jkb\\.code\\.${call}\\(`), call);
  // The pin banner's check is the one other read: nothing here previews, re-checks or runs a request.
  assert.match(tab, /window\.jkb\.exec\.pin\(reviewId\)/);
  assert.doesNotMatch(tab, /window\.jkb\.(?!code\.|exec\.pin\()/, "no other bridge");
  assert.match(editor, /EditorState\.readOnly\.of\(true\)/, "read-only");
  assert.match(editor, /mergeControls: false/, "no accept or reject in the unified diff");
  assert.doesNotMatch(editor, /revertControls/, "nor a revert in the side-by-side one");
});

// ---- reached from a review ----------------------------------------------------------------------

test("a review's path is found in Code's changes, a rename's old side through the rename", () => {
  const index = m.indexChanges(changes);
  assert.equal(m.changeFor(index, "src/main.rs").status, "M");
  // The review lists renames off: README deleted, README.md added. Both open the rename.
  assert.equal(m.changeFor(index, "README").path, "README.md");
  assert.equal(m.changeFor(index, "README.md").status, "R");
  assert.equal(m.changeFor(index, "Cargo.toml"), undefined, "an unchanged path has no change");
  assert.deepEqual(m.ancestors("src/new/mod.rs"), ["src", "src/new"]);
  assert.deepEqual(m.ancestors("README.md"), []);
});

test("a review's directory names its repository for the picker", () => {
  assert.equal(m.repoOf("/Users/me/repos/jkb/.claude/worktrees/x", "/Users/me/repos/"), "jkb");
  assert.equal(m.repoOf("/Users/me/repos/jkb", "/Users/me/repos"), "jkb");
  assert.equal(m.repoOf("/Users/me/repos", "/Users/me/repos"), undefined);
  assert.equal(m.repoOf("/Users/me/reposx/jkb", "/Users/me/repos"), undefined, "a sibling folder is not under it");
});

test("the pin banner says whether the directory still matches, and that Run will refuse when it does not", () => {
  const at = new Date(2026, 11, 13, 14, 2).getTime();
  assert.deepEqual(m.pinBanner("exec-7", { kind: "checked", check: { state: "match", checkedAt: at } }), {
    tone: "match",
    text: "Matches the request's pin, checked 14:02",
  });
  assert.deepEqual(m.pinBanner("exec-7", { kind: "checked", check: { state: "differs", checkedAt: at } }), {
    tone: "changed",
    text: "Changed since the request's pin, checked 14:02: Run will refuse it",
  });
  assert.match(m.pinBanner("exec-7", { kind: "checked", check: { state: "not_pending", requestState: "finished", checkedAt: at } }).text, /^exec-7 is finished, so nothing waits to run/);
  assert.match(m.pinBanner("exec-7", { kind: "checked", check: { state: "unchecked", message: "docker not found", checkedAt: at } }).text, /could not be checked at 14:02: docker not found/);
  assert.equal(m.pinBanner("exec-7", { kind: "checking" }).tone, "unknown", "never green before a check came back");
  assert.equal(m.pinBanner("exec-7", { kind: "failed", error: "x" }).tone, "unknown");
});

test("a review opens Code at its directory and base, and Code has no Run", () => {
  const pane = fs.readFileSync(path.join(src, "executions", "RequestsPane.tsx"), "utf8");
  // Each changed path opens its diff, and Open in Code the whole change, against the review's base.
  assert.match(pane, /nav\.openCode\(\{ dir: diff\.top, base: diff\.against, \.\.\.\(path === undefined \? \{\} : \{ path \}\), review: \{ id: request\.id, session: request\.session \} \}\)/);
  assert.match(pane, /onClick=\{\(\) => onCode\(diff, f\.path\)\}/, "each path");
  assert.match(pane, /onClick=\{\(\) => onCode\(diff\)\}>\s*Open in Code/, "the whole change");
  // The whole patch stays in the review, folded: a details element that is not open.
  assert.match(pane, /<details className="request-patch">\s*<summary>\s*<Explained text=\{EXPLAIN\.requests\.wholePatch\}>Show the whole patch<\/Explained>\s*<\/summary>\s*<DiffPre patch=\{diff\.patch\} \/>/);
  const tab = fs.readFileSync(path.join(src, "tabs", "CodeTab.tsx"), "utf8");
  assert.match(tab, /window\.jkb\.code\.changes\(dir, reviewBase\)/, "read against the base the review used");
  assert.match(tab, /nav\.openSession\(review\.session, \{ request: \{ kind: "review", id: review\.id \} \}\)/, "Back to exec-N opens the review's tab");
  assert.match(tab, /Back to \{id\}/);
  assert.doesNotMatch(tab, />\s*Run\s*</, "no Run in Code");
  // Shown again after Code, the review re-checks its preview before Run is enabled.
  const sessions = fs.readFileSync(path.join(src, "tabs", "SessionsTab.tsx"), "utf8");
  assert.match(sessions, /hidden=\{page !== requestKey\(tab\.id\) \|\| !shown\}/);
});
