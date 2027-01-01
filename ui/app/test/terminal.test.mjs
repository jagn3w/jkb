//! The integrated terminal (D53.10) without a window: the spec contract, the command each spec
//! runs, main's PTY host against real PTYs (and a stand-in `docker`), and the renderer's state and
//! event routing.
//
// The modules are bundled with esbuild, as in shell.test.mjs. `node-pty` is the real one: it is a
// Node-API module, so the build that loads in Electron loads here too.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

import { repoFile } from "../../test-support/repo-file.mjs";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-terminal-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

async function load(entry) {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const src = path.join(here, "..", "src");
const shared = await load(path.join(src, "shared", "terminal.ts"));
const main = await load(path.join(src, "main", "terminals.ts"));
const state = await load(path.join(src, "renderer", "src", "terminal", "state.ts"));
const { TerminalRun } = await load(path.join(src, "renderer", "src", "terminal", "run.ts"));
const { TerminalEventRouter, HELD_LIMIT_CHARS } = await load(path.join(src, "renderer", "src", "terminal", "router.ts"));
const theme = await load(path.join(src, "renderer", "src", "terminal", "theme.ts"));
const geometry = await load(path.join(src, "renderer", "src", "terminal", "geometry.ts"));
const pty = require("node-pty");

const ROOTS = { container: "jkb-dev", containerRepos: "/home/vscode/repos", hostRepos: "/Users/me/repos", hostReposReal: "/Users/me/repos", hostHome: "/Users/me" };
const spec = (over = {}) => ({ target: "container", cwd: "/home/vscode/repos", argv: [], title: "shell", ...over });

// ---- the spec ------------------------------------------------------------------------------

test("a well-formed spec parses, and comes back as a fresh object", () => {
  const input = spec({ argv: ["claude", "--session-id", "x"], sessionUuid: "0f8fad5b-d9cb-469f-a165-70867728950e" });
  const r = shared.parseSpec(input);
  assert.equal(r.ok, true);
  assert.deepEqual(r.value, input);
  assert.notEqual(r.value.argv, input.argv, "argv is copied, so a later change to the caller's array runs nothing");
});

test("a malformed spec is refused with the reason", () => {
  const refused = (value, why) => {
    const r = shared.parseSpec(value);
    assert.equal(r.ok, false, `${JSON.stringify(value)} should be refused`);
    assert.match(r.error, why);
  };
  refused(null, /object/);
  refused([], /object/);
  refused(spec({ target: "vm" }), /target/);
  refused(spec({ cwd: "repos" }), /absolute/);
  refused(spec({ cwd: "/a\0b" }), /absolute/);
  refused(spec({ argv: "bash" }), /array/);
  refused(spec({ argv: ["bash", 1] }), /string/);
  refused(spec({ argv: ["bash", "a\0b"] }), /NUL/);
  refused(spec({ argv: [""] }), /program/);
  refused(spec({ argv: ["-a", "x", "rm"] }), /not an option/);
  refused(spec({ argv: Array(300).fill("x") }), /at most/);
  refused(spec({ argv: ["x".repeat(70 * 1024)] }), /too long/);
  refused(spec({ title: " " }), /title/);
  refused(spec({ title: "t".repeat(201) }), /title/);
  refused(spec({ sessionUuid: "not-a-uuid" }), /UUID/);
  refused({ ...spec(), env: { LD_PRELOAD: "/x" } }, /unknown spec field\(s\): env/);
});

test("sizes are bounded integers", () => {
  assert.equal(shared.isValidSize(80, 24), true);
  assert.equal(shared.isValidSize(80.5, 24), false);
  assert.equal(shared.isValidSize("80", 24), false);
  assert.equal(shared.isValidSize(1, 24), false);
  assert.equal(shared.isValidSize(80, 0), false);
  assert.equal(shared.isValidSize(5000, 24), false);
});

test("a host path maps into the container through either spelling of a symlinked repos root", () => {
  // ~/repos is a link to /Volumes/dev/repos; git answers the resolved spelling.
  const roots = { ...ROOTS, hostRepos: "/Users/me/repos", hostReposReal: "/Volumes/dev/repos" };
  assert.equal(shared.containerPathOf("/Volumes/dev/repos/jkb/crates", roots), "/home/vscode/repos/jkb/crates", "the resolved spelling");
  assert.equal(shared.containerPathOf("/Users/me/repos/jkb", roots), "/home/vscode/repos/jkb", "the literal one");
  assert.equal(shared.containerPathOf("/Volumes/dev/repos", roots), "/home/vscode/repos", "the root itself");
  assert.equal(shared.containerPathOf("/Volumes/dev/repos-old", roots), undefined, "a sibling is not inside");
  assert.equal(shared.containerPathOf("/Volumes/dev/other", roots), undefined);
  assert.equal(shared.hostPathOf("/Volumes/dev/repos/jkb", roots), "/Users/me/repos/jkb", "re-spelled under hostRepos");
  assert.equal(shared.hostPathOf("/home/vscode/repos/jkb", roots), "/Users/me/repos/jkb", "from the container");
  assert.equal(shared.hostPathOf("/tmp", roots), undefined);
  assert.equal(shared.defaultCwd("container", roots), "/home/vscode/repos");
  assert.equal(shared.DEFAULT_TARGET, "container");
});

test("main resolves the repos root's link once, and keeps the spelling", () => {
  const home = path.join(work, "home-link");
  const real = path.join(work, "real-repos");
  fs.mkdirSync(home, { recursive: true });
  fs.mkdirSync(real, { recursive: true });
  fs.symlinkSync(real, path.join(home, "repos"));
  const roots = main.machineRoots(home, { JKB_CONTAINER_NAME: " jkb-alt " }, home);
  assert.equal(roots.hostRepos, path.join(home, "repos"));
  assert.equal(roots.hostReposReal, fs.realpathSync(real));
  // run.sh's own ${JKB_CONTAINER_NAME:-jkb-dev}, untrimmed (`containerName`, review s8 round 2): a
  // trimmed name sent terminals to another container than the tab's buttons address.
  assert.equal(roots.container, " jkb-alt ");
  assert.equal(shared.containerPathOf(path.join(fs.realpathSync(real), "jkb"), roots), "/home/vscode/repos/jkb");
  const bare = main.machineRoots(path.join(work, "no-such-home"), {}, path.join(work, "no-such-home"));
  assert.equal(bare.hostReposReal, bare.hostRepos, "a root that does not exist yet is only its spelling");
  assert.equal(bare.container, "jkb-dev");
});

test("the repos roots are under the account's home, not a $HOME the app was started with", () => {
  const roots = main.machineRoots("/somewhere/else", {});
  assert.equal(roots.hostRepos, path.join(os.userInfo().homedir, "repos"), "as run.sh mounts it");
  assert.equal(roots.hostHome, "/somewhere/else");
  assert.equal(main.accountHome(), os.userInfo().homedir);
});

test("a paste is chunked without splitting a surrogate pair", () => {
  const emoji = "\u{1F600}"; // two UTF-16 units
  const text = "a".repeat(9) + emoji + "b".repeat(5); // the pair straddles index 9/10
  const chunks = shared.chunkWrite(text, 10);
  assert.equal(chunks.join(""), text, "nothing lost or added");
  for (const c of chunks) {
    assert.ok(c.length <= 10);
    assert.ok(c.isWellFormed(), `${JSON.stringify(c)} holds a lone surrogate`);
  }
  assert.deepEqual(shared.chunkWrite("", 10), []);
  assert.deepEqual(shared.chunkWrite("abc", 10), ["abc"]);
  assert.deepEqual(shared.chunkWrite(emoji, 1).join(""), emoji, "a limit below a pair still makes progress");
  const big = "x".repeat(shared.MAX_WRITE_CHARS - 1) + emoji + "y";
  assert.ok(shared.chunkWrite(big).every((c) => c.isWellFormed() && c.length <= shared.MAX_WRITE_CHARS));
});

// ---- the command each spec runs ------------------------------------------------------------

function environment(over = {}) {
  return {
    roots: ROOTS,
    docker: () => "/usr/local/bin/docker",
    dockerSearched: () => ["/k", "/usr/bin"],
    hostShell: "/bin/zsh",
    env: {},
    isDirectory: () => true,
    run: main.runToEnd(process.env),
    containerRunDir: path.join(work, "run"),
    processAlive: (pid) => {
      try {
        process.kill(pid, 0);
        return true;
      } catch {
        return false;
      }
    },
    ...over,
  };
}

const TAG = "t-0123";

test("a container terminal is docker exec -it -w <cwd> <container> <wrapper> <argv>, with its end", () => {
  const r = main.commandFor(spec({ cwd: "/home/vscode/repos/jkb", argv: ["claude", "--resume", "u"] }), environment({ containerRunDir: "/tmp/jkb-terminals" }), TAG);
  assert.deepEqual(r, {
    ok: true,
    value: {
      file: "/usr/local/bin/docker",
      args: [
        "exec", "-i", "-t", "-e", "TERM=xterm-256color", "-e", "COLORTERM=truecolor", "-w", "/home/vscode/repos/jkb", "jkb-dev",
        "/bin/sh", "-c", main.WRAPPER_SCRIPT, "jkb-terminal", "/tmp/jkb-terminals/t-0123.pid", "claude", "--resume", "u",
      ],
      cwd: "/Users/me",
      end: {
        file: "/usr/local/bin/docker",
        args: ["exec", "jkb-dev", "/bin/sh", "-c", main.END_SCRIPT, "jkb-terminal-end", "/tmp/jkb-terminals/t-0123.pid"],
      },
      foreground: {
        file: "/usr/local/bin/docker",
        args: ["exec", "jkb-dev", "/bin/sh", "-c", main.FOREGROUND_SCRIPT, "jkb-terminal-foreground", "/tmp/jkb-terminals/t-0123.pid"],
      },
    },
  });
  const shell = main.commandFor(spec(), environment(), TAG);
  assert.deepEqual(shell.value.args.slice(-2), ["/bin/bash", "-l"], "no argv runs the image's shell, by absolute path");
  assert.equal(main.commandFor(spec(), environment(), "../x").ok, false, "a tag is never a path");
});

test("a container terminal without docker, or with a flag for a container name, is refused", () => {
  const none = main.commandFor(spec(), environment({ docker: () => undefined }), TAG);
  assert.equal(none.ok, false);
  assert.match(none.error, /docker not found \(looked in \/k, \/usr\/bin, as run\.sh does\)/);
  const flag = main.commandFor(spec(), environment({ roots: { ...ROOTS, container: "--privileged" } }), TAG);
  assert.equal(flag.ok, false);
  assert.match(flag.error, /not a container name/);
});

test("a host terminal is the login shell, or an absolute program, and needs the directory", () => {
  assert.deepEqual(main.commandFor(spec({ target: "host", cwd: "/w", argv: ["/kit/run.sh", "--status"] }), environment(), TAG), {
    ok: true,
    value: { file: "/kit/run.sh", args: ["--status"], cwd: "/w" },
  });
  const bare = main.commandFor(spec({ target: "host", cwd: "/w", argv: ["claude"] }), environment(), TAG);
  assert.equal(bare.ok, false, "nothing is looked up on the app's PATH");
  assert.match(bare.error, /absolute path/);
  assert.deepEqual(main.commandFor(spec({ target: "host", cwd: "/w" }), environment(), TAG).value, { file: "/bin/zsh", args: ["-l"], cwd: "/w" });
  const missing = main.commandFor(spec({ target: "host", cwd: "/gone" }), environment({ isDirectory: () => false }), TAG);
  assert.equal(missing.ok, false);
  assert.match(missing.error, /no such directory on the host: \/gone/);
});

test("a terminal's environment drops Electron's variables and sets TERM", () => {
  const env = main.terminalEnv({ PATH: "/bin", ELECTRON_RUN_AS_NODE: "1", ELECTRON_RENDERER_URL: "x", TERM: "dumb", GONE: undefined });
  assert.deepEqual(env, { PATH: main.hostPath("/bin"), TERM: "xterm-256color", COLORTERM: "truecolor" });
});

// A Dock-launched app inherits launchd's PATH, so the host jkb it started could not find gh in
// /opt/homebrew/bin (operator report, 2026-12-30). hostEnv appends run.sh's fixed directories.
test("a Dock-launched app's PATH is completed to run.sh's", () => {
  assert.equal(main.hostPath("/usr/bin:/bin:/usr/sbin:/sbin"), main.RUN_SH_PATH.join(":"));
});

test("a shell-launched app's PATH keeps its order and gains only what it lacks, at the end", () => {
  assert.equal(
    main.hostPath("/opt/homebrew/bin:/Users/me/.cargo/bin:/usr/bin:/bin"),
    "/opt/homebrew/bin:/Users/me/.cargo/bin:/usr/bin:/bin:/usr/sbin:/sbin:/usr/local/bin",
  );
});

test("an unset or empty PATH is run.sh's, and empty segments and repeats are dropped", () => {
  for (const inherited of [undefined, "", "::"]) assert.equal(main.hostPath(inherited), main.RUN_SH_PATH.join(":"), String(inherited));
  assert.equal(main.hostPath("/a::/a"), ["/a", ...main.RUN_SH_PATH].join(":"));
});

test("docker is looked for by absolute path only", () => {
  for (const p of main.dockerSearchPath("relative/dir\n/abs/dir\n")) assert.ok(p.startsWith("/"), p);
  const machine = main.machineEnvironment(ROOTS, { SHELL: "relative-shell" }, undefined);
  assert.ok(machine.hostShell.startsWith("/"), "a relative $SHELL is not taken");
});

// A host terminal never runs a shell that cannot run interactively (measured 2026-12-23: the land
// gate's account has /usr/sbin/nologin and no $SHELL). Each skip is pinned on its own: every other
// candidate below is runnable and listed, so only the rule under test can pass it over.
test("a host shell that cannot run interactively is skipped for the next", () => {
  const dir = fs.mkdtempSync(path.join(work, "shells-"));
  const exe = (name, mode = 0o755) => {
    const p = path.join(dir, name);
    fs.writeFileSync(p, "#!/bin/sh\n", { mode });
    fs.chmodSync(p, mode);
    return p;
  };
  const good = exe("goodsh");
  const nologin = exe("nologin");
  const falseSh = exe("false");
  const notExecutable = exe("plainsh", 0o644);
  const unlisted = exe("unlistedsh");
  const missing = path.join(dir, "gonesh");
  const directory = path.join(dir, "dirsh");
  fs.mkdirSync(directory);
  const shells = path.join(dir, "shells");
  fs.writeFileSync(shells, `# a comment\n${[good, nologin, falseSh, notExecutable, missing, directory].join("\n")}\n`);

  assert.equal(main.pickHostShell([good], shells), good, "a runnable, listed shell is taken");
  assert.equal(main.pickHostShell([nologin, good], shells), good, "nologin is skipped");
  assert.equal(main.pickHostShell([falseSh, good], shells), good, "false is skipped");
  assert.equal(main.pickHostShell([missing, good], shells), good, "a missing shell is skipped");
  assert.equal(main.pickHostShell([notExecutable, good], shells), good, "a non-executable shell is skipped");
  assert.equal(main.pickHostShell([directory, good], shells), good, "a directory is skipped");
  assert.equal(main.pickHostShell([unlisted, good], shells), good, "a shell absent from the shells file is skipped");
  assert.equal(main.pickHostShell(["goodsh", undefined, good], shells), good, "a relative or absent candidate is skipped");
  assert.equal(main.pickHostShell([nologin, falseSh, missing], shells), "/bin/sh", "none qualifies: /bin/sh");
  // With no shells file, only that check is dropped: the others still hold.
  const absent = path.join(dir, "no-such-shells");
  assert.equal(main.pickHostShell([unlisted], absent), unlisted, "no shells file: an unlisted shell is fine");
  assert.equal(main.pickHostShell([nologin, missing, notExecutable, good], absent), good, "no shells file: the rest still skip");

  // The machine's own pick, as the land gate's account has it: no $SHELL, a login shell of nologin.
  const machine = main.machineEnvironment(ROOTS, {}, nologin, undefined, shells);
  assert.notEqual(machine.hostShell, nologin);
  assert.equal(main.machineEnvironment(ROOTS, { SHELL: good }, nologin, undefined, shells).hostShell, good);
  assert.equal(main.machineEnvironment(ROOTS, {}, good, undefined, shells).hostShell, good, "the login shell when $SHELL is unset");
});

test("the login shell's stand-in is honoured only in an unpackaged app", () => {
  const env = { [main.LOGIN_SHELL_VAR]: "/usr/sbin/nologin" };
  assert.equal(main.loginShellFor(false, env), "/usr/sbin/nologin");
  assert.equal(main.loginShellFor(true, env), os.userInfo().shell ?? undefined);
  assert.equal(main.loginShellFor(false, { [main.LOGIN_SHELL_VAR]: " " }), os.userInfo().shell ?? undefined);
});

test("a container terminal finds docker by run.sh's own rule: path-keep, then run.sh's PATH, in its order", () => {
  // The rule's two halves are read out of run.sh, so the app and the kit cannot drift apart.
  const runSh = fs.readFileSync(repoFile(".container/run.sh"), "utf8");
  const jkbPath = /jkb_path=([^;]+);/.exec(runSh);
  assert.ok(jkbPath, "run.sh builds jkb_path");
  assert.deepEqual(main.RUN_SH_PATH, jkbPath[1].split(":"));
  const keepf = /jkb_keepf="\$jkb_home\/([^"]+)"/.exec(runSh);
  assert.ok(keepf, "run.sh names path-keep under the account's home");
  assert.equal(main.PATH_KEEP_IN_HOME, keepf[1]);
  assert.deepEqual(main.dockerSearchPath("/Users/me/.docker/bin\nnot/absolute\n\n"), ["/Users/me/.docker/bin", ...main.RUN_SH_PATH]);
  assert.deepEqual(main.dockerSearchPath(undefined), [...main.RUN_SH_PATH]);

  // On the machine: a docker named only by path-keep is the one a terminal runs.
  const home = fs.mkdtempSync(path.join(work, "home-"));
  const bin = path.join(home, ".docker", "bin");
  fs.mkdirSync(bin, { recursive: true });
  fs.writeFileSync(path.join(bin, "docker"), "#!/bin/sh\n", { mode: 0o755 });
  fs.mkdirSync(path.dirname(path.join(home, main.PATH_KEEP_IN_HOME)), { recursive: true });
  fs.writeFileSync(path.join(home, main.PATH_KEEP_IN_HOME), `${bin}\n`);
  // Read from the ACCOUNT's home, where run.sh reads it, whatever $HOME (hostHome) the app started with.
  const machine = main.machineEnvironment({ ...ROOTS, hostHome: "/elsewhere" }, {}, undefined, home);
  assert.equal(machine.docker(), path.join(bin, "docker"));
  assert.deepEqual(machine.dockerSearched(), [bin, ...main.RUN_SH_PATH]);
});

