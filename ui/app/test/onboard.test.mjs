//! *Onboard* on a repository without a window: the setup is asked for as a run request on the host,
//! the drafting session is registered as the repository's designer before it starts, and its script
//! takes the prompt from `jkb onboard prompt` and records itself before Claude starts — run for real
//! against stand-in `jkb` and `claude` programs.
//
// Bundled with esbuild, as in prompts.test.mjs.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-onboard-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const src = path.join(here, "..", "src");
const { ONBOARD_SCRIPT, onboardSpec, registerRepoDesigner, setupRequest } = await load(path.join(src, "renderer", "src", "code", "onboard.ts"));
const { parseSpec } = await load(path.join(src, "shared", "terminal.ts"));

const ROOTS = { container: "jkb-dev", containerRepos: "/home/vscode/repos", hostRepos: "/Users/me/repos", hostReposReal: "/Users/me/repos", hostHome: "/Users/me" };
const UUID = "0f8fad5b-d9cb-469f-a165-70867728950e";

test("the setup is a run request for `jkb onboard <repo> --apply` on the host, from the repos folder", () => {
  const r = setupRequest("ct", "/Users/me/repos");
  assert.equal(r.op, "exec.request");
  assert.equal(r.target, "host");
  assert.equal(r.dir, "/Users/me/repos");
  assert.equal(r.dir_side, "host");
  assert.deepEqual(r.argv, ["jkb", "onboard", "ct", "--apply"]);
  assert.match(r.reason, /Nothing in the repository is written; only a task file named with --tasks gets an \^id appended to its lines, once/);
});

test("the drafting session starts in the container, in the repository, recorded under its design", () => {
  const spec = onboardSpec("ct", "design:open-work@ct", ROOTS, UUID);
  assert.deepEqual(spec, {
    target: "container",
    cwd: "/home/vscode/repos/ct",
    argv: ["/bin/bash", "-lc", ONBOARD_SCRIPT, "claude", "design:open-work@ct", UUID, "Onboard · ct"],
    title: "Onboard · ct",
    sessionUuid: UUID,
  });
  assert.equal(parseSpec(spec).ok, true, "main accepts it");
});

/** Stand-ins: `jkb` answering `onboard prompt` and logging a record (or refusing), `claude` reporting what it got. */
function stand_ins({ refuse = "" } = {}) {
  const bin = fs.mkdtempSync(path.join(work, "bin-"));
  const log = path.join(bin, "record.log");
  const jkb = [
    `if [ "$1" = "${refuse}" ]; then echo "refused" >&2; exit 1; fi`,
    `if [ "$1" = onboard ]; then printf 'Draft %s with $(echo me)' "$PWD"; exit 0; fi`,
    `printf '%s|' "$PWD" "$@" >> '${log}'`,
  ].join("\n");
  fs.writeFileSync(path.join(bin, "jkb"), `#!/bin/bash\n${jkb}\n`, { mode: 0o755 });
  fs.writeFileSync(path.join(bin, "claude"), `#!/bin/bash\nprintf '%s|' "$PWD" "$@"\n`, { mode: 0o755 });
  const run = (args, cwd) =>
    spawnSync("/bin/bash", ["-c", ONBOARD_SCRIPT, "claude", ...args], {
      cwd,
      encoding: "utf8",
      env: { ...process.env, PATH: `${bin}:${process.env.PATH}` },
    });
  return { run, recorded: () => (fs.existsSync(log) ? fs.readFileSync(log, "utf8") : "") };
}

test("the script takes the prompt from jkb, records the session, then starts Claude with that prompt", () => {
  const { run, recorded } = stand_ins();
  const cwd = fs.mkdtempSync(path.join(work, "repo dir-"));
  const r = run(["design:open-work@ct", UUID, "Onboard · $(x)"], cwd);
  assert.equal(r.status, 0, r.stderr);
  assert.equal(r.stdout, `${cwd}|--session-id|${UUID}|Draft ${cwd} with $(echo me)|`, "the prompt arrives untouched");
  assert.equal(recorded(), `${cwd}|design|prompt|record|design:open-work@ct|--session|${UUID}|--launch|new|--subject||--title|Onboard · $(x)|`);
});

test("a refused prompt or record stops the script before Claude starts", () => {
  for (const refuse of ["onboard", "design"]) {
    const { run } = stand_ins({ refuse });
    const r = run(["design:open-work@ct", UUID, "Onboard · ct"], work);
    assert.notEqual(r.status, 0, refuse);
    assert.equal(r.stdout, "", `${refuse}: Claude did not start`);
  }
});

test("the session is registered as the repository's designer before it starts, and a refusal stops it", async () => {
  const sent = [];
  const yes = async (r) => {
    sent.push(r);
    return { ok: true, value: { result: "applied" } };
  };
  assert.equal(await registerRepoDesigner(yes, UUID, "ct"), undefined);
  assert.deepEqual(sent, [{ op: "session.role", session: UUID, role: "designer", repo: "ct" }]);
  const no = async () => ({ ok: false, error: { code: "forbidden", message: "only the operator registers a session" } });
  const why = await registerRepoDesigner(no, UUID, "ct");
  assert.match(why, /not started/);
  assert.match(why, /only the operator/);
});
