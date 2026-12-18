//! The Workflows tab's *Contribute to jkb* (D53.7) without a window: the terminal it opens, and its
//! script run for real — against a real git repository with a local `origin`, and stand-in `jkb` and
//! `gh` programs.
//
// Bundled with esbuild, as in prompts.test.mjs.

import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-workflows-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const src = path.join(here, "..", "src");
const { contributeSpec, CONTRIBUTE_SCRIPT, PACKAGED_FILE } = await load(path.join(src, "renderer", "src", "workflows", "contribute.ts"));
const { parseSpec } = await load(path.join(src, "shared", "terminal.ts"));
const { GIT_SELECTION, GH_SELECTION } = await load(path.join(src, "shared", "gitEnv.ts"));

const ROOTS = { container: "jkb-dev", containerRepos: "/home/vscode/repos", hostRepos: "/Users/me/repos", hostReposReal: "/Users/me/repos", hostHome: "/Users/me" };

test("Contribute opens a container terminal in the jkb checkout, the name a parameter", () => {
  const spec = contributeSpec("swarm-implementer", ROOTS);
  assert.deepEqual(spec, {
    target: "container",
    cwd: "/home/vscode/repos/jkb",
    argv: ["/bin/bash", "-lc", CONTRIBUTE_SCRIPT, "contribute", "swarm-implementer"],
    title: "Contribute · swarm-implementer",
  });
  assert.equal(parseSpec(spec).ok, true, "main accepts it");
  // A name jkb would refuse never reaches a shell.
  assert.equal(contributeSpec("x; rm -rf /", ROOTS), undefined);
  assert.equal(contributeSpec("", ROOTS), undefined);
});

const GIT_ENV = {
  GIT_AUTHOR_NAME: "t",
  GIT_AUTHOR_EMAIL: "t@example.com",
  GIT_COMMITTER_NAME: "t",
  GIT_COMMITTER_EMAIL: "t@example.com",
  GIT_CONFIG_GLOBAL: "/dev/null",
  GIT_CONFIG_NOSYSTEM: "1",
};

function git(cwd, ...args) {
  const r = spawnSync("git", args, { cwd, encoding: "utf8", env: { ...process.env, ...GIT_ENV } });
  assert.equal(r.status, 0, `git ${args.join(" ")}: ${r.stderr}`);
  return r.stdout.trim();
}

/** A bare `origin` with `main` holding the packaged file, and a checkout of it on another branch. */
function repos() {
  const root = fs.mkdtempSync(path.join(work, "repo-"));
  const origin = path.join(root, "origin.git");
  const seed = path.join(root, "seed");
  git(root, "init", "-q", "--bare", "-b", "main", origin);
  git(root, "init", "-q", "-b", "main", seed);
  fs.mkdirSync(path.join(seed, path.dirname(PACKAGED_FILE)), { recursive: true });
  fs.writeFileSync(path.join(seed, PACKAGED_FILE), '{\n  "agents": []\n}\n');
  git(seed, "add", ".");
  git(seed, "commit", "-q", "-m", "seed");
  git(seed, "remote", "add", "origin", origin);
  git(seed, "push", "-q", "origin", "main");
  const checkout = path.join(root, "jkb");
  git(root, "clone", "-q", origin, checkout);
  // The operator is on some branch of their own, with uncommitted work: none of it may be taken.
  git(checkout, "switch", "-q", "-c", "mine");
  fs.writeFileSync(path.join(checkout, "scratch.txt"), "mine\n");
  // The container binds `.git/config` read-only. A held lock is what that looks like to git without
  // a bind mount (measured on git 2.51.1: `worktree add -b` without `--no-track` then fails with
  // `could not lock config file`, as it does in the container), so nothing here may write it.
  fs.writeFileSync(path.join(checkout, ".git", "config.lock"), "");
  return { origin, checkout };
}

/** What the contribution leaves in the checkout: its worktrees and its `agent-template/*` branches. */
function leftovers(checkout) {
  const work = path.join(checkout, ".jkb", "work");
  return {
    worktrees: git(checkout, "worktree", "list").split("\n").length - 1,
    dirs: fs.existsSync(work) ? fs.readdirSync(work) : [],
    branches: git(checkout, "branch", "--list", "agent-template/*"),
  };
}