// ---- main's PTY host, with real PTYs --------------------------------------------------------

function host(over = {}) {
  const events = [];
  const waiters = [];
  const emit = (owner, event) => {
    events.push({ owner, ...event });
    for (const w of [...waiters]) w();
  };
  const h = new main.TerminalHost(
    pty.spawn,
    environment({ isDirectory: (p) => fs.existsSync(p), env: process.env, ...over }),
    emit,
  );
  // A host program runs only when main issued its spec; these tests issue the ones they run.
  const open = h.open.bind(h);
  h.open = (owner, s, cols, rows) => {
    if (s?.target === "host" && s.argv?.length > 0) h.issueHost(owner, s);
    return open(owner, s, cols, rows);
  };
  const until = (pred, what) =>
    new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`timed out waiting for ${what}; saw ${JSON.stringify(events)}`)), 10_000);
      const check = () => {
        if (pred(events)) {
          clearTimeout(timer);
          waiters.splice(waiters.indexOf(check), 1);
          resolve(events);
        }
      };
      waiters.push(check);
      check();
    });
  return { h, events, until };
}

const output = (events, id) => events.filter((e) => e.id === id && e.kind === "data").map((e) => e.data).join("");

test("a host terminal runs, its output reaches its owner, and its exit code is reported", async () => {
  const { h, events, until } = host();
  const r = h.open(7, spec({ target: "host", cwd: work, argv: ["/bin/sh", "-c", "printf 'hi from %s' \"$(pwd)\"; exit 3"] }), 80, 24);
  assert.equal(r.ok, true, r.error);
  const id = r.value.id;
  await until((ev) => ev.some((e) => e.id === id && e.kind === "exit"), "the exit");
  assert.match(output(events, id), new RegExp(`hi from ${fs.realpathSync(work)}`));
  const exit = events.find((e) => e.kind === "exit");
  assert.equal(exit.exitCode, 3);
  assert.ok(events.every((e) => e.owner === 7), "only the owner hears it");
  assert.ok(events.indexOf(exit) === events.length - 1, "the exit comes after all the output");
  assert.deepEqual(h.list(7), [], "an exited terminal is gone");
});

