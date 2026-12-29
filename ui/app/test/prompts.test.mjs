//! The Design tab's Prompts pane (D53.6) without a window: every launch records its session before
//! Claude starts, and a recorded session resumes where it runs — the scripts run for real against
//! stand-in `jkb` and `claude` programs.
//
// Bundled with esbuild, as in design.test.mjs.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-prompts-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const src = path.join(here, "..", "src");
const { launchSpec, resumeSpec, LAUNCH_SCRIPT, RESUME_SCRIPT, PLAY_TASK_SCRIPT, FULLSCREEN_CLAUDE } = await load(path.join(src, "renderer", "src", "design", "launch.ts"));
const { parseSpec } = await load(path.join(src, "shared", "terminal.ts"));

const ROOTS = { container: "jkb-dev", containerRepos: "/home/vscode/repos", hostRepos: "/Users/me/repos", hostReposReal: "/Users/me/repos", hostHome: "/Users/me" };
const UUID = "0f8fad5b-d9cb-469f-a165-70867728950e";

const record = (over = {}) => ({
  uid: `prompt:${UUID}`,
  design: "design:d",
  session: UUID,
  cwd: "/home/vscode/repos/jkb/.jkb/work/build",
  launch: "task",
  subject: "task:a",
  title: "Play · Build it",
  created_at: "2026-10-08T10:00:00.000Z",
  ...over,
});

test("a New prompt records the session on the design itself, then starts Claude in the repo", () => {
  const spec = launchSpec(
    { design: "design:d", launch: "new", label: "New", title: "Tighten the intro", prompt: "Read it." },
    "jkb",
    ROOTS,
    UUID,
  );
  assert.deepEqual(spec, {
    target: "container",
    cwd: "/home/vscode/repos/jkb",
    argv: ["/bin/bash", "-lc", LAUNCH_SCRIPT, "claude", "design:d", UUID, "new", "", "New · Tighten the intro", "Read it."],
    title: "New · Tighten the intro",
    sessionUuid: UUID,
  });
  assert.equal(parseSpec(spec).ok, true, "main accepts it");
});

test("a recorded session resumes in its recorded cwd, under its own session id", () => {
  const spec = resumeSpec(record(), ROOTS);
  assert.deepEqual(spec, {
    target: "container",
    // The terminal starts at the repos mount, which always exists; the script moves into the
    // recorded directory, relative to it, so a directory that is gone is said, not a docker error.
    cwd: "/home/vscode/repos",
    argv: ["/bin/bash", "-lc", RESUME_SCRIPT, "claude", UUID, "./jkb/.jkb/work/build"],
    title: "Resume · Play · Build it",
    sessionUuid: UUID,
  });
  assert.equal(parseSpec(spec).ok, true, "main accepts it");
  // A session recorded with a host path: carried back through the mount.
  const moved = resumeSpec(record({ cwd: "/Users/me/repos/jkb" }), ROOTS);
  assert.equal(moved.cwd, "/home/vscode/repos");
  assert.equal(moved.argv.at(-1), "./jkb");
  assert.equal(resumeSpec(record({ cwd: "/home/vscode/repos" }), ROOTS).argv.at(-1), "./");
  const elsewhere = resumeSpec(record({ cwd: "/elsewhere" }), ROOTS);
  assert.equal(elsewhere.cwd, "/", "outside both mounts: from the root...");
  assert.equal(elsewhere.argv.at(-1), "/elsewhere", "...into the directory as recorded");
  const linked = { ...ROOTS, hostReposReal: "/Volumes/dev/repos" };
  assert.equal(resumeSpec(record({ cwd: "/Volumes/dev/repos/jkb" }), linked).argv.at(-1), "./jkb", "a host cwd through the resolved root");
});

/** Stand-ins: `jkb` logging a record call (or refusing one), `claude` reporting what it got. */
function stand_ins({ refuse = false } = {}) {
  const bin = fs.mkdtempSync(path.join(work, "bin-"));
  const log = path.join(bin, "record.log");
  const jkb = refuse
    ? 'echo "jkb serve is not reachable" >&2; exit 1'
    : `printf '%s|' "$PWD" "$@" >> '${log}'`;
  fs.writeFileSync(path.join(bin, "jkb"), `#!/bin/bash\n${jkb}\n`, { mode: 0o755 });
  fs.writeFileSync(path.join(bin, "claude"), `#!/bin/bash\nprintf '%s|' "$PWD" "$@"\n`, { mode: 0o755 });
  const run = (script, args, cwd) =>
    spawnSync("/bin/bash", ["-c", script, "claude", ...args], {
      cwd,
      encoding: "utf8",
      env: { ...process.env, PATH: `${bin}:${process.env.PATH}` },
    });
  return { run, recorded: () => (fs.existsSync(log) ? fs.readFileSync(log, "utf8") : "") };
}