/** Stand-ins: `jkb` writing an export into the packaged file of the tree it runs in; `gh` logging. */
/**
 * Stand-ins: `jkb` writing an export into the packaged file of the tree it runs in; `gh` logging.
 * `hold`: the first `jkb` marks `reached` and waits while `hold` exists, so a test can start a
 * second run while the first is mid-export. `fixedName`: `mktemp` always answers the same directory, forcing
 * two runs onto one name. `fixedDate`: `date` always answers the same second.
 */
function stand_ins({ refuse = false, hold = false, fixedName = false, fixedDate = false } = {}) {
  const bin = fs.mkdtempSync(path.join(work, "bin-"));
  const log = path.join(bin, "gh.log");
  const holdFile = path.join(bin, "hold");
  const reached = path.join(bin, "reached");
  if (hold) fs.writeFileSync(holdFile, "");
  // Only the first run to get here waits: `mkdir` is atomic, so a second run never holds.
  const wait = hold ? `if mkdir '${reached}' 2>/dev/null; then while [ -e '${holdFile}' ]; do sleep 0.05; done; fi; ` : "";
  const jkb = refuse
    ? 'echo "jkb serve is not reachable" >&2; exit 1'
    : `${wait}printf '{\\n  "agents": ["%s"]\\n}\\n' "$4" > '${PACKAGED_FILE}'; echo "$4 packaged as v1"`;
  fs.writeFileSync(path.join(bin, "jkb"), `#!/bin/bash\n${jkb}\n`, { mode: 0o755 });
  if (fixedDate) fs.writeFileSync(path.join(bin, "date"), "#!/bin/bash\necho 20261009120000\n", { mode: 0o755 });
  if (fixedName) {
    fs.writeFileSync(path.join(bin, "mktemp"), `#!/bin/bash\nd="\${@: -1}"; d="\${d%-*}-fixed"; mkdir -p "$d"; echo "$d"\n`, { mode: 0o755 });
  }
  fs.writeFileSync(
    path.join(bin, "gh"),
    `#!/bin/bash\nprintf '%s|' "$PWD" "GH_REPO=\${GH_REPO-}" "GH_HOST=\${GH_HOST-}" "$@" >> '${log}'\n`,
    { mode: 0o755 },
  );
  const run = (args, cwd, env = {}) =>
    spawnSync("/bin/bash", ["-c", CONTRIBUTE_SCRIPT, "contribute", ...args], {
      cwd,
      encoding: "utf8",
      env: { ...process.env, ...GIT_ENV, PATH: `${bin}:${process.env.PATH}`, ...env },
    });
  const start = (args, cwd) => {
    const child = spawn("/bin/bash", ["-c", CONTRIBUTE_SCRIPT, "contribute", ...args], {
      cwd,
      env: { ...process.env, ...GIT_ENV, PATH: `${bin}:${process.env.PATH}` },
    });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (d) => (stdout += d));
    child.stderr.on("data", (d) => (stderr += d));
    return new Promise((resolve) => child.on("close", (status) => resolve({ status, stdout, stderr })));
  };
  const reachedExport = async () => {
    for (let i = 0; i < 400 && !fs.existsSync(reached); i++) await new Promise((r) => setTimeout(r, 25));
    assert.ok(fs.existsSync(reached), "the first run reached its export");
  };
  const release = () => fs.rmSync(holdFile, { force: true });
  return { run, start, reachedExport, release, gh: () => (fs.existsSync(log) ? fs.readFileSync(log, "utf8") : "") };
}