test("only the owner can type into, resize or close a terminal", async () => {
  const { h, events, until } = host();
  const r = h.open(1, spec({ target: "host", cwd: work, argv: ["/bin/cat"] }), 80, 24);
  const id = r.value.id;
  assert.equal(h.write(2, id, "intruder\n"), false);
  assert.equal(h.resize(2, id, 100, 30), false);
  assert.equal((await h.close(2, id)).ok, false);
  assert.equal(h.ack(2, id, 10), false);
  assert.equal(h.write(1, id, 42), false, "data must be a string");
  assert.equal(h.write(1, id, "x".repeat(shared.MAX_WRITE_CHARS + 1)), false, "and bounded");
  assert.equal(h.resize(1, id, 0, 0), false, "and a size must be one");
  assert.equal(h.write(1, String(id), "x"), false, "an id is a number");
  assert.equal(h.write(1, id, "echoed\n"), true);
  assert.equal(h.resize(1, id, 100, 30), true);
  await until((ev) => output(ev, id).includes("echoed"), "the echo");
  assert.ok(!output(events, id).includes("intruder"));
  const ended = await h.close(1, id);
  assert.deepEqual(ended, { ok: true, value: { target: "host", confirmed: true, detail: "the program ended" } });
  await until((ev) => ev.some((e) => e.id === id && e.kind === "exit"), "the exit after close");
});

test("closing a window ends its terminals and no one else's", async () => {
  const { h, events, until } = host();
  const started = (owner) => {
    const id = h.open(owner, spec({ target: "host", cwd: work, argv: ["/bin/sh", "-c", "echo PID $$; exec /bin/cat"] }), 80, 24).value.id;
    return id;
  };
  const a = started(1);
  const b = started(2);
  const pidOf = async (id) => {
    await until((ev) => /PID \d+/.test(output(ev, id)), `${id}'s pid`);
    return Number(output(events, id).match(/PID (\d+)/)[1]);
  };
  const [pa, pb] = [await pidOf(a), await pidOf(b)];
  h.closeAll(1);
  assert.deepEqual(h.list(1), []);
  assert.deepEqual(h.list(2).map((t) => t.id), [b]);
  assert.equal(h.write(1, a, "x"), false, "a closed window's terminal takes nothing");
  await poll(() => !alive(pa), "a to end");
  assert.ok(alive(pb), "b runs on");
  h.closeAll();
  assert.deepEqual(h.list(2), []);
  await poll(() => !alive(pb), "b to end");
});

test("after its window closes or reloads, a terminal is ended but sends that window nothing more", async () => {
  const { h, events, until } = host();
  const script = "trap 'echo BYE; exit 0' HUP; echo UP $$; while :; do sleep 0.05; done";
  const id = h.open(5, spec({ target: "host", cwd: work, argv: ["/bin/sh", "-c", script] }), 80, 24).value.id;
  await until((ev) => /UP \d+/.test(output(ev, id)), "the program");
  const pid = Number(output(events, id).match(/UP (\d+)/)[1]);
  const seen = events.length;
  h.closeAll(5);
  // It ends (its hangup handler prints and exits), and its last words and exit go nowhere.
  await poll(() => !alive(pid), "the program to end");
  await new Promise((r) => setTimeout(r, 200));
  assert.deepEqual(events.slice(seen), [], "no output or exit after the window let it go");
});

test("a bad spec, size or missing directory starts nothing", () => {
  let spawned = 0;
  const h = new main.TerminalHost(() => spawned++, environment({ isDirectory: () => false }), () => {});
  assert.match(h.open(1, { target: "host" }, 80, 24).error, /cwd/);
  assert.match(h.open(1, spec(), 0, 24).error, /size/);
  assert.match(h.open(1, spec({ target: "host" }), 80, 24).error, /no such directory/);
  assert.equal(spawned, 0);
});

test("a spawn that throws is reported, not raised", () => {
  const h = new main.TerminalHost(
    () => {
      throw new Error("forkpty failed");
    },
    environment(),
    () => {},
  );
  const r = h.open(1, spec(), 80, 24);
  assert.equal(r.ok, false);
  assert.match(r.error, /could not start \/usr\/local\/bin\/docker: forkpty failed/);
});

/**
 * A stand-in `docker` that runs the command on this machine, the way the real one runs it in the
 * container: `exec` with `-t` runs it in a NEW SESSION (`setsid`), so ending the client is not
 * ending it — the premise of the in-container end, which is unmeasured against real Docker
 * (D53.10). Every invocation is logged, one argument per line.
 */
function fakeDocker(name, { endFails = false } = {}) {
  const docker = path.join(work, name);
  const log = path.join(work, `${name}.log`);
  fs.writeFileSync(
    docker,
    `#!/bin/sh
for a in "$@"; do printf '<%s>\\n' "$a"; done >>'${log}'
echo "--" >>'${log}'
[ "$1" = exec ] || exit 2; shift
tty=no
while :; do
  case "$1" in
    -t) tty=yes; shift ;;
    -i) shift ;;
    -e|-w) shift 2 ;;
    *) break ;;
  esac
done
shift # the container
${endFails ? '[ "$tty" = no ] && { echo "Error response from daemon: container is not running" >&2; exit 1; }' : ""}
if [ "$tty" = yes ]; then exec setsid -w "$@"; else exec "$@"; fi
`,
    { mode: 0o755 },
  );
  return { docker, log: () => (fs.existsSync(log) ? fs.readFileSync(log, "utf8") : "") };
}

/** Whether `pid` runs: exists and is not a zombie waiting to be reaped (a reparented one may wait). */
const alive = (pid) => {
  try {
    process.kill(pid, 0);
  } catch {
    return false;
  }
  try {
    const stat = fs.readFileSync(`/proc/${pid}/stat`, "utf8");
    return !stat.slice(stat.lastIndexOf(")") + 2).startsWith("Z");
  } catch {
    return true;
  }
};

/** Wait for `pred` by polling: for what no terminal event announces (a process ending elsewhere). */
async function poll(pred, what, ms = 10_000) {
  const deadline = Date.now() + ms;
  while (!pred()) {
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 20));
  }
}

const hasSetsid = fs.existsSync("/usr/bin/setsid") || fs.existsSync("/bin/setsid");

test("a container terminal runs docker exec with the spec's cwd, container, the wrapper and argv", { skip: !hasSetsid && "no setsid" }, async () => {
  const { docker, log } = fakeDocker("docker-args");
  const runDir = path.join(work, "run-args");
  const { h, events, until } = host({ docker: () => docker, roots: { ...ROOTS, hostHome: work }, containerRunDir: runDir });
  const id = h.open(3, spec({ cwd: "/home/vscode/repos/jkb", argv: ["/bin/echo", "two words"] }), 80, 24).value.id;
  await until((ev) => ev.some((e) => e.id === id && e.kind === "exit"), "the exit");
  assert.match(output(events, id), /two words/, "the program ran under the wrapper");
  const args = log().split("--")[0].match(/<[^>]*>/g);
  const lines = log().split("--\n")[0].trimEnd().split("\n");
  const record = path.join(runDir, fs.readdirSync(runDir)[0]);
  assert.deepEqual(lines, [
    "<exec>", "<-i>", "<-t>", "<-e>", "<TERM=xterm-256color>", "<-e>", "<COLORTERM=truecolor>",
    "<-w>", "</home/vscode/repos/jkb>", "<jkb-dev>", "</bin/sh>", "<-c>", `<${main.WRAPPER_SCRIPT}>`, "<jkb-terminal>", `<${record}>`,
    "</bin/echo>", "<two words>",
  ]);
});

test("closing a container terminal ends its program inside the container, and says so only when it did", { skip: !hasSetsid && "no setsid" }, async () => {
  const { docker, log } = fakeDocker("docker-end");
  const runDir = path.join(work, "run-end");
  const { h, events, until } = host({ docker: () => docker, roots: { ...ROOTS, hostHome: work }, containerRunDir: runDir });
  // An interactive shell (which ignores TERM) with a job of its own, as `bash -l` with a build running.
  const id = h.open(4, spec({ argv: ["/bin/bash", "--norc", "--noprofile", "-i"] }), 80, 24).value.id;
  h.write(4, id, "sleep 300 & echo CHILD=$!\n");
  await until((ev) => /CHILD=\d+/.test(output(ev, id)), "the job's pid");
  const child = Number(output(events, id).match(/CHILD=(\d+)/)[1]);
  const record = path.join(runDir, fs.readdirSync(runDir)[0]);
  const leader = Number(fs.readFileSync(record, "utf8"));
  assert.ok(alive(leader) && alive(child));
  const ended = await h.close(4, id);
  assert.deepEqual(ended, { ok: true, value: { target: "container", confirmed: true, detail: "the program in the container ended" } });
  assert.ok(!alive(leader), "the shell is gone");
  assert.match(log(), /<jkb-terminal-end>/, "ended by a second docker exec");
  await poll(() => !alive(child), "the job to go with its shell");
  assert.ok(!fs.existsSync(record), "its record is removed");
});

test("a container program whose end is not acknowledged is reported as possibly still running", { skip: !hasSetsid && "no setsid" }, async () => {
  const { docker } = fakeDocker("docker-noend", { endFails: true });
  const runDir = path.join(work, "run-noend");
  const { h, events, until } = host({ docker: () => docker, roots: { ...ROOTS, hostHome: work }, containerRunDir: runDir });
  const id = h.open(5, spec({ argv: ["/bin/sh", "-c", "echo UP; exec sleep 300"] }), 80, 24).value.id;
  await until((ev) => output(ev, id).includes("UP"), "the program");
  const leader = Number(fs.readFileSync(path.join(runDir, fs.readdirSync(runDir)[0]), "utf8"));
  const ended = await h.close(5, id);
  assert.equal(ended.ok, true);
  assert.equal(ended.value.confirmed, false);
  assert.match(ended.value.detail, /could not confirm the program in the container ended \(exit 1: Error response from daemon: container is not running\); it may still be running/);
  // Ending the client alone did not end it: the case the explicit end exists for.
  assert.ok(alive(leader), "the program outlived its docker client");
  process.kill(-leader, "SIGKILL");
});