test("a launch records its session from where Claude starts, then Claude gets its arguments untouched", () => {
  const { run, recorded } = stand_ins();
  const cwd = fs.mkdtempSync(path.join(work, "repo dir-"));
  const nasty = "it's $(echo pwned) `x` \"q\" $HOME";
  const r = run(LAUNCH_SCRIPT, ["design:d", UUID, "discuss", "", "Discuss · $(x)", nasty], cwd);
  assert.equal(r.status, 0, r.stderr);
  assert.equal(r.stdout, `${cwd}|--session-id|${UUID}|${nasty}|`);
  assert.equal(
    recorded(),
    `${cwd}|design|prompt|record|design:d|--session|${UUID}|--launch|discuss|--subject||--title|Discuss · $(x)|`,
  );
});

test("a Discuss records the passage it was started on as one argument; other launches pass no --quote", () => {
  const { run, recorded } = stand_ins();
  const cwd = fs.mkdtempSync(path.join(work, "repo dir-"));
  // A list item: it starts with `-`, so it is passed as one `--quote=` word, never as a flag.
  const quote = "- A session * is $(named) by \"its\" work";
  const r = run(LAUNCH_SCRIPT, ["design:d", UUID, "discuss", "", "Discuss · t", "p", quote], cwd);
  assert.equal(r.status, 0, r.stderr);
  assert.equal(r.stdout, `${cwd}|--session-id|${UUID}|p|`, "Claude gets only the prompt");
  assert.equal(recorded(), `${cwd}|design|prompt|record|design:d|--session|${UUID}|--launch|discuss|--subject||--title|Discuss · t|--quote=${quote}|`);
});

test("a Discuss still starts Claude when an older jkb refuses --quote: recorded again without it", () => {
  // An older container `jkb` (or host `jkb serve`) refuses the quote; everything else it records.
  const bin = fs.mkdtempSync(path.join(work, "bin-"));
  const log = path.join(bin, "record.log");
  fs.writeFileSync(
    path.join(bin, "jkb"),
    `#!/bin/bash\nfor a in "$@"; do case $a in --quote*) echo "error: unexpected argument '--quote'" >&2; exit 2 ;; esac; done\nprintf '%s|' "$@" >> '${log}'\n`,
    { mode: 0o755 },
  );
  fs.writeFileSync(path.join(bin, "claude"), `#!/bin/bash\nprintf '%s|' "$@"\n`, { mode: 0o755 });
  const env = { ...process.env, PATH: `${bin}:${process.env.PATH}` };
  const run = (args) => spawnSync("/bin/bash", ["-c", LAUNCH_SCRIPT, "claude", ...args], { cwd: work, encoding: "utf8", env });
  const r = run(["design:d", UUID, "discuss", "", "Discuss · t", "p", "A passage"]);
  assert.equal(r.status, 0, r.stderr);
  assert.equal(r.stdout, `--session-id|${UUID}|p|`, "Claude starts");
  assert.equal(
    fs.readFileSync(log, "utf8"),
    `design|prompt|record|design:d|--session|${UUID}|--launch|discuss|--subject||--title|Discuss · t|`,
    "recorded once more, without the quote",
  );
  assert.match(r.stderr, /without it/);
});

test("a failure the unquoted record also hits still stops a Discuss before Claude starts", () => {
  const { run } = stand_ins({ refuse: true });
  const r = run(LAUNCH_SCRIPT, ["design:d", UUID, "discuss", "", "Discuss · t", "p", "A passage"], work);
  assert.notEqual(r.status, 0);
  assert.equal(r.stdout, "", "claude never ran");
  assert.match(r.stderr, /not reachable/);
});