test("Contribute commits only the exported file, off origin/main, pushes it and opens the pull request", () => {
  const { origin, checkout } = repos();
  const { run, gh } = stand_ins();
  const r = run(["swarm-status"], checkout);
  assert.equal(r.status, 0, r.stderr);
  const branch = /contributed swarm-status on (\S+)/.exec(r.stdout)?.[1];
  assert.match(branch ?? "", /^agent-template\/swarm-status-\d{14}-\w{6}$/);
  // Pushed: one commit on top of main, changing the packaged file and nothing else.
  assert.equal(git(origin, "rev-parse", `${branch}~1`), git(origin, "rev-parse", "main"));
  assert.equal(git(origin, "diff", "--name-only", `main..${branch}`), PACKAGED_FILE);
  assert.match(git(origin, "show", `${branch}:${PACKAGED_FILE}`), /"swarm-status"/);
  // The pull request is asked for that branch, against main.
  const asked = gh();
  assert.match(asked, /\|pr\|create\|--base\|main\|--head\|agent-template\/swarm-status-\d{14}-\w{6}\|--title\|workflow agents: contribute swarm-status\|/);
  // The operator's checkout is untouched, and the worktree and its local branch are gone.
  assert.equal(git(checkout, "branch", "--show-current"), "mine");
  assert.equal(fs.readFileSync(path.join(checkout, "scratch.txt"), "utf8"), "mine\n");
  assert.deepEqual(leftovers(checkout), { worktrees: 0, dirs: [], branches: "" });
  // Nothing recorded an upstream: the config the container cannot write was never asked to change.
  assert.doesNotMatch(r.stderr, /could not lock config/);
});

test("a repository the launching shell selected is never the one contributed to", () => {
  const { origin, checkout } = repos();
  // A victim repository, named by every variable that selects one, and a gh pointed elsewhere.
  const victim = repos();
  const victimHead = git(victim.checkout, "rev-parse", "HEAD");
  const victimGit = path.join(victim.checkout, ".git");
  const env = {
    GIT_DIR: victimGit,
    GIT_WORK_TREE: victim.checkout,
    GIT_COMMON_DIR: victimGit,
    GIT_INDEX_FILE: path.join(victimGit, "index"),
    GIT_OBJECT_DIRECTORY: path.join(victimGit, "objects"),
    GIT_ALTERNATE_OBJECT_DIRECTORIES: path.join(victimGit, "objects"),
    GH_REPO: "someone/else",
    GH_HOST: "example.invalid",
  };
  assert.deepEqual(Object.keys(env).sort(), [...GIT_SELECTION, ...GH_SELECTION].sort(), "every selector is exercised");
  const { run, gh } = stand_ins();
  const r = run(["swarm-status"], checkout, env);
  assert.equal(r.status, 0, r.stderr);
  const branch = /contributed swarm-status on (\S+)/.exec(r.stdout)?.[1];
  assert.equal(git(origin, "rev-parse", `${branch}~1`), git(origin, "rev-parse", "main"));
  assert.match(gh(), /\|GH_REPO=\|GH_HOST=\|pr\|create\|/, "gh resolves the repository from the worktree");
  assert.equal(git(victim.checkout, "rev-parse", "HEAD"), victimHead);
  assert.equal(git(victim.origin, "branch", "--list", "agent-template/*"), "");
});

test("the variables unset are the ones jkb's own git and gh spawns scrub", () => {
  const crates = path.join(here, "..", "..", "..", "crates", "jkb-cli", "src");
  const names = (file, constant) => {
    const text = fs.readFileSync(path.join(crates, file), "utf8");
    const at = text.indexOf(`const ${constant}: &[&str] = &[`);
    assert.notEqual(at, -1, `${constant} in ${file}`);
    const body = text.slice(at, text.indexOf("];", at));
    const code = body
      .split("\n")
      .map((l) => l.replace(/\/\/.*$/, ""))
      .join("\n");
    return [...code.matchAll(/"([A-Z_]+)"/g)].map((m) => m[1]);
  };
  assert.deepEqual([...GIT_SELECTION].sort(), names("gitrepo.rs", "REPO_SELECTION_VARS").sort());
  assert.deepEqual([...GH_SELECTION].sort(), names("pr.rs", "GH_SELECTION_VARS").sort());
  for (const v of [...GIT_SELECTION, ...GH_SELECTION]) assert.match(CONTRIBUTE_SCRIPT, new RegExp(`\\b${v}\\b`));
});