test("closing a window sends every container program its end", { skip: !hasSetsid && "no setsid" }, async () => {
  const { docker, log } = fakeDocker("docker-closeall");
  const runDir = path.join(work, "run-closeall");
  const { h, events, until } = host({ docker: () => docker, roots: { ...ROOTS, hostHome: work }, containerRunDir: runDir });
  const uuid = "0f8fad5b-d9cb-469f-a165-70867728950e";
  const id = h.open(6, spec({ argv: ["/bin/sh", "-c", "echo UP; exec sleep 300"], sessionUuid: uuid }), 80, 24).value.id;
  await until((ev) => output(ev, id).includes("UP"), "the program");
  const leader = Number(fs.readFileSync(path.join(runDir, fs.readdirSync(runDir)[0]), "utf8"));
  const pidns = fs.readlinkSync(`/proc/${leader}/ns/pid`);
  const ended = await h.closeAll(6);
  await poll(() => !alive(leader), "the program to end");
  assert.match(log(), /<jkb-terminal-end>/);
  // What the end proved: the process it ended, by the pid the wrapper recorded and its pid namespace —
  // what the session registry's hold names, so the exit path records exactly that hold.
  assert.equal(ended.length, 1);
  assert.equal(ended[0].spec.sessionUuid, uuid);
  assert.equal(ended[0].end.confirmed, true);
  assert.deepEqual(ended[0].proof, { pid: String(leader), pidns });
});

test("an end proves its process only by END_SCRIPT's line, and an unconfirmed end proves nothing", () => {
  assert.deepEqual(main.parseEndProof("jkb-end 4242 pid:[4026531836]\n"), { pid: "4242", pidns: "pid:[4026531836]" });
  assert.deepEqual(main.parseEndProof("noise\njkb-end 7 pid:[1]\n"), { pid: "7", pidns: "pid:[1]" });
  assert.equal(main.parseEndProof("process 7 is still running"), undefined);
  assert.equal(main.parseEndProof("jkb-end x y"), undefined, "a pid is digits");
});

// ---- what runs in a shell (a shell's × asks only when a program runs) -------------------------