test("every Claude the app starts or resumes draws with the fullscreen renderer, and only Claude gets it", () => {
  // The measurement behind it: any resize corrupts the classic renderer's transcript
  // (`claude-reflow.measure.mjs`), and the operator decided every launch sets CLAUDE_CODE_NO_FLICKER=1.
  const bin = fs.mkdtempSync(path.join(work, "bin-"));
  const seen = path.join(bin, "jkb.env");
  fs.writeFileSync(path.join(bin, "jkb"), `#!/bin/bash\nprintf '%s' "\${CLAUDE_CODE_NO_FLICKER-unset}" > '${seen}'\n`, { mode: 0o755 });
  fs.writeFileSync(path.join(bin, "claude"), `#!/bin/bash\nprintf '%s' "\${CLAUDE_CODE_NO_FLICKER-unset}"\n`, { mode: 0o755 });
  const env = { ...process.env, PATH: `${bin}:${process.env.PATH}` };
  delete env.CLAUDE_CODE_NO_FLICKER;
  const run = (script, args, cwd) => spawnSync("/bin/bash", ["-c", script, "claude", ...args], { cwd, encoding: "utf8", env });
  // *Discuss*, *Play* on a plan, *New prompt* and a thread's reply: the one launch script.
  const launched = run(LAUNCH_SCRIPT, ["design:d", UUID, "discuss", "", "Discuss · t", "p"], work);
  assert.equal(launched.status, 0, launched.stderr);
  assert.equal(launched.stdout, "1", "Claude starts with the fullscreen renderer");
  assert.equal(fs.readFileSync(seen, "utf8"), "unset", "the record before it does not get it");
  // *Resume*, from the Sessions tab, the Prompts pane and re-attach: the one resume script.
  const repos = fs.mkdtempSync(path.join(work, "repos-"));
  fs.mkdirSync(path.join(repos, "jkb"));
  const resumed = run(RESUME_SCRIPT, [UUID, "./jkb"], repos);
  assert.equal(resumed.status, 0, resumed.stderr);
  assert.equal(resumed.stdout, "1");
  // A task's *Play* runs the launch's own record-then-Claude after `jkb task work` (run with stand-ins
  // in plan.test.mjs, where `jq` is needed): the same line.
  assert.equal(FULLSCREEN_CLAUDE, "export CLAUDE_CODE_NO_FLICKER=1");
  for (const script of [LAUNCH_SCRIPT, PLAY_TASK_SCRIPT, RESUME_SCRIPT]) {
    assert.match(script, /export CLAUDE_CODE_NO_FLICKER=1; exec claude /, "set right before Claude, in every script that starts it");
    assert.equal(script.match(/exec claude /g).length, 1, "and each starts Claude in one place");
  }
});

test("a refused record stops the launch before Claude starts", () => {
  const { run } = stand_ins({ refuse: true });
  const r = run(LAUNCH_SCRIPT, ["design:d", UUID, "new", "", "New · t", "p"], work);
  assert.notEqual(r.status, 0);
  assert.equal(r.stdout, "", "claude never ran");
  assert.match(r.stderr, /not reachable/);
});

test("a resume runs `claude --resume` in the recorded directory and nothing else", () => {
  const { run, recorded } = stand_ins();
  const repos = fs.mkdtempSync(path.join(work, "repos-"));
  fs.mkdirSync(path.join(repos, "jkb", ".jkb", "work", "build"), { recursive: true });
  const r = run(RESUME_SCRIPT, [UUID, "./jkb/.jkb/work/build"], repos);
  assert.equal(r.status, 0, r.stderr);
  assert.equal(r.stdout, `${repos}/jkb/.jkb/work/build|--resume=${UUID}|`);
  assert.equal(recorded(), "", "a resume records nothing: the session already is one");
  // Outside the mount: an absolute directory, from `/`.
  const abs = run(RESUME_SCRIPT, [UUID, path.join(repos, "jkb")], "/");
  assert.equal(abs.status, 0, abs.stderr);
  assert.equal(abs.stdout, `${repos}/jkb|--resume=${UUID}|`);
  // The id is one `--resume=` argument whatever it says: one that looks like a flag is not one.
  const flag = run(RESUME_SCRIPT, ["--dangerously-skip-permissions", "./jkb"], repos);
  assert.equal(flag.stdout, `${repos}/jkb|--resume=--dangerously-skip-permissions|`);
});

test("a session whose directory is gone (a landed task's worktree) is said to be unresumable, and Claude never starts", () => {
  const { run } = stand_ins();
  const repos = fs.mkdtempSync(path.join(work, "repos-"));
  fs.mkdirSync(path.join(repos, "jkb"));
  const r = run(RESUME_SCRIPT, [UUID, "./jkb/.jkb/work/build"], repos);
  assert.notEqual(r.status, 0);
  assert.equal(r.stdout, "", "claude never ran");
  assert.equal(
    r.stderr,
    `jkb: ${repos}/jkb/.jkb/work/build no longer exists (a task removes its worktree when it lands), so this session cannot be resumed.\n`,
  );
  const abs = run(RESUME_SCRIPT, [UUID, "/no/such/dir"], "/");
  assert.notEqual(abs.status, 0);
  assert.equal(abs.stdout, "");
  assert.match(abs.stderr, /^jkb: \/no\/such\/dir no longer exists/);
});

test("a Discuss or New prompt registers its session as the design's designer before it starts, and a refusal stops it", async () => {
  const { registerDesigner } = await load(path.join(src, "renderer", "src", "design", "launch.ts"));
  const sent = [];
  const yes = async (r) => {
    sent.push(r);
    return { ok: true, value: { result: "applied" } };
  };
  assert.equal(await registerDesigner(yes, UUID, "design:d"), undefined);
  assert.deepEqual(sent, [{ op: "session.role", session: UUID, role: "designer", design: "design:d" }]);
  const no = async () => ({ ok: false, error: { code: "unreachable", message: "jkb serve is not running" } });
  const why = await registerDesigner(no, UUID, "design:d");
  assert.match(why, /not started/);
  assert.match(why, /jkb serve is not running/);
});