test("a refused export stops before anything is committed or pushed", () => {
  const { origin, checkout } = repos();
  const { run, gh } = stand_ins({ refuse: true });
  const r = run(["swarm-status"], checkout);
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /not reachable/);
  assert.equal(gh(), "", "no pull request");
  assert.equal(git(origin, "branch", "--list", "agent-template/*"), "", "nothing pushed");
  // Nothing is left behind for the next click to pile onto.
  assert.deepEqual(leftovers(checkout), { worktrees: 0, dirs: [], branches: "" });
  const again = run(["swarm-status"], checkout);
  assert.notEqual(again.status, 0);
  assert.deepEqual(leftovers(checkout), { worktrees: 0, dirs: [], branches: "" });
});

test("two contributions started together each get their own name, and both land", async () => {
  const { origin, checkout } = repos();
  const { start, run, reachedExport, release } = stand_ins({ hold: true, fixedDate: true });
  const first = start(["swarm-status"], checkout);
  await reachedExport();
  // The same second, the same template: a second click while the first is mid-export.
  const second = run(["swarm-status"], checkout);
  release();
  const one = await first;
  assert.equal(second.status, 0, second.stderr);
  assert.equal(one.status, 0, one.stderr);
  const branches = git(origin, "branch", "--list", "agent-template/*").split("\n").map((b) => b.trim());
  assert.equal(new Set(branches).size, 2, branches.join(","));
  assert.deepEqual(leftovers(checkout), { worktrees: 0, dirs: [], branches: "" });
});

test("a run that collides with a live one removes nothing of it", async () => {
  const { origin, checkout } = repos();
  const { start, run, reachedExport, release } = stand_ins({ hold: true, fixedName: true, fixedDate: true });
  const first = start(["swarm-status"], checkout);
  await reachedExport();
  const live = git(checkout, "worktree", "list", "--porcelain")
    .split("\n")
    .filter((l) => l.startsWith("worktree "))
    .map((l) => l.slice("worktree ".length))
    .find((w) => w.includes(`${path.sep}.jkb${path.sep}work${path.sep}`));
  assert.ok(live, "the first run's worktree");
  // Forced onto the first run's name, the second is refused before it makes anything...
  const second = run(["swarm-status"], checkout);
  assert.notEqual(second.status, 0);
  assert.match(second.stderr, /already exists/);
  // ...and leaves the first run's worktree and branch where they were.
  assert.ok(fs.existsSync(path.join(live, PACKAGED_FILE)), "the live worktree is intact");
  assert.notEqual(git(checkout, "branch", "--list", "agent-template/*"), "");
  release();
  const one = await first;
  assert.equal(one.status, 0, one.stderr);
  assert.notEqual(git(origin, "branch", "--list", "agent-template/*"), "");
  assert.deepEqual(leftovers(checkout), { worktrees: 0, dirs: [], branches: "" });
});

// The Roles view, rendered to a string (as shell.test.mjs renders the tabs) from what jkb answers
// for every preset (fixtures/workflow-roles.json, held to `workflow.roles` by
// `roles_fixture_matches_presets` in crates/jkb-api).
const rolesFixture = JSON.parse(fs.readFileSync(path.join(here, "fixtures", "workflow-roles.json"), "utf8"));

async function loadTsx(name, contents) {
  const outfile = path.join(work, `${name}.cjs`);
  await esbuild.build({
    stdin: { contents, resolveDir: path.join(src, "renderer", "src"), loader: "tsx" },
    bundle: true,
    format: "cjs",
    platform: "node",
    jsx: "automatic",
    outfile,
    logLevel: "silent",
  });
  return require(outfile);
}

const views = await loadTsx(
  "roles-entry",
  `import { renderToString } from "react-dom/server";
   import { RolesTable, RolePanel, RolePending, NO_AGENT } from "./workflows/RolesView";
   import { AgentPanel } from "./workflows/AgentPanel";
   import { TerminalProvider } from "./terminal/TerminalProvider";
   const none = () => {};
   export { NO_AGENT };
   export const table = (view, agents) =>
     renderToString(<RolesTable view={view} agents={agents} selected={undefined} onSelect={none} onOpenAgent={none} />);
   export const panel = (view, role, agents) =>
     renderToString(<RolePanel view={view} role={view.roles.find((r) => r.name === role)} agents={agents} onClose={none} onOpenAgent={none} />);
   export const pending = (name, message) => renderToString(<RolePending name={name} message={message} onClose={none} />);
   export const agentPanel = (agent) =>
     renderToString(<TerminalProvider><AgentPanel agent={agent} roles={[agent.role]} onSaved={none} onNotice={none} onOpenRole={none} /></TerminalProvider>);`,
);