test("FOREGROUND_SCRIPT names the program in a shell's foreground, and nothing while the shell sits at its prompt", async () => {
  // Measured against a real interactive bash in a real PTY, which is what the wrapper records inside
  // the container: the script reads the recorded pid's terminal's foreground group from /proc.
  const record = path.join(work, "fg.pid");
  const p = pty.spawn("/bin/bash", ["--norc", "--noprofile", "-i"], { name: "xterm-256color", cols: 80, rows: 24, cwd: work, env: { ...process.env, PS1: "$ " } });
  let seen = "";
  p.onData((d) => (seen += d));
  try {
    fs.writeFileSync(record, `${p.pid}\n`);
    const ask = () => main.runToEnd(process.env)("/bin/sh", ["-c", main.FOREGROUND_SCRIPT, "jkb-terminal-foreground", record], 5000);
    await poll(() => seen.includes("$ "), "the prompt");
    assert.deepEqual(await ask(), { code: 0, output: "" }, "idle at its prompt: nothing");
    p.write("sleep 30\r");
    // Wait for sleep itself, not for the first answer: between bash's fork and the child's exec the
    // job already leads the foreground, under bash's name (seen in a gate under load, 2026-12-20).
    let answer;
    const deadline = Date.now() + 10_000;
    while (Date.now() < deadline) {
      answer = await ask();
      if (answer.output === "sleep") break;
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.deepEqual(answer, { code: 0, output: "sleep" }, "a job in the foreground: its name");
    fs.writeFileSync(path.join(work, "fg-bad.pid"), "nope\n");
    const bad = await main.runToEnd(process.env)("/bin/sh", ["-c", main.FOREGROUND_SCRIPT, "x", path.join(work, "fg-bad.pid")], 5000);
    assert.equal(bad.code, 3, "a record that is not a pid is an error, never an answer");
  } finally {
    p.kill("SIGKILL");
  }
});

test("a host shell's foreground is its own while idle and a program's while one runs", async () => {
  const { h, events, until } = host({ hostShell: "/bin/bash", env: { ...process.env, PS1: "READY> " } });
  const id = h.open(8, spec({ target: "host", cwd: work, argv: [] }), 80, 24).value.id;
  await until((ev) => output(ev, id).length > 0, "the shell");
  // A login bash may print before its prompt; the foreground is the shell's own either way.
  let fg = await h.foreground(8, id);
  const deadline = Date.now() + 5_000;
  while (fg.ok && fg.value !== null && Date.now() < deadline) {
    await new Promise((r) => setTimeout(r, 50));
    fg = await h.foreground(8, id);
  }
  assert.deepEqual(fg, { ok: true, value: null }, "idle: the shell itself");
  h.write(8, id, "sleep 30\n");
  let running = await h.foreground(8, id);
  const until2 = Date.now() + 10_000;
  while (running.ok && running.value === null && Date.now() < until2) {
    await new Promise((r) => setTimeout(r, 50));
    running = await h.foreground(8, id);
  }
  assert.deepEqual(running, { ok: true, value: "sleep" });
  assert.deepEqual(await h.foreground(9, id), { ok: false, error: "no such terminal" }, "only its window may ask");
  h.closeAll(8);
});

test("a process's name is its last path part, without a login shell's dash", () => {
  assert.equal(main.processName("/bin/zsh"), "zsh");
  assert.equal(main.processName("-zsh"), "zsh");
  assert.equal(main.processName("make"), "make");
  assert.equal(main.processName(""), undefined);
  assert.equal(main.processName(undefined), undefined);
});

test("the Claude sessions a window runs are the terminals that name a session, never a shell", () => {
  const h = new main.TerminalHost(
    () => ({ pid: 1, onData: () => ({ dispose() {} }), onExit: () => ({ dispose() {} }), write() {}, resize() {}, kill() {}, pause() {}, resume() {} }),
    environment(),
    () => {},
  );
  const uuid = "0f8fad5b-d9cb-469f-a165-70867728950e";
  h.open(1, spec({ argv: ["claude", "--session-id", uuid], title: "Fix argv root", sessionUuid: uuid }), 80, 24);
  h.open(1, spec({ title: "shell" }), 80, 24);
  h.open(2, spec({ argv: ["claude"], title: "Other window", sessionUuid: "1f8fad5b-d9cb-469f-a165-70867728950e" }), 80, 24);
  assert.deepEqual(h.sessions(1).map((s) => s.title), ["Fix argv root"]);
  assert.deepEqual(h.sessions().map((s) => s.title).sort(), ["Fix argv root", "Other window"]);
});

test("the host runs the login shell or a spec main issued, never a renderer's argv", () => {
  const spawned = [];
  const h = new main.TerminalHost(
    (file, args) => {
      spawned.push([file, ...args]);
      return { pid: 1, onData: () => ({ dispose() {} }), onExit: () => ({ dispose() {} }), write() {}, resize() {}, kill() {}, pause() {}, resume() {} };
    },
    environment(),
    () => {},
  );
  const kit = spec({ target: "host", cwd: "/kit", argv: ["/kit/run.sh", "--status"], title: "container: status" });
  assert.match(h.open(1, kit, 80, 24).error, /login shell or what the app itself built/, "not issued: refused");
  h.issueHost(1, kit);
  assert.equal(h.open(1, kit, 80, 24).ok, true, "issued by main: runs");
  assert.equal(h.open(2, kit, 80, 24).ok, false, "only in the window it was issued to");
  assert.equal(h.open(1, { ...kit, argv: ["/kit/run.sh", "--remove"] }, 80, 24).ok, false, "only that argv");
  assert.equal(h.open(1, { ...kit, cwd: "/elsewhere" }, 80, 24).ok, false, "only that cwd");
  assert.equal(h.open(1, spec({ target: "host", cwd: "/w" }), 80, 24).ok, true, "the login shell runs nothing by itself");
  assert.equal(h.open(1, spec({ argv: ["claude"] }), 80, 24).ok, true, "programs run in the container");
  h.closeAll(1);
  assert.equal(h.open(1, kit, 80, 24).ok, false, "a reload forgets what was issued");
  assert.deepEqual(spawned.map((a) => a[0]), ["/kit/run.sh", "/bin/zsh", "/usr/local/bin/docker"]);
});

// ---- flow control ----------------------------------------------------------------------------

function fakePty() {
  const p = { pid: 1, paused: 0, resumed: 0, data: undefined };
  return Object.assign(p, {
    onData: (l) => ((p.data = l), { dispose() {} }),
    onExit: (l) => ((p.exit = l), { dispose() {} }),
    write() {},
    resize() {},
    kill() {},
    pause: () => p.paused++,
    resume: () => p.resumed++,
  });
}

test("the last output at an exit never pauses the PTY again", () => {
  const p = fakePty();
  const h = new main.TerminalHost(() => p, environment(), () => {});
  const id = h.open(1, spec(), 80, 24).value.id;
  p.data("x".repeat(shared.FLOW.high + 1)); // gathered, not yet sent (below FLUSH_BYTES)
  p.exit({ exitCode: 0 });
  assert.equal(p.paused, 0, "no pause, and no exit check left polling for a process that is gone");
  assert.equal(h.isPaused(id), false);
});

test("main stops reading a PTY past the high watermark and resumes below the low one", () => {
  const p = fakePty();
  const sent = [];
  const h = new main.TerminalHost(() => p, environment(), (_o, e) => sent.push(e));
  const id = h.open(1, spec(), 80, 24).value.id;
  p.data("x".repeat(main.FLUSH_BYTES)); // sent at once
  assert.equal(p.paused, 1, "more than FLOW.high unacknowledged pauses it");
  assert.equal(h.isPaused(id), true);
  p.data("x".repeat(main.FLUSH_BYTES));
  assert.equal(p.paused, 1, "paused once");
  assert.equal(h.ack(1, id, 0), false, "an ack is a positive count");
  assert.equal(h.ack(1, id, 1.5), false);
  assert.equal(h.ack(1, id, "5"), false);
  assert.equal(h.ack(1, id, 2 * main.FLUSH_BYTES - shared.FLOW.low), true);
  assert.equal(p.resumed, 0, "at the low watermark it stays paused");
  assert.equal(h.ack(1, id, 1), true);
  assert.equal(p.resumed, 1, "below it, it is read again");
  assert.equal(h.isPaused(id), false);
  assert.ok(shared.FLOW.ackBatch < shared.FLOW.low, "what is drawn but not yet acknowledged cannot hold it paused");
});

test("a program that exits while paused still delivers all its output, and a late ack is harmless", async () => {
  const { h, events, until } = host();
  // Just past the watermark, so whatever is unread when main pauses fits the kernel's buffer.
  const burst = shared.FLOW.high + 1_000;
  const tail = 2_000;
  // A burst past the high watermark (main pauses), then, once paused, a tail that fits the kernel's
  // buffer, and an exit with that tail unread.
  const script = `head -c ${burst} /dev/zero | tr '\\0' x; sleep 0.5; head -c ${tail} /dev/zero | tr '\\0' y`;
  const id = h.open(1, spec({ target: "host", cwd: work, argv: ["/bin/sh", "-c", script] }), 80, 24).value.id;
  // The renderer never acknowledges (a minimized window).
  await poll(() => h.isPaused(id), "the pause");
  await until((ev) => ev.some((e) => e.id === id && e.kind === "exit"), "the exit");
  const text = output(events, id);
  assert.equal(text.replace(/[^x]/g, "").length, burst);
  assert.equal(text.replace(/[^y]/g, "").length, tail, "the tail was read before node-pty's destroy timer");
  assert.equal(h.ack(1, id, text.length), false, "an ack after the exit is for nothing, and is refused");
  assert.equal(h.isPaused(id), false);
});

test("ending a paused terminal reads it through, so a program that writes as it hangs up can exit", async () => {
  const { h, events, until } = host();
  // Past the watermark first (main pauses, nobody acknowledges: the renderer asked for the end),
  // then a hangup handler that writes 300 KB before it exits cleanly, as `make` says "*** Hangup".
  const script = `trap 'head -c 300000 /dev/zero | tr "\\0" z; exit 0' HUP; head -c ${shared.FLOW.high + 50_000} /dev/zero | tr '\\0' x; while :; do sleep 0.05; done`;
  const id = h.open(1, spec({ target: "host", cwd: work, argv: ["/bin/sh", "-c", script] }), 80, 24).value.id;
  await poll(() => h.isPaused(id), "the pause");
  const ended = await h.close(1, id);
  assert.deepEqual(ended, { ok: true, value: { target: "host", confirmed: true, detail: "the program ended" } });
  await until((ev) => ev.some((e) => e.id === id && e.kind === "exit"), "the exit");
  const exit = events.find((e) => e.id === id && e.kind === "exit");
  assert.equal(exit.exitCode, 0, "its own clean exit, not TERM or KILL");
  assert.equal(exit.signal, undefined);
  // Read through rather than held at the watermark. Not to the last byte: node-pty can drop the tail
  // of a fast program's output at its exit (the "gathered" flake in D53.10).
  assert.ok(output(events, id).replace(/[^z]/g, "").length > 250_000, "the handler's output was read");
});

test("a host program that ignores the hangup is sent TERM, then KILL, and its end confirmed", async () => {
  const { h, events, until } = host();
  const id = h.open(1, spec({ target: "host", cwd: work, argv: ["/bin/sh", "-c", "trap '' HUP TERM; echo UP; while :; do sleep 0.05; done"] }), 80, 24).value.id;
  await until((ev) => output(ev, id).includes("UP"), "the program");
  const ended = await h.close(1, id);
  assert.deepEqual(ended, { ok: true, value: { target: "host", confirmed: true, detail: "the program ended (killed)" } });
});

test("a fast producer is held near the high watermark until its output is acknowledged", async () => {
  const { h, events, until } = host();
  const id = h.open(1, spec({ target: "host", cwd: work, argv: ["/usr/bin/yes", "0123456789"] }), 80, 24).value.id;
  const sentChars = () => events.filter((e) => e.id === id && e.kind === "data").reduce((n, e) => n + e.data.length, 0);
  await poll(() => h.isPaused(id), "the pause");
  await new Promise((r) => setTimeout(r, 300));
  const held = sentChars();
  // Bounded: the watermark, one flush, and what the PTY had already read.
  assert.ok(held < shared.FLOW.high + main.FLUSH_BYTES + 128 * 1024, `${held} chars sent while unacknowledged`);
  await new Promise((r) => setTimeout(r, 300));
  assert.equal(sentChars(), held, "nothing more while paused");
  h.ack(1, id, held);
  await until(() => sentChars() > held, "more output once it is drawn");
  await h.close(1, id);
});

const FAST_2000 = "i=0; while [ $i -lt 2000 ]; do echo line$i; i=$((i+1)); done";

test("output is gathered into few messages", async () => {
  const { h, events, until } = host();
  const id = h.open(1, spec({ target: "host", cwd: work, argv: ["/bin/sh", "-c", FAST_2000] }), 80, 24).value.id;
  await until((ev) => ev.some((e) => e.id === id && e.kind === "exit"), "the exit");
  const text = output(events, id);
  assert.match(text, /line1999/);
  const messages = events.filter((e) => e.kind === "data").length;
  // Measured: 2-3 messages gathered, 469 when every PTY read is sent as it comes.
  assert.ok(messages < 50, `2000 lines arrived in ${messages} messages`);
});

test("a fast program's whole output arrives at its exit", async () => {
  // Evidence, not the pin: serially the early end hit about 1 run in 60 (the test below pins it).
  for (let run = 0; run < 10; run++) {
    const { h, events, until } = host();
    const id = h.open(1, spec({ target: "host", cwd: work, argv: ["/bin/sh", "-c", FAST_2000] }), 80, 24).value.id;
    await until((ev) => ev.some((e) => e.id === id && e.kind === "exit"), "the exit");
    assert.match(output(events, id), /line1999/, `run ${run}: the last line arrived`);
  }
});

test("a PTY's stream ending early is read through to the end first", async () => {
  // libuv's early end, staged: a real Readable decoding UTF-8 feeds onData, its `_fd` still holds a
  // tail (here a file, where node-pty's is the PTY master), and the stream is ended with it unread.
  const { Readable } = await import("node:stream");
  const tailFile = path.join(work, "early-end-tail");
  fs.writeFileSync(tailFile, "TAIL é€");
  const fd = fs.openSync(tailFile, "r");
  try {
    const socket = new Readable({ read() {} });
    socket.setEncoding("utf8");
    let exit;
    const p = {
      pid: 1,
      _fd: fd,
      _socket: socket,
      onData: (l) => (socket.on("data", l), { dispose() {} }),
      onExit: (l) => ((exit = l), { dispose() {} }),
      write() {},
      resize() {},
      kill() {},
      pause() {},
      resume() {},
    };
    const sent = [];
    const h = new main.TerminalHost(() => p, environment(), (_o, e) => sent.push(e));
    const id = h.open(1, spec(), 80, 24).value.id;
    socket.push("HEAD ");
    socket.push(null);
    await new Promise((resolve) => socket.on("end", resolve));
    exit({ exitCode: 0 });
    const text = sent.filter((e) => e.id === id && e.kind === "data").map((e) => e.data).join("");
    assert.equal(text, "HEAD TAIL é€", "the tail the stream ended on was read, whole characters");
    assert.deepEqual(sent.at(-1), { id, kind: "exit", exitCode: 0 }, "and sent before the exit");
  } finally {
    fs.closeSync(fd);
  }
});

test("node-pty still exposes what the end-of-stream read relies on", async () => {
  const p = pty.spawn("/bin/true", [], { cols: 80, rows: 24, cwd: work, env: process.env });
  try {
    assert.equal(typeof p._fd, "number", "UnixTerminal._fd, the master readToTheEnd reads");
    assert.equal(typeof p._socket?.push, "function", "UnixTerminal._socket.push, the end it wraps");
  } finally {
    await new Promise((resolve) => p.onExit(resolve));
  }
});

test("a container terminal enters the container run.sh names: its own ${JKB_CONTAINER_NAME:-jkb-dev}", () => {
  assert.equal(main.containerName({}), "jkb-dev");
  assert.equal(main.containerName({ JKB_CONTAINER_NAME: "" }), "jkb-dev", "empty is unset, as ${:-} reads it");
  assert.equal(main.containerName({ JKB_CONTAINER_NAME: "jkb-alt" }), "jkb-alt");
  assert.equal(main.containerName({ JKB_CONTAINER_NAME: "jkb-alt " }), "jkb-alt ", "never trimmed: run.sh does not trim it");
});

// ---- the renderer's state -------------------------------------------------------------------

const S = state;

test("opening a terminal puts it in front of its placement", () => {
  let s = S.reduce(S.INITIAL_STATE, { type: "open", key: 1, spec: spec(), placement: "shells" });
  s = S.reduce(s, { type: "open", key: 2, spec: spec({ title: "two" }), placement: "shells" });
  assert.equal(s.shell, 2);
  assert.deepEqual(s.entries.map((e) => e.status.kind), ["starting", "starting"]);
  s = S.reduce(s, { type: "status", key: 1, status: { kind: "exited", exitCode: 1 } });
  assert.equal(S.statusLabel(s.entries[0].status), "exit 1");
  assert.equal(S.statusLabel({ kind: "running" }), "");
  s = S.reduce(s, { type: "restart", key: 1, spec: spec() });
  const before = s;
  assert.equal(S.reduce(s, { type: "restart", key: 99, spec: spec() }), before, "a restart of a terminal that is gone changes nothing");
});

test("closing the front shell brings its neighbour forward", () => {
  let s = S.INITIAL_STATE;
  for (const key of [1, 2, 3]) s = S.reduce(s, { type: "open", key, spec: spec(), placement: "shells" });
  s = S.reduce(s, { type: "select", key: 2 });
  s = S.reduce(s, { type: "close", key: 2 });
  assert.equal(s.shell, 3, "the one after");
  s = S.reduce(s, { type: "close", key: 3 });
  assert.equal(s.shell, 1, "else the one before");
  s = S.reduce(s, { type: "close", key: 1 });
  assert.equal(s.shell, undefined);
});

test("a session opens in the pane and a shell in the Shells tab, each selected in its own, and neither moves", () => {
  let s = S.reduce(S.INITIAL_STATE, { type: "open", key: 1, spec: spec(), placement: "pane" });
  assert.equal(s.pane, 1, "selected in the pane");
  assert.deepEqual(S.shellEntries(s), []);
  assert.deepEqual(S.paneEntries(s).map((e) => e.key), [1]);
  assert.equal(S.visibleIn(s, "pane"), 1);
  assert.equal(S.visibleIn(s, "shells"), undefined);
  s = S.reduce(s, { type: "open", key: 2, spec: spec(), placement: "pane" });
  assert.equal(s.pane, 2, "the newest is selected");
  assert.deepEqual(S.paneEntries(s).map((e) => e.key), [1, 2], "the first is kept, hidden");
  s = S.reduce(s, { type: "select", key: 1 });
  assert.equal(s.pane, 1);
  assert.equal(s.shell, undefined, "a pane terminal is not a shell tab");
  // A shell beside them: the pane keeps its selection.
  s = S.reduce(s, { type: "open", key: 3, spec: spec(), placement: "shells" });
  assert.equal(s.pane, 1);
  assert.equal(s.shell, 3);
  assert.equal(S.visibleIn(s, "shells"), 3);
  assert.ok(s.entries.every((e) => e.placement === (e.key === 3 ? "shells" : "pane")), "nothing changed placement");
  // Closing the selected pane terminal selects its neighbour, and leaves the shells alone.
  s = S.reduce(s, { type: "select", key: 2 });
  s = S.reduce(s, { type: "close", key: 2 });
  assert.equal(s.pane, 1, "else the one before");
  assert.equal(s.shell, 3);
  s = S.reduce(s, { type: "close", key: 1 });
  assert.equal(s.pane, undefined);
  assert.equal(s.shell, 3, "the last pane terminal closing leaves the shell in front");
});

test("every session the app launches opens in the pane; the Shells tab gets only login shells", () => {
  // The tabs are not rendered here, so their calls are read: each names its placement (the
  // parameter has no default), and only *Shell here* opens a shell outside the provider's own "+".
  const renderer = path.join(src, "renderer", "src");
  const files = fs.readdirSync(renderer, { recursive: true }).filter((f) => /\.tsx?$/.test(f) && !f.startsWith(`terminal${path.sep}`));
  const opens = [];
  for (const f of files) {
    const text = fs.readFileSync(path.join(renderer, f), "utf8");
    assert.doesNotMatch(text, /"popover"/, `${f}: there is no popover placement`);
    assert.doesNotMatch(text, /"drawer"/, `${f}: there is no drawer placement`);
    for (const m of text.matchAll(/\.open\(([^;]*?), "(shells|pane)"/g)) opens.push({ file: f.split(path.sep).join("/"), args: m[1], placement: m[2] });
  }
  const shells = opens.filter((o) => o.placement === "shells");
  assert.deepEqual(shells.map((o) => o.file), ["tabs/SessionsTab.tsx"], "*Shell here*");
  assert.equal(shells[0].args.includes('argv: [], title: "shell"'), true, "*Shell here* is a login shell");
  const provider = fs.readFileSync(path.join(renderer, "terminal", "TerminalProvider.tsx"), "utf8");
  assert.match(provider, /open\(\{ target, cwd: defaultCwd\(target, roots\), argv: \[\], title: "shell" \}, "shells"\)/, "the Shells tab's + and New terminal");
  const pane = opens.filter((o) => o.placement === "pane").map((o) => o.file).sort();
  for (const launcher of [
    "design/usePlans.ts", // *Play*, a plan's or a task's
    "tabs/DesignTab.tsx", // *Discuss*
    "design/PromptsPane.tsx", // *New prompt* and *Resume*
    "design/useThreads.ts", // a thread's reply
    "workflows/AgentPanel.tsx", // *Contribute*
    "sessions/TerminalArea.tsx", // *Resume*, from the Sessions tab's Ended and Live elsewhere states
    "tabs/ContainerTab.tsx", // re-attach
  ]) {
    assert.ok(pane.includes(launcher), `${launcher} opens its session in the pane`);
  }
  // Re-attach relaunches the recorded sessions after a rebuild, which nobody clicked: it moves no focus.
  assert.equal(opens.filter((o) => o.file === "tabs/ContainerTab.tsx" && o.placement === "pane").length, 2);
  const container = fs.readFileSync(path.join(renderer, "tabs", "ContainerTab.tsx"), "utf8");
  assert.equal(container.match(/t\.open\(step\.spec, "pane", \{ focus: false \}\)/g).length, 2);
});

test("opening a terminal the person asked for brings its tab forward, and that is a jump recorded for Back", () => {
  // The provider calls `onShow` with the placement on every asked-for open and select; the app maps
  // it to the tab and jumps there, so *Shell here* from a session's menu leaves a place for *Back*.
  const renderer = path.join(src, "renderer", "src");
  const provider = fs.readFileSync(path.join(renderer, "terminal", "TerminalProvider.tsx"), "utf8");
  assert.equal(provider.match(/if \(asked\) show\.current\?\.\((entry\.)?placement\)/g)?.length, 2, "open and select both show the tab");
  const app = fs.readFileSync(path.join(renderer, "App.tsx"), "utf8");
  assert.match(app, /jump\(placement === "pane" \? "sessions" : "shells"\)/);
  assert.match(app, /<TerminalProvider onShow=\{showTerminal\}>/);
  assert.doesNotMatch(app, /TerminalDrawer/, "no drawer below the tabs");
});

test("focus moves only when the person selects a terminal, and again on each selection", () => {
  let s = S.reduce(S.INITIAL_STATE, { type: "open", key: 1, spec: spec(), placement: "pane" });
  assert.equal(s.focus.key, 1, "Play (an open the person asked for) selects and focuses");
  const first = s.focus;
  s = S.reduce(s, { type: "open", key: 2, spec: spec(), placement: "pane", focus: false });
  assert.equal(s.pane, 2, "a re-attach is selected in the pane");
  assert.equal(s.focus, first, "but takes no focus");
  s = S.reduce(s, { type: "status", key: 1, status: { kind: "running" } });
  s = S.reduce(s, { type: "restart", key: 1, spec: spec() });
  assert.equal(s.focus, first, "a status change or a relaunch never moves it");
  s = S.reduce(s, { type: "select", key: 1 });
  assert.equal(s.focus.key, 1);
  assert.ok(s.focus.seq > first.seq, "selecting the focused terminal again focuses it again");
  s = S.reduce(s, { type: "select", key: 99 });
  assert.equal(s.focus.key, 1, "a terminal that is gone is not selected");
  s = S.reduce(s, { type: "close", key: 1 });
  assert.equal(s.focus, undefined, "a closed terminal's focus is forgotten");
});

test("a shell's × closes at once while the shell is idle, and asks first, naming it, while a program runs", () => {
  const running = { status: { kind: "running" } };
  assert.deepEqual(S.closePlan(running, null), { kind: "close" }, "idle at its prompt: no question");
  assert.deepEqual(S.closePlan(running, "make"), { kind: "ask", program: "make" });
  assert.deepEqual(S.closePlan(running, undefined), { kind: "ask", program: undefined }, "could not tell: ask, since closing ends whatever runs");
  assert.deepEqual(S.closePlan({ status: { kind: "exited", exitCode: 0 } }, "make"), { kind: "close" }, "its program has ended: nothing to end");
  assert.deepEqual(S.closePlan({ status: { kind: "starting" } }, undefined), { kind: "close" }, "nothing runs in it yet");
  assert.equal(S.closeShellWords("shell", "make"), "Close shell? make is running in it, and closing ends it.");
  assert.match(S.closeShellWords("shell", undefined), /may be running/);
  // The tab asks main only for a running shell, and closes through the plan.
  const tab = fs.readFileSync(path.join(src, "renderer", "src", "tabs", "ShellsTab.tsx"), "utf8");
  assert.match(tab, /const plan = closePlan\(entry, foreground\);/);
  assert.match(tab, /if \(plan\.kind === "close"\) void close\(key\);/);
});

test("a session's terminal has no × while its program may run", () => {
  // The × moved from the pane's bar into the session header with the rest of the bar (TerminalFacts).
  const chrome = fs.readFileSync(path.join(src, "renderer", "src", "terminal", "TerminalChrome.tsx"), "utf8");
  const facts = chrome.slice(chrome.indexOf("export function TerminalFacts"));
  const closes = [...facts.matchAll(/className="terminal-close"/g)];
  assert.equal(closes.length, 1);
  assert.match(facts, /\{!mayBeLive\(entry\.status\) && \(\s*<button[^]*?className="terminal-close"/, "the one × is behind an ended program");
});

test("the Sessions pane has no bar: the session header carries its status, badge, Restart and ×", () => {
  // Operator report 2026-12-12 (a screenshot): the session's name was on three of four rows -- its
  // chip, its header, and the pane's bar ("Resume · <name>").
  const pane = fs.readFileSync(path.join(src, "renderer", "src", "terminal", "TerminalPane.tsx"), "utf8");
  assert.ok(!pane.includes("<header"), "the pane draws no bar");
  assert.ok(!pane.includes("spec.title"), "and never names the session");
  const css = fs.readFileSync(path.join(src, "renderer", "src", "styles", "terminal.css"), "utf8");
  assert.match(pane, /className="terminal-pane session-terminal"/);
  const grid = /\.session-terminal \{([^}]*)\}/.exec(css);
  assert.match(grid[1], /grid-template-rows: minmax\(0, 1fr\);/, "the body is the whole pane: one fixed row less, never a varying one");
  const shared = /\.terminal-pane \{([^}]*)\}/.exec(css);
  assert.match(shared[1], /grid-template-rows: var\(--terminal-bar-height\) minmax\(0, 1fr\);/, "the Shells tab, which shares the class, keeps its bar's row");
  const tab = fs.readFileSync(path.join(src, "renderer", "src", "tabs", "SessionsTab.tsx"), "utf8");
  const session = tab.slice(tab.indexOf("export function SessionHeader"), tab.indexOf("export function TerminalHeader"));
  assert.match(session, /\{terminal !== undefined && <TerminalFacts entry=\{terminal\} \/>\}/, "a session's header shows its terminal's facts");
  const terminal = tab.slice(tab.indexOf("export function TerminalHeader"), tab.indexOf("function launchedRow"));
  assert.match(terminal, /<TerminalFacts entry=\{entry\} \/>/, "and so does a Contribute terminal's");
  assert.match(tab, /e\.key === terminals\.state\.pane && e\.spec\.sessionUuid === row\.session/, "only the terminal on screen, and only when it is this session's");
});

test("opening a session that is still running shows it; one whose program ended runs the new spec in its tab", () => {
  const uuid = "0f8fad5b-d9cb-469f-a165-70867728950e";
  const launch = spec({ argv: ["claude", "--session-id", uuid], title: "Play", sessionUuid: uuid });
  const resume = spec({ argv: ["/bin/bash", "-lc", "resume", "claude", uuid], title: "Resume", sessionUuid: uuid });
  let s = S.reduce(S.INITIAL_STATE, { type: "open", key: 1, spec: launch, placement: "shells" });
  assert.equal(S.planOpen(s, resume).kind, "show", "starting");
  s = S.reduce(s, { type: "status", key: 1, status: { kind: "running" } });
  assert.equal(S.planOpen(s, resume).kind, "show", "running");
  s = S.reduce(s, { type: "status", key: 1, status: { kind: "exited", exitCode: 0 } });
  const plan = S.planOpen(s, resume);
  assert.equal(plan.kind, "relaunch", "an exited launch does not swallow the resume");
  assert.equal(plan.entry.key, 1);
  // What the provider does with a relaunch: the tab takes the resume spec, and that is what restarts.
  s = S.reduce(s, { type: "restart", key: plan.entry.key, spec: resume });
  assert.deepEqual(s.entries[0].spec.argv, resume.argv, "the resume argv runs");
  assert.equal(s.entries.length, 1);
  s = S.reduce(s, { type: "status", key: 1, status: { kind: "failed", error: "x" } });
  assert.equal(S.planOpen(s, launch).kind, "relaunch", "a failed start too");
  assert.equal(S.planOpen(s, spec()).kind, "new", "no uuid is always new");
});

test("a restart keeps the tab and takes the new spec; a session uuid finds its terminal", () => {
  const uuid = "0f8fad5b-d9cb-469f-a165-70867728950e";
  let s = S.reduce(S.INITIAL_STATE, { type: "open", key: 1, spec: spec({ sessionUuid: uuid }), placement: "shells" });
  s = S.reduce(s, { type: "status", key: 1, status: { kind: "running" } });
  s = S.reduce(s, { type: "restart", key: 1, spec: spec({ target: "host", cwd: "/Users/me", sessionUuid: uuid }) });
  assert.equal(s.entries[0].spec.target, "host");
  assert.equal(s.entries[0].status.kind, "starting");
  assert.equal(S.findSession(s, uuid)?.key, 1);
  assert.equal(S.findSession(s, undefined), undefined);
  assert.equal(S.findSession(s, "0f8fad5b-d9cb-469f-a165-000000000000"), undefined);
});


// ---- event routing --------------------------------------------------------------------------

function router() {
  let emit;
  const unsub = { called: false };
  const r = new TerminalEventRouter((listener) => {
    emit = listener;
    return () => (unsub.called = true);
  });
  return { r, emit: (e) => emit(e), unsub };
}

test("output that arrives before its terminal is claimed is held, then delivered in order", () => {
  const { r, emit } = router();
  emit({ id: 5, kind: "data", data: "a" });
  emit({ id: 5, kind: "data", data: "b" });
  const got = [];
  r.claim(5, (e) => got.push(e.kind === "data" ? e.data : "exit"));
  emit({ id: 5, kind: "data", data: "c" });
  emit({ id: 5, kind: "exit", exitCode: 0 });
  emit({ id: 5, kind: "data", data: "after exit" });
  assert.deepEqual(got, ["a", "b", "c", "exit"]);
});

test("a closed terminal's late output and exit are dropped, not held", () => {
  const { r, emit } = router();
  const got = [];
  r.claim(1, (e) => got.push(e));
  r.retire(1);
  emit({ id: 1, kind: "data", data: "late" });
  emit({ id: 1, kind: "exit", exitCode: 0 });
  r.claim(1, (e) => got.push(e));
  assert.deepEqual(got, [], "nothing was held for it");
  // Retired before it was ever claimed (closed while starting): the same.
  emit({ id: 2, kind: "data", data: "early" });
  r.retire(2);
  emit({ id: 2, kind: "exit", exitCode: 0 });
  r.claim(2, (e) => got.push(e));
  assert.deepEqual(got, []);
});

// ---- one terminal's starts and ends, with a fake bridge ----------------------------------------

/** `size`: the screen's size answer; a test that passes one also sees each open's size in `calls`. */
function fakeRun({ end = { target: "container", confirmed: true, detail: "ended" }, size } = {}) {
  const calls = [];
  const opens = [];
  let nextId = 1;
  const sized = size !== undefined;
  const bridge = {
    open: (s, cols, rows) =>
      new Promise((resolve) => {
        const id = nextId++;
        calls.push(["open", id, s.argv.join(" "), ...(sized ? [`${cols}x${rows}`] : [])]);
        opens.push(() => resolve({ ok: true, value: { id, spec: s } }));
      }),
    close: async (id) => {
      calls.push(["close", id]);
      return { ok: true, value: typeof end === "function" ? end(id) : end };
    },
  };
  const statuses = [];
  const notes = [];
  const screen = {
    size: size ?? (() => ({ cols: 80, rows: 24 })),
    note: (t) => notes.push(t),
    status: (st) => statuses.push(st),
    attach: (id) => calls.push(["attach", id]),
    detach: (id) => calls.push(["detach", id]),
  };
  const run = new TerminalRun(bridge, screen);
  const settle = () => new Promise((r) => setTimeout(r, 0));
  return { run, calls, opens, statuses, notes, settle, landOpen: async (i) => (opens[i](), settle()) };
}

test("a PTY whose open lands after its tab was closed is ended, and the close waits for it", async () => {
  const { run, calls, landOpen, settle } = fakeRun();
  void run.start(spec({ argv: ["claude", "--resume", "u"] }));
  await settle();
  let closed;
  void run.dispose().then((e) => (closed = e));
  await settle();
  assert.equal(closed, undefined, "the close waits for the open in flight");
  await landOpen(0);
  await settle();
  assert.deepEqual(calls, [["open", 1, "claude --resume u"], ["detach", 1], ["close", 1]], "it is ended, never shown");
  assert.equal(closed.confirmed, true);
});

test("a stop while an open is in flight ends that PTY, and the start does not claim it back", async () => {
  const { run, calls, statuses, landOpen, settle } = fakeRun();
  const starting = run.start(spec({ argv: ["claude", "--resume", "u"] }));
  await settle();
  // The tab's close: a stop alone, no new start.
  const stopping = run.stop();
  await landOpen(0);
  assert.equal((await stopping).confirmed, true);
  await starting;
  assert.deepEqual(calls, [["open", 1, "claude --resume u"], ["detach", 1], ["close", 1]], "never attached");
  assert.equal(run.id, undefined);
  assert.ok(!statuses.some((st) => st.kind === "running"), "never shown as running");
});

test("a restart during an open in flight ends the first PTY before opening the second", async () => {
  const { run, calls, landOpen, settle } = fakeRun();
  void run.start(spec({ argv: ["a"] }));
  await settle();
  void run.start(spec({ argv: ["b"] }), { override: true });
  await settle();
  assert.deepEqual(calls, [["open", 1, "a"]], "nothing else opens while the first is in flight");
  await landOpen(0);
  await settle();
  assert.deepEqual(calls.slice(1), [["detach", 1], ["close", 1], ["open", 2, "b"]]);
  await landOpen(1);
  assert.deepEqual(calls.at(-1), ["attach", 2]);
});

test("after an unconfirmed end nothing starts until Restart overrides it", async () => {
  const unconfirmed = { target: "container", confirmed: false, detail: "exit 4: still running" };
  const { run, calls, landOpen, statuses, settle } = fakeRun({ end: unconfirmed });
  void run.start(spec({ argv: ["claude", "--resume", "u"] }));
  await settle();
  await landOpen(0);
  // The tab's close: the end comes back unconfirmed.
  assert.deepEqual(await run.stop(), unconfirmed);
  // A Resume (planOpen relaunch) or a re-attach starts it again: refused.
  await run.start(spec({ argv: ["claude", "--resume", "u"] }));
  assert.deepEqual(statuses.at(-1), { kind: "failed", error: statuses.at(-1).error, mayBeRunning: true });
  assert.match(statuses.at(-1).error, /may still be running \(exit 4: still running\)/);
  assert.equal(calls.filter((c) => c[0] === "open").length, 1, "no second program");
  // Asked again, the answer is the same: the unconfirmed end is remembered.
  await run.start(spec({ argv: ["claude", "--resume", "u"] }));
  assert.equal(calls.filter((c) => c[0] === "open").length, 1);
  // Restart is the person's override.
  const restarting = run.start(spec({ argv: ["claude", "--resume", "u"] }), { override: true });
  await settle();
  await landOpen(1);
  await restarting;
  assert.equal(calls.filter((c) => c[0] === "open").length, 2);
  assert.deepEqual(statuses.at(-1), { kind: "running" });
});

test("a start after the program exited by itself opens without ending anything", async () => {
  const { run, calls, landOpen, settle } = fakeRun();
  void run.start(spec({ argv: ["a"] }));
  await settle();
  await landOpen(0);
  run.exited(1);
  void run.start(spec({ argv: ["b"] }));
  await settle();
  assert.deepEqual(calls.map((c) => c[0]), ["open", "attach", "open"]);
});

test("a program opens at its placement's size, waiting for the first measurement", async () => {
  let known;
  const measured = new Promise((resolve) => (known = resolve));
  const { run, calls, settle } = fakeRun({ size: () => measured });
  void run.start(spec({ argv: ["claude"] }));
  await settle();
  assert.deepEqual(calls, [], "nothing opens before the pane has a size");
  known({ cols: 132, rows: 41 });
  await settle();
  assert.deepEqual(calls, [["open", 1, "claude", "132x41"]], "it opens at the pane's size, not 80x24");
});

test("a close while a start waits for its size opens nothing, and so does a newer start", async () => {
  let known;
  const measured = new Promise((resolve) => (known = resolve));
  const { run, calls, settle } = fakeRun({ size: () => measured });
  void run.start(spec({ argv: ["a"] }));
  await settle();
  assert.equal(await run.stop(), undefined, "the tab's close: nothing ran, so nothing to end");
  known({ cols: 100, rows: 30 });
  await settle();
  assert.deepEqual(calls, [], "the superseded start opens no PTY nobody would end");
  // A restart supersedes a waiting start the same way: only the newer one opens.
  let again;
  const later = new Promise((resolve) => (again = resolve));
  const second = fakeRun({ size: () => later });
  void second.run.start(spec({ argv: ["first"] }));
  void second.run.start(spec({ argv: ["second"] }), { override: true });
  again({ cols: 90, rows: 20 });
  await settle();
  assert.deepEqual(second.calls, [["open", 1, "second", "90x20"]]);
});

/** A fake clock for `Settle` and `Bay`: timers run only when `tick` passes them. */
function fakeClock() {
  let now = 0;
  let next = 0;
  const timers = new Map();
  return {
    timers: {
      set: (run, ms) => {
        const id = next++;
        timers.set(id, { at: now + ms, run });
        return id;
      },
      clear: (id) => timers.delete(id),
    },
    tick(ms) {
      now += ms;
      for (const [id, t] of [...timers]) {
        if (t.at <= now) {
          timers.delete(id);
          t.run();
        }
      }
    },
  };
}

test("a resize is acted on once it has settled for 200 ms, not on every step of a drag", () => {
  assert.equal(geometry.SETTLE_MS, 200);
  const clock = fakeClock();
  let runs = 0;
  const settle = new geometry.Settle(() => runs++, geometry.SETTLE_MS, clock.timers);
  for (let i = 0; i < 30; i++) {
    settle.poke(); // One drag step per animation frame.
    clock.tick(16);
  }
  assert.equal(runs, 0, "nothing while the drag goes on");
  clock.tick(183);
  assert.equal(runs, 0, "nor 199 ms after its last step");
  clock.tick(1);
  assert.equal(runs, 1, "once, 200 ms after it stopped");
  settle.poke();
  settle.dispose();
  clock.tick(500);
  assert.equal(runs, 1, "a disposed settle runs nothing");
});

/** A terminal as a placement sees it: what it would measure, and every size it was given. */
function member(measured) {
  const m = { measured, sizes: [], measure: () => m.measured, resize: (s) => m.sizes.push(`${s.cols}x${s.rows}`) };
  return m;
}

test("a placement measures its visible terminal and gives every terminal that one size", () => {
  const clock = fakeClock();
  const shown = member({ cols: 120, rows: 40 });
  const hidden = member(undefined); // display:none: cannot be measured.
  const members = [shown, hidden];
  let visible = shown;
  const bay = new geometry.Bay(() => members, () => visible, geometry.SETTLE_MS, clock.timers);
  assert.equal(bay.current, undefined);
  bay.changed();
  assert.deepEqual(bay.current, { cols: 120, rows: 40 }, "the first measurement is not delayed");
  assert.deepEqual([shown.sizes, hidden.sizes], [["120x40"], ["120x40"]], "the hidden one is resized, unmeasured");
  // The window is dragged: nothing until it settles, then one resize each.
  shown.measured = { cols: 100, rows: 40 };
  bay.changed();
  clock.tick(100);
  shown.measured = { cols: 90, rows: 35 };
  bay.changed();
  clock.tick(199);
  assert.deepEqual(shown.sizes, ["120x40"], "not while the window is still changing");
  clock.tick(1);
  assert.deepEqual([shown.sizes, hidden.sizes], [["120x40", "90x35"], ["120x40", "90x35"]], "the settled size, never the one passed through");
  // Selecting the other session: it already has the size, so nothing re-flows.
  visible = hidden;
  hidden.measured = { cols: 90, rows: 35 };
  bay.changed();
  clock.tick(200);
  assert.deepEqual(hidden.sizes, ["120x40", "90x35"], "an unchanged size resizes nothing");
  // A hidden placement (the tab switched away) measures zero: skipped, the size kept.
  hidden.measured = { cols: 0, rows: 0 };
  bay.changed();
  clock.tick(200);
  assert.deepEqual(bay.current, { cols: 90, rows: 35 });
  hidden.measured = undefined;
  assert.equal(bay.measure(), false, "nothing measurable: nothing changes");
  visible = undefined;
  assert.equal(bay.measure(), false, "no terminal on screen: nothing changes");
  bay.dispose();
});

test("a terminal opening in an unmeasured placement waits for its first measurement", async () => {
  const clock = fakeClock();
  const t = member(undefined); // Its xterm has not opened yet (the font is loading).
  const bay = new geometry.Bay(() => [t], () => t, geometry.SETTLE_MS, clock.timers);
  let got;
  void bay.whenKnown().then((s) => (got = s));
  bay.changed(); // The pane was shown, but nothing in it can be measured.
  await Promise.resolve();
  assert.equal(got, undefined);
  t.measured = { cols: 150, rows: 45 };
  bay.opened(); // Its xterm opened: measured at once.
  await Promise.resolve();
  assert.deepEqual(got, { cols: 150, rows: 45 });
  assert.deepEqual(await bay.whenKnown(), { cols: 150, rows: 45 }, "a later terminal opens at it at once");
  t.measured = { cols: 10, rows: 10 };
  bay.opened();
  assert.deepEqual(bay.current, { cols: 150, rows: 45 }, "a later opening measures nothing: only a settled resize does");
});

test("a size main would refuse is never given to a terminal", () => {
  assert.equal(geometry.usable({ cols: 80, rows: 24 }), true);
  for (const bad of [undefined, { cols: 0, rows: 24 }, { cols: 80, rows: 0 }, { cols: Number.NaN, rows: 24 }, { cols: 80.5, rows: 24 }, { cols: 5000, rows: 24 }]) {
    assert.equal(geometry.usable(bad), false, JSON.stringify(bad));
  }
});

test("a tab being closed, or whose end was unconfirmed, is shown rather than started beside", () => {
  const uuid = "0f8fad5b-d9cb-469f-a165-70867728950e";
  const resume = spec({ argv: ["claude", "--resume", uuid], title: "Resume", sessionUuid: uuid });
  let s = S.reduce(S.INITIAL_STATE, { type: "open", key: 1, spec: resume, placement: "shells" });
  s = S.reduce(s, { type: "status", key: 1, status: { kind: "closing" } });
  assert.equal(S.planOpen(s, resume).kind, "show", "its end is on its way");
  assert.equal(S.statusLabel(s.entries[0].status), "ending");
  s = S.reduce(s, { type: "status", key: 1, status: { kind: "failed", error: "x", mayBeRunning: true } });
  assert.equal(S.planOpen(s, resume).kind, "show", "an unconfirmed end is possibly live");
  assert.equal(S.statusLabel(s.entries[0].status), "may still run");
  s = S.reduce(s, { type: "status", key: 1, status: { kind: "failed", error: "x" } });
  assert.equal(S.planOpen(s, resume).kind, "relaunch", "an ordinary failure is started again");
  assert.deepEqual(
    [{ kind: "starting" }, { kind: "running" }, { kind: "closing" }, { kind: "failed", error: "x", mayBeRunning: true }, { kind: "failed", error: "x" }, { kind: "exited", exitCode: 0 }].map(S.mayBeLive),
    [true, true, true, true, false, false],
  );
});

test("held output dropped unseen is reported, so main can count it as drawn", () => {
  let emit;
  const dropped = [];
  const r = new TerminalEventRouter(
    (listener) => ((emit = listener), () => {}),
    (id, chars) => dropped.push([id, chars]),
  );
  const chunk = "x".repeat(HELD_LIMIT_CHARS / 2);
  emit({ id: 1, kind: "data", data: chunk });
  emit({ id: 2, kind: "data", data: chunk });
  emit({ id: 3, kind: "data", data: "y" });
  assert.deepEqual(dropped, [[1, chunk.length]]);
  r.dispose();
});

test("what is held for unclaimed terminals is bounded", () => {
  const { r, emit, unsub } = router();
  const chunk = "x".repeat(HELD_LIMIT_CHARS / 2);
  emit({ id: 1, kind: "data", data: chunk });
  emit({ id: 2, kind: "data", data: chunk });
  emit({ id: 3, kind: "data", data: chunk });
  const got = [];
  for (const id of [1, 2, 3]) r.claim(id, (e) => got.push(e.id));
  assert.deepEqual(got, [2, 3], "the oldest went first");
  r.dispose();
  assert.equal(unsub.called, true);
});

// ---- the theme ---------------------------------------------------------------------------------

const tokensCss = fs.readFileSync(path.join(src, "renderer", "src", "styles", "tokens.css"), "utf8");

/** The custom properties set in `css`'s light :root block and in its dark one. */
function schemes() {
  const darkAt = tokensCss.indexOf("@media (prefers-color-scheme: dark)");
  const parse = (text) => Object.fromEntries([...text.matchAll(/(--[a-z0-9-]+):\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]));
  return { light: parse(tokensCss.slice(0, darkAt)), dark: { ...parse(tokensCss.slice(0, darkAt)), ...parse(tokensCss.slice(darkAt)) } };
}

function contrast(a, b) {
  const lum = (hex) => {
    const [r, g, bl] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255).map((c) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
    return 0.2126 * r + 0.7152 * g + 0.0722 * bl;
  };
  const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p);
  return (x + 0.05) / (y + 0.05);
}

test("the terminal has all 16 ANSI colours as light and dark tokens, readable as text and as backgrounds", () => {
  const { light, dark } = schemes();
  const darkOnly = tokensCss.slice(tokensCss.indexOf("@media (prefers-color-scheme: dark)"));
  const backgrounds = new Set(theme.BACKGROUND_ANSI);
  for (const [key, token] of Object.entries(theme.ANSI_TOKENS)) {
    assert.match(light[token] ?? "", /^#[0-9a-f]{6}$/i, `${token} has a light value`);
    assert.ok(darkOnly.includes(`${token}:`), `${token} has a dark value`);
    if (backgrounds.has(key)) {
      // Behind black text (ESC[30;107m, a status bar); as text, minimumContrastRatio darkens it.
      assert.ok(contrast(light["--terminal-ansi-black"], light[token]) >= 3, `black on ${key} ${light[token]}, light`);
    } else {
      assert.ok(contrast(light[token], light["--terminal-bg"]) >= 3, `${key} ${light[token]} on the light ground`);
    }
    if (key !== "black") assert.ok(contrast(dark[token], dark["--terminal-bg"]) >= 3, `${key} ${dark[token]} on the dark ground`);
  }
  assert.ok(theme.MIN_CONTRAST_RATIO >= 3, "a light colour drawn as text is fixed up");
  // A selection over cells painted white or bright white must still show (review s2-r4).
  for (const [name, scheme] of [["light", light], ["dark", dark]]) {
    for (const key of theme.BACKGROUND_ANSI) {
      const c = scheme[theme.ANSI_TOKENS[key]];
      assert.ok(contrast(c, scheme["--terminal-selection"]) >= 1.2, `${key} ${c} vs the selection ${scheme["--terminal-selection"]}, ${name}`);
    }
  }
  assert.equal(Object.keys(theme.ANSI_TOKENS).length, 16);
});

test("the theme reads every colour from its token", () => {
  const { light } = schemes();
  const t = theme.themeFrom((name) => light[name] ?? "");
  assert.equal(t.background, "#ffffff");
  assert.equal(t.brightWhite, light["--terminal-ansi-bright-white"]);
  assert.equal(t.yellow, light["--terminal-ansi-yellow"]);
  const bare = theme.themeFrom(() => "");
  assert.equal(bare.brightWhite, undefined, "an unset token leaves xterm's own colour");
  assert.equal(bare.background, "#ffffff");
});