const strip = (html) => html.replaceAll("<!-- -->", "");
const loaded = (agents) => ({ kind: "loaded", agents });
/** The `<tr>` of `role` in a rendered table. */
const row = (html, role) => {
  const m = new RegExp(`<tr data-role="${role}"[^>]*>([\\s\\S]*?)</tr>`).exec(html);
  assert.ok(m, `no row for ${role}`);
  return m[1];
};

const IMPLEMENTER = {
  name: "swarm-implementer",
  version: 1,
  source: "packaged",
  workflow: "task-swarm",
  role: "implementer",
  role_ops: ["read"],
  fragment: false,
  describe: "Builds one piece of work.",
  template: "Build {{what}}.",
  placeholders: ["what"],
  permissions: { isolation: "worktree", model: null, writes: "code" },
  hands_off_to: [],
  based_on: null,
  defined_at: null,
  packaged_version: 1,
  overrides_packaged: false,
  behind_packaged: false,
  packaged_base: 1,
  matches_packaged: false,
};

test("the Roles view lists every role, one with no agent as done by hand", () => {
  const view = rolesFixture["design-reviewed"];
  // A reviewer has no template here, only an attested agent type mapped to it.
  const mapped = { ...view, roles: view.roles.map((r) => (r.name === "reviewer" ? { ...r, agent_types: ["jkb-reviewer"] } : r)) };
  const html = strip(views.table(mapped, loaded([IMPLEMENTER, { ...IMPLEMENTER, name: "a-piece", fragment: true, role: "designer" }])));
  assert.deepEqual(
    [...html.matchAll(/<tr data-role="([a-z_]+)"/g)].map((m) => m[1]),
    ["operator", "coordinator", "designer", "implementer", "reviewer", "systemic_reviewer"],
  );
  for (const role of ["operator", "coordinator", "designer", "systemic_reviewer"]) {
    assert.match(row(html, role), /no agent: done by hand/, `${role} has no agent (a fragment is not one)`);
  }
  assert.doesNotMatch(row(html, "implementer"), /done by hand/);
  // A link to the template: its sentence is for a screen reader, and it opens no hover card (the link look).
  assert.match(row(html, "implementer"), /<button type="button" class="link" aria-description="task-swarm: Builds one piece of work\.">swarm-implementer<\/button>/);
  assert.match(row(html, "reviewer"), /<code>jkb-reviewer<\/code> <span class="muted"><span class="explained" tabindex="0" aria-describedby="[^"]+">\(agent type\)<span id="[^"]+" class="explain-text"/);
  assert.doesNotMatch(row(html, "reviewer"), /done by hand/);
  // A role with no template still shows its op classes, each with its sentence on hover.
  assert.match(row(html, "systemic_reviewer"), /<li><span class="explained" tabindex="0" aria-describedby="[^"]+">read<span id="[^"]+" class="explain-text" hidden="">Read the knowledge base[^<]*<\/span><\/span><\/li>/);
  assert.match(row(html, "designer"), /submit_design/);
  assert.match(row(html, "designer"), /<td>design<\/td>/, "where it acts next");
});

test("a toggle-controlled grant carries the toggle's name, and an unset one is off in this strategy", () => {
  const reviewed = strip(views.table(rolesFixture["design-reviewed"], loaded([])));
  const coordinator = row(reviewed, "coordinator");
  const card = '<span id="[^"]+" class="explain-text" hidden="">[^<]*</span></span>';
  assert.match(coordinator, new RegExp(`approve_design, reject_design<span class="explained" tabindex="0" aria-describedby="[^"]+"><span class="role-toggle" data-on="false">approves_design \\(off in this strategy\\)</span>${card}`));
  assert.match(coordinator, /Under this strategy, another role approves designs, not this one\./);
  assert.match(coordinator, new RegExp(`land<span class="explained" tabindex="0" aria-describedby="[^"]+"><span class="role-toggle" data-on="false">lands \\(off in this strategy\\)</span>${card}`));
  // A role no toggle can name carries no mark.
  assert.doesNotMatch(row(reviewed, "designer"), /role-toggle/);

  const coordinated = row(strip(views.table(rolesFixture.coordinated, loaded([]))), "coordinator");
  assert.match(coordinated, new RegExp(`<li>approve_design<span class="explained" tabindex="0" aria-describedby="[^"]+"><span class="role-toggle" data-on="true">approves_design</span>${card}</li>`));
  assert.match(coordinated, /lands \(off in this strategy\)/);
  const autonomous = row(strip(views.table(rolesFixture.autonomous, loaded([]))), "coordinator");
  assert.match(autonomous, new RegExp(`<li>land<span class="explained" tabindex="0" aria-describedby="[^"]+"><span class="role-toggle" data-on="true">lands</span>${card}</li>`));
  assert.match(autonomous, /approves_design \(off in this strategy\)/);
});

test("a role's panel says each op class in plain words, its toggles and its agents", () => {
  const view = rolesFixture["design-reviewed"];
  const html = strip(views.panel(view, "systemic_reviewer", loaded([IMPLEMENTER])));
  assert.match(html, /aria-label="Role systemic_reviewer"/);
  const role = view.roles.find((r) => r.name === "systemic_reviewer");
  assert.match(html, new RegExp(role.describe.replace(/[.()]/g, "\\$&")));
  for (const op of role.ops) assert.ok(html.includes(`<li><code>${op.name}</code> ${op.describe.replaceAll("'", "&#x27;")}</li>`), op.name);
  assert.match(html, /no toggle can change it/);
  assert.match(html, /no agent: done by hand/);
  const coordinator = strip(views.panel(rolesFixture.coordinated, "coordinator", loaded([])));
  assert.match(coordinator, /<li data-on="true"><code>approves_design<\/code> \(approves designs\): on<\/li>/);
  assert.match(coordinator, /<li data-on="false"><code>lands<\/code> \(lands\): off in this strategy<\/li>/);
});

test("an agent's panel links to its role rather than listing the role's op classes", () => {
  const html = strip(views.agentPanel(IMPLEMENTER));
  assert.match(html, /<button type="button" class="link" aria-description="Opens this role in the Roles view\.">implementer<\/button>/);
  assert.doesNotMatch(html, /In jkb, a implementer may/);
  assert.doesNotMatch(html, />read</, "the role's op classes are not repeated here");
});

test("until the agent templates are known, no role is said to have no agent", () => {
  const view = rolesFixture["design-reviewed"];
  const mapped = { ...view, roles: view.roles.map((r) => (r.name === "reviewer" ? { ...r, agent_types: ["jkb-reviewer"] } : r)) };
  const loading = strip(views.table(mapped, { kind: "loading" }));
  assert.doesNotMatch(loading, /done by hand/);
  assert.match(row(loading, "designer"), /agents unknown: the templates are loading/);
  // A mapped agent type is known either way, and still listed.
  assert.match(row(loading, "reviewer"), /<code>jkb-reviewer<\/code>/);
  assert.match(row(loading, "reviewer"), /agents unknown/);
  const failed = strip(views.table(mapped, { kind: "failed", message: "jkb serve is not reachable" }));
  assert.doesNotMatch(failed, /done by hand/);
  assert.match(row(failed, "systemic_reviewer"), /agents unknown: jkb serve is not reachable/);
  assert.match(strip(views.panel(view, "designer", { kind: "loading" })), /agents unknown/);
});

test("a role that cannot be drawn says why and can be closed", () => {
  const html = strip(views.pending("designer", "Cannot list the roles: unknown variant"));
  assert.match(html, /<section class="machine-panel role-panel" aria-label="Role designer" data-pending="true">/);
  assert.match(html, /Cannot list the roles: unknown variant/);
  assert.match(html, /<button type="button" class="bar-button" aria-label="Close">×<\/button>/);
});

const side = await load(path.join(src, "renderer", "src", "workflows", "side.ts"));

test("a selected role always draws something: its panel, or why it cannot", () => {
  const roles = rolesFixture["design-reviewed"];
  const pick = { kind: "role", name: "designer" };
  assert.deepEqual(side.roleSide(side.AGENT, { kind: "failed", message: "x" }), { kind: "none" });
  assert.deepEqual(side.roleSide({ kind: "state", machine: "workflow", name: "design" }, { kind: "loading" }), { kind: "none" });
  assert.deepEqual(side.roleSide(pick, { kind: "loading" }), { kind: "pending", name: "designer", message: "Loading the roles…" });
  assert.deepEqual(side.roleSide(pick, { kind: "failed", message: "unknown variant" }), {
    kind: "pending",
    name: "designer",
    message: "Cannot list the roles: unknown variant",
  });
  assert.deepEqual(side.roleSide({ kind: "role", name: "ghost" }, { kind: "loaded", value: roles }), {
    kind: "pending",
    name: "ghost",
    message: "design-reviewed has no role ghost.",
  });
  const shown = side.roleSide(pick, { kind: "loaded", value: roles });
  assert.equal(shown.kind, "shown");
  assert.equal(shown.role.name, "designer");
});

test("switching back to Agents gives the side panel back to the agent; nothing else moves", () => {
  const pick = { kind: "role", name: "designer" };
  assert.deepEqual(side.sideForView(pick, "agents"), side.AGENT);
  assert.equal(side.sideForView(pick, "roles"), pick);
  const part = { kind: "edge", machine: "workflow", from: "design", event: "submit_design" };
  assert.equal(side.sideForView(part, "agents"), part);
  assert.equal(side.machinePart(pick), undefined);
  assert.equal(side.machinePart(part), part);
});

const { agentGraph } = await load(path.join(here, "..", "..", "core", "src", "workflows.ts"));
const packagedAgents = JSON.parse(fs.readFileSync(path.join(here, "..", "..", "..", PACKAGED_FILE), "utf8")).agents;

test("the packaged swarm's Agents graph draws the designer and the systemic reviewer its coordinator starts", () => {
  const g = agentGraph(packagedAgents, "task-swarm");
  assert.deepEqual(
    g.nodes.map((n) => n.id).sort(),
    ["swarm-coordinator", "swarm-designer", "swarm-implementer", "swarm-reviewer", "swarm-systemic-reviewer"],
  );
  const at = (id) => g.nodes.find((n) => n.id === id);
  assert.equal(at("swarm-coordinator").layer, 0, "the coordinator is the graph's root");
  assert.ok(
    g.links.some((l) => l.from === "swarm-coordinator" && l.to === "swarm-designer"),
    "the coordinator hands a held-back task to a designer",
  );
  assert.ok(at("swarm-designer").layer > 0);
  assert.ok(
    g.links.some((l) => l.from === "swarm-coordinator" && l.to === "swarm-systemic-reviewer"),
    "the coordinator hands a task whose review repeats an area to a systemic reviewer",
  );
  assert.ok(at("swarm-systemic-reviewer").layer > 0);
  assert.deepEqual(g.dangling, []);
});

test("the strategy picker shows the drawn graph's identity, never a stale listing's version", () => {
  const loaded = (strategy) => ({ kind: "loaded", value: { strategy } });
  // The operator's case: the listing held X@1, the graph answered X@2 — the picker says v2.
  assert.equal(side.pickerValue(loaded("X@2"), "X@1", "design-reviewed"), "X@2");
  assert.equal(side.pickerValue(loaded("design-reviewed"), undefined, "design-reviewed"), "design-reviewed");
  // While it loads: the pick, else the default, else nothing.
  assert.equal(side.pickerValue({ kind: "loading" }, "X@1", "design-reviewed"), "X@1");
  assert.equal(side.pickerValue({ kind: "loading" }, undefined, "design-reviewed"), "design-reviewed");
  assert.equal(side.pickerValue({ kind: "failed", message: "no" }, undefined, undefined), "");
  // A value the listing lacks gets an option of its own; one it holds does not.
  assert.equal(side.pickerUnlisted("X@1", [{ name: "X@2" }]), true);
  assert.equal(side.pickerUnlisted("X@2", [{ name: "X@2" }]), false);
  assert.equal(side.pickerUnlisted("", [{ name: "X@2" }]), false);
  assert.equal(side.pickerUnlisted("X@1", undefined), false, "no listing yet: nothing to add");
});
