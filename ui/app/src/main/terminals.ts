//! The integrated terminal's PTYs (D53.10): main runs them, the renderer only draws them.
//
// Plain Node (no Electron), so it is tested with real PTYs and a stand-in `docker` outside the
// app. `node-pty` is injected rather than imported, for the same reason.
//
// A terminal is made from a spec the renderer sends, validated by `parseSpec` before anything
// runs. A container terminal is `docker exec -it -w <cwd> <container> <wrapper> <argv>`, the
// wrapper recording the program's process group inside the container so that closing it can end it
// there (`END_SCRIPT`), not only end the docker client. A host terminal is the login shell, which
// runs nothing until it is typed into, or a spec main itself built and issued (`issueHost`; the
// Container tab's `run.sh` actions now run headless instead); a host argv the renderer made up is refused. That refusal stops
// ACCIDENTAL host routing only: a host login shell takes `write`, so the renderer is trusted
// for host execution, and the defence is that the renderer is the app's own code (contextIsolation,
// sandbox, the bridge's top-frame check, a `script-src 'self'` CSP; D53.1, D53.10). A terminal's
// target is fixed when it opens. Every terminal belongs to the window that opened it: only that
// window can write to it, resize it, acknowledge its output or close it, it hears only that
// window's events, and it is ended when that window closes.
//
// A run request's program is not a window's terminal at all: main runs it headless (`runHeadless`),
// in a fixed-size PTY no window owns, sees, writes to or acknowledges, and only the app quitting ends it.

import { execFile } from "node:child_process";
import { randomUUID } from "node:crypto";
import { accessSync, constants, readFileSync, readSync, realpathSync, statSync } from "node:fs";
import { homedir, userInfo } from "node:os";
import { basename, join } from "node:path";

import {
  FLOW,
  MAX_ACK_CHARS,
  MAX_WRITE_CHARS,
  isValidSize,
  parseSpec,
  type TerminalEnd,
  type TerminalEvent,
  type TerminalInfo,
  type TerminalResult,
  type TerminalRoots,
  type TerminalSpec,
} from "../shared/terminal";
import { GIT_SELECTION } from "../shared/gitEnv";

/** The part of a `node-pty` `IPty` this module uses. */
export interface Pty {
  readonly pid: number;
  onData(listener: (data: string) => void): { dispose(): void };
  onExit(listener: (e: { exitCode: number; signal?: number }) => void): { dispose(): void };
  write(data: string): void;
  resize(cols: number, rows: number): void;
  kill(signal?: string): void;
  /**
   * The name of the process in the PTY's foreground (node-pty's `process`): the shell's own while it
   * sits at its prompt. Only a host terminal's is meaningful; a container one's is the docker client.
   */
  readonly process?: string;
  /** Stop reading the PTY (its program blocks once the kernel's buffer fills), and start again. */
  pause(): void;
  resume(): void;
}

/** One read of a PTY master at its end: what `readToTheEnd` asks the kernel for at a time. */
export const END_READ_BYTES = 64 * 1024;

/** The most `readToTheEnd` reads at one end, so it can never spin. Measured: 12 KB or less is left. */
export const END_READ_CAP = 4 * 1024 * 1024;

/**
 * Read a PTY to its end before its stream ends. libuv ends a stream at POLLHUP after a partial read
 * without reading again, and a PTY master hands data out in partial reads, so a program that exits
 * fast left the tail of its output in the kernel, unread (35 of 480 runs under 8-way load, linux-arm64,
 * node-pty 1.1.0). This wraps node-pty's socket `push`: at `push(null)`, the end, it first reads the
 * master synchronously until 0, EAGAIN, EIO or any other error (or `END_READ_CAP`), and pushes those
 * bytes as Buffers, so the socket's own decoder joins a multibyte character split at the seam. Then
 * the end goes through. It reads only at the first end, and never a destroyed socket, whose fd may
 * already be closed and reused.
 *
 * Duck-typed over node-pty's `UnixTerminal` internals (`_fd`, `_socket.push`), checked at runtime: a
 * PTY without them (a test double, another platform's) is left as it is. A test pins that node-pty
 * still has them.
 */
export function readToTheEnd(pty: Pty): void {
  const internals = pty as unknown as { _fd?: unknown; _socket?: { push?: unknown; destroyed?: unknown } };
  const fd = internals._fd;
  const socket = internals._socket;
  if (typeof fd !== "number" || typeof socket !== "object" || socket === null) return;
  const push = socket.push;
  if (typeof push !== "function") return;
  const original = push as (chunk: unknown, encoding?: unknown) => boolean;
  let ended = false;
  socket.push = function (this: unknown, chunk: unknown, encoding?: unknown): boolean {
    if (chunk === null && !ended && socket.destroyed !== true) {
      ended = true;
      const buf = Buffer.alloc(END_READ_BYTES);
      let total = 0;
      while (total < END_READ_CAP) {
        let n: number;
        try {
          n = readSync(fd, buf, 0, Math.min(buf.length, END_READ_CAP - total), null);
        } catch {
          // EAGAIN (nothing left), EIO (the slave is gone and the master empty), or anything else.
          break;
        }
        if (n <= 0) break;
        total += n;
        original.call(this, Buffer.from(buf.subarray(0, n)));
      }
    }
    return original.call(this, chunk, encoding);
  };
}

/** `node-pty`'s `spawn`, narrowed to what this module passes. */
export type SpawnPty = (
  file: string,
  args: string[],
  options: { name: string; cols: number; rows: number; cwd: string; env: Record<string, string> },
) => Pty;

/** What main knows about the machine it runs on, resolved per open (docker may appear later). */
export interface TerminalEnvironment {
  readonly roots: TerminalRoots;
  /** The `docker` client, by absolute path, or `undefined` when none was found (`dockerSearchPath`). */
  docker(): string | undefined;
  /** Where `docker` was looked for, for the message when it was not found. */
  dockerSearched(): readonly string[];
  /** The host's login shell, by absolute path. */
  readonly hostShell: string;
  /** The environment a host terminal (and the docker client) starts with. */
  readonly env: Readonly<Record<string, string | undefined>>;
  /** Whether `path` is a directory on the host. */
  isDirectory(path: string): boolean;
  /**
   * Run a short command to completion (the in-container end), with its exit code (`null` when it
   * was killed or never started) and what it printed.
   */
  run(file: string, args: readonly string[], timeoutMs: number): Promise<{ code: number | null; output: string }>;
  /** Where, inside the container, each container terminal's process is recorded. */
  readonly containerRunDir: string;
  /** Whether process `pid` (a PTY's child) still exists. */
  processAlive(pid: number): boolean;
  /** Send `signal` to every process in group `pgid` (a host PTY's child leads its own). */
  signalGroup(pgid: number, signal: NodeJS.Signals): void;
}

/**
 * How often a paused PTY's program is checked for having exited. node-pty 1.1.0 waits at most
 * 200 ms (`DESTROY_SOCKET_TIMEOUT_MS` in its `unixTerminal.js`) after its child exits for the
 * socket to drain, then destroys it with whatever is unread; a socket left paused never drains.
 */
export const PAUSED_EXIT_CHECK_MS = 50;

/** `TerminalEnvironment.containerRunDir` on a real machine: the container's own tmp. */
export const CONTAINER_RUN_DIR = "/tmp/jkb-terminals";

/**
 * The wrapper every container program runs under: `$1` is the file to record in, the rest is the
 * program. It records its own PID and then becomes the program (`exec`), so the PID is the
 * program's. `docker exec -t` starts it as a session (and so a process group) leader, which is what
 * `END_SCRIPT` signals. If it cannot record, it refuses to run rather than start something closing
 * could not end.
 */
export const WRAPPER_SCRIPT =
  'mkdir -p "${1%/*}" && printf \'%s\\n\' "$$" >"$1" || { echo "jkb: could not record this terminal in $1; not starting it" >&2; exit 125; }; shift; exec "$@"';

/**
 * Ends a container program from a second `docker exec`: `$1` is the file the wrapper recorded in.
 * It sends the recorded process group a hangup — what closing a terminal sends, and what an
 * interactive shell (which ignores TERM) passes on to its jobs — then TERM after 2 s and KILL after
 * 4 s, and succeeds only once the recorded process is gone or a zombie (exit 0). 3: nothing
 * recorded; 4: still running after 5 s.
 */
export const END_SCRIPT = [
  'p=$(cat "$1" 2>/dev/null) || { echo "nothing recorded at $1" >&2; exit 3; }',
  'case $p in ""|*[!0-9]*) echo "not a process id in $1" >&2; exit 3;; esac',
  // Which process this is, for the session registry (`parseEndProof`): its pid and pid namespace,
  // what a registry hold's pid and instance name. Said before it is ended, while /proc still has it.
  'printf \'jkb-end %s %s\\n\' "$p" "$(readlink "/proc/$p/ns/pid" 2>/dev/null)"',
  // Gone, or a zombie its parent has not reaped yet (it has ended either way).
  'running() { kill -0 "$p" 2>/dev/null || return 1; s=$(cat "/proc/$p/stat" 2>/dev/null) || return 0; case ${s##*") "} in Z*) return 1;; esac; return 0; }',
  'kill -s HUP -- "-$p" 2>/dev/null',
  "i=0",
  "while running; do",
  "  i=$((i+1))",
  '  [ "$i" -eq 20 ] && kill -s TERM -- "-$p" 2>/dev/null',
  '  [ "$i" -eq 40 ] && kill -s KILL -- "-$p" 2>/dev/null',
  '  [ "$i" -gt 50 ] && { echo "process $p is still running" >&2; exit 4; }',
  "  sleep 0.1",
  "done",
  'rm -f "$1"',
].join("\n");

/** How long main waits for the in-container end, and for a host program to exit after its hangup. */
export const END_TIMEOUT_MS = 10_000;

/**
 * The process an end ended, as `END_SCRIPT` names it: its pid, and the pid namespace that pid means
 * something in. A session registry hold names the same two (`pid`, and its instance's `/pidns` part),
 * so this is what says which hold the app's terminal ran (`sessionEnds.ts`).
 */
export interface EndProof {
  readonly pid: string;
  readonly pidns: string;
}

const PROOF_LINE = /^jkb-end ([0-9]+) ?(\S*)\s*$/m;

/** The proof line `END_SCRIPT` printed, if it printed one. */
export function parseEndProof(output: string): EndProof | undefined {
  const m = PROOF_LINE.exec(output);
  return m === null ? undefined : { pid: m[1] as string, pidns: m[2] ?? "" };
}

/** `output` without the proof line: what is shown when an end fails. */
function withoutProof(output: string): string {
  return output
    .split("\n")
    .filter((l) => !PROOF_LINE.test(l))
    .join("\n")
    .trim();
}

/** One ended terminal: what it ran, how its end went, and — confirmed in the container — which process it was. */
export interface Ended {
  readonly owner: number | undefined;
  readonly spec: TerminalSpec;
  readonly end: TerminalEnd;
  readonly proof?: EndProof;
}

/**
 * Says what runs in the foreground of a container terminal, from a second `docker exec`: `$1` is the
 * file the wrapper recorded in. The recorded process leads its terminal's session; the terminal's
 * foreground process group (`tpgid`, field 8 of `/proc/<pid>/stat`) is its own while a shell sits at
 * its prompt, and a job's while one runs. Prints that job's leader's name, or nothing when the shell
 * is in the foreground or the program is gone (exit 0); 3: nothing recorded.
 */
export const FOREGROUND_SCRIPT = [
  'p=$(cat "$1" 2>/dev/null) || { echo "nothing recorded at $1" >&2; exit 3; }',
  'case $p in ""|*[!0-9]*) echo "not a process id in $1" >&2; exit 3;; esac',
  's=$(cat "/proc/$p/stat" 2>/dev/null) || exit 0',
  // The fields after the name, which may hold spaces: state ppid pgrp session tty_nr tpgid.
  'set -- ${s##*") "}',
  'case $6 in ""|-*|*[!0-9]*) exit 0;; esac',
  '[ "$6" = "$3" ] && exit 0',
  'cat "/proc/$6/comm" 2>/dev/null || echo "a program"',
].join("\n");

/** How long main waits to learn what runs in a terminal (`FOREGROUND_SCRIPT`). */
export const FOREGROUND_TIMEOUT_MS = 5_000;

/**
 * The host end, as `END_SCRIPT` does it in the container: a hangup, TERM if the program is still
 * there after `term` ms, KILL after `kill` ms, and unconfirmed if it has not exited by `giveUp`.
 */
export const HOST_END_MS = { term: 2_000, kill: 4_000, giveUp: 5_000 } as const;

/**
 * The container `docker exec` enters: `run.sh`'s own rule, `NAME="${JKB_CONTAINER_NAME:-jkb-dev}"` --
 * unset or empty is the default, anything else is taken as it is. It trimmed, so `'jkb-alt '` sent
 * terminals into `jkb-alt` while run.sh and the tab's buttons addressed `'jkb-alt '` (review s8 round 2);
 * untrimmed, such a name fails in both places alike.
 */
export function containerName(env: Readonly<Record<string, string | undefined>>): string {
  const name = env["JKB_CONTAINER_NAME"];
  return name === undefined || name === "" ? "jkb-dev" : name;
}

/** The program a container terminal runs when its spec names none: the image's shell, by absolute path. */
export const CONTAINER_SHELL: readonly string[] = ["/bin/bash", "-l"];

/** `TERM` for every terminal: what xterm.js emulates. */
export const TERM = "xterm-256color";

/**
 * The fixed half of the PATH `.container/run.sh` builds for itself, in its order (its first line,
 * `jkb_path=`). A test reads run.sh and holds the two equal.
 */
export const RUN_SH_PATH: readonly string[] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin", "/usr/local/bin", "/opt/homebrew/bin"];

/**
 * The `PATH` every host program main starts gets: the inherited directories in their order (empty
 * segments, which mean the current directory, and repeats dropped), then each `RUN_SH_PATH`
 * directory not already there. A Dock-launched app inherits launchd's `/usr/bin:/bin:/usr/sbin:/sbin`,
 * so the host `jkb` it started could not find `gh` in `/opt/homebrew/bin` and the Work tab said gh
 * was not installed. Appending, never replacing: a shell-launched app keeps its own precedence and its
 * `~/.cargo/bin`, and nothing it preferred is shadowed by `/usr/bin`.
 */
export function hostPath(inherited: string | undefined): string {
  const out: string[] = [];
  for (const dir of [...(inherited ?? "").split(":"), ...RUN_SH_PATH]) {
    if (dir !== "" && !out.includes(dir)) out.push(dir);
  }
  return out.join(":");
}

/** The kit home's `path-keep`, under the account's home: run.sh's `jkb_keepf`. */
export const PATH_KEEP_IN_HOME = ".local/share/jkb-container-kit/path-keep";

/**
 * Where a container terminal looks for `docker`: RUN.SH'S RULE, so a terminal runs the docker client
 * the Container tab's buttons run (review s8 round 3). It had a list of its own, which missed a
 * Docker Desktop in `~/.docker/bin` named in path-keep -- the tab worked and every container terminal
 * said "docker not found" -- and put `/usr/local/bin` before `/usr/bin`, the other way round from
 * run.sh. So: each absolute line of path-keep, then `RUN_SH_PATH`. Never the app's own `PATH`: a GUI
 * app's is not the shell's, and what runs outside the sandbox is named absolutely.
 */
export function dockerSearchPath(pathKeep: string | undefined): string[] {
  const kept = (pathKeep ?? "").split("\n").filter((line) => line.startsWith("/"));
  return [...kept, ...RUN_SH_PATH];
}

/** A container name `docker exec` will take as a name, never as a flag. */
export const CONTAINER_NAME = /^[A-Za-z0-9][A-Za-z0-9_.-]*$/;

/** A terminal's tag: names its record in the container. Never a path or a flag. */
const TAG = /^[A-Za-z0-9-]{1,64}$/;

/** What to spawn for a spec: the program, its arguments, and the directory to start it in. */
export interface Command {
  readonly file: string;
  readonly args: readonly string[];
  readonly cwd: string;
  /** For a container program: the second `docker exec` that ends it inside the container. */
  readonly end?: { readonly file: string; readonly args: readonly string[] };
  /** For a container program: the `docker exec` that says what runs in its foreground. */
  readonly foreground?: { readonly file: string; readonly args: readonly string[] };
}

/** A variable name main adds to a program's environment: never an option, never `=`. */
const ENV_NAME = /^[A-Z_][A-Z0-9_]*$/;

/**
 * Why `extraEnv` is not an environment main may add to a program, or `undefined`: every name an
 * `ENV_NAME`, no value holding a NUL. Checked once, where a headless run starts (`runHeadless`), for
 * every target, and again by `commandFor` for the `docker exec -e` it builds.
 */
export function envRefusal(extraEnv: Readonly<Record<string, string>>): string | undefined {
  const bad = Object.keys(extraEnv).find((k) => !ENV_NAME.test(k) || typeof extraEnv[k] !== "string" || extraEnv[k]!.includes("\0"));
  return bad === undefined ? undefined : `not an environment variable main sets: ${JSON.stringify(bad)}`;
}

/**
 * The command a spec runs. A container spec's `cwd` is the container's and goes to `docker exec
 * -w`; the docker client itself starts in the host's home, which exists. `tag` names the
 * container program's record (`WRAPPER_SCRIPT`), unique per terminal. `extraEnv` — main's own, for a
 * headless run (`runHeadless`) — reaches a container program as `docker exec -e`; a host program gets
 * it in its spawn environment instead (`TerminalHost.runHeadless`).
 */
export function commandFor(
  spec: TerminalSpec,
  env: TerminalEnvironment,
  tag: string,
  extraEnv: Readonly<Record<string, string>> = {},
): TerminalResult<Command> {
  const refused = envRefusal(extraEnv);
  if (refused !== undefined) return { ok: false, error: refused };
  if (spec.target === "container") {
    const docker = env.docker();
    if (docker === undefined) {
      return { ok: false, error: `docker not found (looked in ${env.dockerSearched().join(", ")}, as run.sh does)` };
    }
    const container = env.roots.container;
    if (!CONTAINER_NAME.test(container)) return { ok: false, error: `not a container name: ${JSON.stringify(container)}` };
    if (!TAG.test(tag)) return { ok: false, error: `not a terminal tag: ${JSON.stringify(tag)}` };
    const record = `${env.containerRunDir.replace(/\/+$/, "")}/${tag}.pid`;
    const program = spec.argv.length > 0 ? spec.argv : CONTAINER_SHELL;
    return {
      ok: true,
      value: {
        file: docker,
        // Everything after the container name is the command, never docker's flags.
        args: [
          "exec", "-i", "-t", "-e", `TERM=${TERM}`, "-e", "COLORTERM=truecolor",
          ...Object.entries(extraEnv).flatMap(([k, v]) => ["-e", `${k}=${v}`]),
          "-w", spec.cwd, container,
          "/bin/sh", "-c", WRAPPER_SCRIPT, "jkb-terminal", record, ...program,
        ],
        cwd: env.roots.hostHome,
        end: { file: docker, args: ["exec", container, "/bin/sh", "-c", END_SCRIPT, "jkb-terminal-end", record] },
        foreground: { file: docker, args: ["exec", container, "/bin/sh", "-c", FOREGROUND_SCRIPT, "jkb-terminal-foreground", record] },
      },
    };
  }
  if (!env.isDirectory(spec.cwd)) return { ok: false, error: `no such directory on the host: ${spec.cwd}` };
  const [program, ...args] = spec.argv;
  if (program === undefined) return { ok: true, value: { file: env.hostShell, args: ["-l"], cwd: spec.cwd } };
  // Only main's own specs carry a host argv, and they name their program absolutely; nothing is
  // looked up on the app's PATH (a Dock-launched app's is launchd's, not the shell's).
  if (!program.startsWith("/")) return { ok: false, error: `a host program is named by absolute path: ${program}` };
  return { ok: true, value: { file: program, args, cwd: spec.cwd } };
}

/**
 * The environment any program main starts on the host begins from: main's own, without Electron's
 * variables (`ELECTRON_RUN_AS_NODE` would turn a child Electron into Node). The one rule, for a
 * terminal, the container kit's `run.sh --status` and the updater's runs alike (the updater also drops
 * git's repository selection), so the run.sh that `--status` asks and
 * the run.sh a button runs are handed the same `JKB_CONTAINER_NAME`/`JKB_CONTAINER_IMAGE`. Which
 * container a CONTAINER terminal enters is `containerName`'s, below. `PATH` completed with run.sh's
 * fixed directories (`hostPath`), so a Dock-launched app's host jkb finds gh.
 */
export function hostEnv(env: Readonly<Record<string, string | undefined>>): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(env)) {
    if (v !== undefined && !k.startsWith("ELECTRON_")) out[k] = v;
  }
  out["PATH"] = hostPath(env["PATH"]);
  return out;
}

/** The environment a terminal's process starts with: `hostEnv`, with the terminal's `TERM`. */
export function terminalEnv(env: Readonly<Record<string, string | undefined>>): Record<string, string> {
  const out = hostEnv(env);
  out["TERM"] = TERM;
  out["COLORTERM"] = "truecolor";
  return out;
}

/**
 * The ACCOUNT's home — the passwd entry, which is what `run.sh` builds its own HOME from (and so
 * where it finds the kit and mounts `~/repos` from) — rather than `$HOME`, which a launching
 * terminal can set.
 */
export function accountHome(): string {
  try {
    return userInfo().homedir || homedir();
  } catch {
    return homedir();
  }
}

/** The container's repos directory (`CTR_REPOS` in `.container/run.sh`). */
export const CONTAINER_REPOS = "/home/vscode/repos";

/**
 * Where terminals run on this machine: the container `run.sh` starts (`$JKB_CONTAINER_NAME`, the
 * variable it reads, default `jkb-dev` — read from the app's OWN environment, which for a
 * Dock-launched app is not the shell's; ui/README.md says how to set it there) and the repos mount,
 * the one directory both sides see: `~/repos` as spelled and with its links resolved
 * (`HOST_REPOS`/`HOST_REPOS_REAL`), so a path reached through either maps into the container.
 */
export function machineRoots(
  home: string,
  env: Readonly<Record<string, string | undefined>>,
  account: string = accountHome(),
): TerminalRoots {
  // `run.sh` mounts `~/repos` of the ACCOUNT's home, whatever `$HOME` the app was started with.
  const hostRepos = join(account, "repos");
  let hostReposReal = hostRepos;
  try {
    hostReposReal = realpathSync(hostRepos);
  } catch {
    // Not there yet: only the spelling can name it.
  }
  return {
    container: containerName(env),
    containerRepos: CONTAINER_REPOS,
    hostRepos,
    hostReposReal,
    hostHome: home,
  };
}

/** Where the system lists the shells a person may log in with (`getusershell(3)`). */
export const SHELLS_FILE = "/etc/shells";

/** Programs an account is given as its shell to refuse an interactive login: they exit at once. */
export const NOT_INTERACTIVE = new Set(["nologin", "false"]);

/**
 * The variable naming a stand-in for the account's login shell (its passwd entry), honoured only in
 * an unpackaged app: the smoke sets it to `/usr/sbin/nologin`, as the land gate's account has, so the
 * host terminal's fall-through is exercised on any machine.
 */
export const LOGIN_SHELL_VAR = "JKB_APP_LOGIN_SHELL";

/** The account's login shell: its passwd entry, or `LOGIN_SHELL_VAR`'s stand-in in an unpackaged app. */
export function loginShellFor(isPackaged: boolean, env: Readonly<Record<string, string | undefined>>): string | undefined {
  const standIn = env[LOGIN_SHELL_VAR]?.trim();
  if (!isPackaged && standIn !== undefined && standIn !== "") return standIn;
  try {
    return userInfo().shell ?? undefined;
  } catch {
    return undefined;
  }
}

/**
 * The first candidate a host terminal can run interactively: an absolute path to an executable file,
 * not `nologin` or `false`, and listed in `shellsFile` when that file exists. A candidate that fails
 * any of these is skipped for the next (measured 2026-12-23: the land gate's account has
 * `/usr/sbin/nologin` and no `$SHELL`, and a host terminal that ran it closed at once). `/bin/sh`
 * when none qualifies.
 */
export function pickHostShell(candidates: readonly (string | undefined)[], shellsFile: string = SHELLS_FILE): string {
  let listed: Set<string> | undefined;
  try {
    listed = new Set(
      readFileSync(shellsFile, "utf8")
        .split("\n")
        .map((line) => line.replace(/#.*/, "").trim())
        .filter((line) => line !== ""),
    );
  } catch {
    // No list here: nothing to check against.
    listed = undefined;
  }
  const runnable = (s: string): boolean => {
    try {
      accessSync(s, constants.X_OK);
      return statSync(s).isFile();
    } catch {
      return false;
    }
  };
  const shell = candidates.find(
    (s): s is string =>
      s !== undefined && s.startsWith("/") && !NOT_INTERACTIVE.has(basename(s)) && (listed === undefined || listed.has(s)) && runnable(s),
  );
  return shell ?? "/bin/sh";
}

/**
 * The real machine: docker by run.sh's rule (`dockerSearchPath`, path-keep under the ACCOUNT's home,
 * where run.sh reads it), the host shell from `$SHELL`, then the login shell, then the usual ones
 * (`pickHostShell`).
 */
export function machineEnvironment(
  roots: TerminalRoots,
  env: Readonly<Record<string, string | undefined>>,
  loginShell?: string,
  account: string = accountHome(),
  shellsFile: string = SHELLS_FILE,
): TerminalEnvironment {
  const isFile = (p: string): boolean => {
    try {
      return statSync(p).isFile();
    } catch {
      return false;
    }
  };
  const isExecutable = (p: string): boolean => {
    try {
      accessSync(p, constants.X_OK);
      return isFile(p);
    } catch {
      return false;
    }
  };
  // Read per open, as run.sh reads it per run: a path-keep line added later is honoured without a restart.
  const searched = (): string[] => {
    let keep: string | undefined;
    try {
      keep = readFileSync(join(account, PATH_KEEP_IN_HOME), "utf8");
    } catch {
      keep = undefined;
    }
    return dockerSearchPath(keep);
  };
  return {
    roots,
    docker: () => searched().map((d) => join(d, "docker")).find(isExecutable),
    dockerSearched: searched,
    hostShell: pickHostShell([env["SHELL"], loginShell, "/bin/zsh", "/bin/bash", "/bin/sh"], shellsFile),
    env,
    isDirectory: (p) => {
      try {
        return statSync(p).isDirectory();
      } catch {
        return false;
      }
    },
    run: runToEnd(env),
    containerRunDir: CONTAINER_RUN_DIR,
    processAlive: (pid) => {
      try {
        process.kill(pid, 0);
        return true;
      } catch (e) {
        // EPERM: it exists, as someone else's.
        return (e as { code?: unknown }).code === "EPERM";
      }
    },
    signalGroup: (pgid, signal) => {
      try {
        process.kill(-pgid, signal);
      } catch {
        // Gone already.
      }
    },
  };
}

/** `TerminalEnvironment.run` with `execFile`, in `env` (without Electron's variables). */
export function runToEnd(env: Readonly<Record<string, string | undefined>>): TerminalEnvironment["run"] {
  return (file, args, timeoutMs) =>
    new Promise((resolve) => {
      execFile(file, [...args], { env: terminalEnv(env), timeout: timeoutMs, maxBuffer: 64 * 1024 }, (error, stdout, stderr) => {
        const output = `${stdout}${stderr}`.trim();
        if (error === null) return resolve({ code: 0, output });
        const code = (error as { code?: unknown }).code;
        resolve({ code: typeof code === "number" ? code : null, output: output || error.message });
      });
    });
}

/**
 * The size of every headless run's PTY (`TerminalHost.runHeadless`): fixed, so a program's output
 * wraps the same way on every run, whoever later reads it.
 */
export const HEADLESS_SIZE = { cols: 120, rows: 40 } as const;

/**
 * A run main starts headless, once (`TerminalHost.runHeadless`, a run request's program): what it
 * adds to the program's environment, and the hooks that hear it. No window owns it, so no window's
 * close or reload touches it; only the app quitting ends it.
 */
export interface OnceRun {
  /**
   * Added to the program's environment: a host program's spawn environment (which also drops git's
   * repository selection, `GIT_SELECTION`), or `docker exec -e` for a container program.
   */
  readonly env: Readonly<Record<string, string>>;
  /**
   * Asked just before the spawn: why it must not start now (its directory is no longer the one that
   * was pinned, say), or `undefined`. A refusal is `onFail`, and nothing is spawned.
   */
  verify?(): string | undefined;
  /** The program started. */
  onOpen(handle: OnceHandle): void;
  /**
   * Output, gathered for `FLUSH_MS`, in order. Main is its only reader, so it is acknowledged as it
   * is handed over.
   */
  onData(data: string): void;
  /** The program exited; every byte of its output was handed to `onData` first. */
  onExit(end: { readonly exitCode: number; readonly signal?: number }): void;
  /** Nothing started: an environment main may not set, a refused `verify`, no docker, a failed spawn. */
  onFail(error: string): void;
}

/** A started headless run, for the runner's timeout. */
export interface OnceHandle {
  readonly id: number;
  /**
   * Stop the program for its timeout. A host program's process group gets SIGTERM, then SIGKILL after
   * `graceMs` if it has not exited. A container program is ended inside the container by the wrapper's
   * recorded PID (`END_SCRIPT`), as an explicit close is. Resolves once that has been done.
   */
  stop(graceMs: number): Promise<void>;
}

interface Running {
  /** The window that opened it; `undefined` for a headless run, which no window owns. */
  readonly owner: number | undefined;
  readonly info: TerminalInfo;
  readonly pty: Pty;
  /** The second docker exec that ends a container program inside the container. */
  readonly end: Command["end"];
  /** The `docker exec` that says what runs in a container program's foreground. */
  readonly foreground: Command["foreground"];
  /** The program the PTY started (a host shell's own name is what "idle at its prompt" looks like). */
  readonly file: string;
  /** Resolves when the PTY's program has exited. */
  readonly exited: Promise<void>;
  pending: string;
  timer: ReturnType<typeof setTimeout> | undefined;
  /** Characters sent and not yet acknowledged as drawn (flow control). */
  unacked: number;
  paused: boolean;
  /** While paused: the check for the program having exited (`PAUSED_EXIT_CHECK_MS`). */
  exitCheck: ReturnType<typeof setInterval> | undefined;
  /** The program has exited: whatever is left is read through, never paused for again. */
  draining: boolean;
  /**
   * Its window closed or reloaded (`closeAll`): it is still read (and ended), but nothing more is
   * sent — a reloaded page under the same id would hold its output and exit as a terminal opening.
   */
  disowned: boolean;
  /** The headless run it is (`runHeadless`), which hears its output and exit. */
  readonly once: OnceRun | undefined;
}

/**
 * How long output is gathered before it is sent. One IPC message per PTY read costs more than the
 * drawing it feeds when a build scrolls; a few milliseconds is below what a typist notices.
 */
export const FLUSH_MS = 4;

/** Output gathered past this is sent at once rather than waiting for the timer. */
export const FLUSH_BYTES = 256 * 1024;

/**
 * The PTYs main runs, keyed by id: each owned by the window (`webContents` id) that opened it, or by
 * main itself (a headless run).
 */
export class TerminalHost {
  private readonly running = new Map<number, Running>();
  private nextId = 1;

  /** Per window: the host programs (cwd and argv) main itself built and handed that window. */
  private readonly issued = new Map<number, Set<string>>();

  constructor(
    private readonly spawn: SpawnPty,
    private readonly environment: TerminalEnvironment,
    /** Delivers an event to the window that owns the terminal. */
    private readonly emit: (owner: number, event: TerminalEvent) => void,
    private readonly newTag: () => string = () => randomUUID(),
  ) {}

  private static hostKey(spec: TerminalSpec): string {
    return JSON.stringify([spec.cwd, spec.argv]);
  }

  /**
   * Let `owner` run `spec` on the host: only for a spec main built itself from its own constants
   * as it hands it out — never for one the renderer sent. It lasts until that window closes or
   * reloads. Nothing issues one today: the Container tab's `run.sh` actions, its one user, now run
   * headless in main (`containerRuns.ts`), so every host argv a window sends is refused.
   */
  issueHost(owner: number, spec: TerminalSpec): void {
    const set = this.issued.get(owner) ?? new Set<string>();
    set.add(TerminalHost.hostKey(spec));
    this.issued.set(owner, set);
  }

  /** Start a terminal for `owner` from an unvalidated spec, at an initial size. */
  open(owner: number, rawSpec: unknown, cols: unknown, rows: unknown): TerminalResult<TerminalInfo> {
    const parsed = parseSpec(rawSpec);
    if (!parsed.ok) return parsed;
    if (!isValidSize(cols, rows)) return { ok: false, error: "not a terminal size" };
    const spec = parsed.value;
    // The host runs the login shell, or a program main built; never argv the renderer chose.
    if (spec.target === "host" && spec.argv.length > 0 && !(this.issued.get(owner)?.has(TerminalHost.hostKey(spec)) ?? false)) {
      return { ok: false, error: "the host runs only its login shell or what the app itself built; programs run in the container" };
    }
    return this.start(owner, spec, cols as number, rows as number, undefined);
  }

  /**
   * Run `spec` — one main built itself, a run request's (`execRun.ts`) — headless: in a PTY of
   * `HEADLESS_SIZE` that no window owns, sees or can write to. Its output goes only to `run.onData`
   * and is acknowledged as it is handed over, so the flow control meant for a window's drawing never
   * pauses a program nobody watches. Exactly one of `run.onOpen` and `run.onFail` is called, before
   * this returns.
   */
  runHeadless(spec: TerminalSpec, run: OnceRun): void {
    // Checked here, for every target: a host program gets `run.env` merged into its spawn environment.
    const refused = envRefusal(run.env);
    if (refused !== undefined) {
      run.onFail(refused);
      return;
    }
    this.start(undefined, spec, HEADLESS_SIZE.cols, HEADLESS_SIZE.rows, run);
  }

  /** Spawn `spec`'s PTY: a window's terminal (`owner`), or a headless run (`once`, and no owner). */
  private start(
    owner: number | undefined,
    spec: TerminalSpec,
    cols: number,
    rows: number,
    once: OnceRun | undefined,
  ): TerminalResult<TerminalInfo> {
    const failed = (error: string): TerminalResult<TerminalInfo> => {
      once?.onFail(error);
      return { ok: false, error };
    };
    const unverified = once?.verify?.();
    if (unverified !== undefined) return failed(unverified);
    const command = commandFor(spec, this.environment, this.newTag(), spec.target === "container" ? once?.env : undefined);
    if (!command.ok) return failed(command.error);

    let env = terminalEnv(this.environment.env);
    if (once !== undefined && spec.target === "host") {
      for (const k of GIT_SELECTION) delete env[k];
      env = { ...env, ...once.env };
    }
    let pty: Pty;
    try {
      pty = this.spawn(command.value.file, [...command.value.args], {
        name: "xterm-256color",
        cols,
        rows,
        cwd: command.value.cwd,
        env,
      });
    } catch (e) {
      return failed(`could not start ${command.value.file}: ${e instanceof Error ? e.message : String(e)}`);
    }
    // Every PTY, a window's or a headless run's, is read to its end before its stream ends, so a
    // fast program's last output is not left in the kernel.
    readToTheEnd(pty);
    const id = this.nextId++;
    let markExited = (): void => undefined;
    const exited = new Promise<void>((resolve) => (markExited = resolve));
    const entry: Running = {
      owner,
      info: { id, spec },
      pty,
      end: command.value.end,
      foreground: command.value.foreground,
      file: command.value.file,
      exited,
      pending: "",
      timer: undefined,
      unacked: 0,
      paused: false,
      exitCheck: undefined,
      draining: false,
      // A headless run is never sent to a window.
      disowned: owner === undefined,
      once,
    };
    this.running.set(id, entry);
    pty.onData((data) => {
      entry.pending += data;
      if (entry.pending.length >= FLUSH_BYTES) this.flush(entry);
      else entry.timer ??= setTimeout(() => this.flush(entry), FLUSH_MS);
    });
    pty.onExit(({ exitCode, signal }) => {
      // Never paused again: the final flush must not start an exit check nothing would clear.
      entry.draining = true;
      this.unpause(entry);
      this.flush(entry);
      this.running.delete(id);
      markExited();
      if (!entry.disowned && owner !== undefined) this.emit(owner, { id, kind: "exit", exitCode, ...(signal ? { signal } : {}) });
      entry.once?.onExit({ exitCode, ...(signal ? { signal } : {}) });
    });
    once?.onOpen({ id, stop: (graceMs) => this.stopOnce(entry, graceMs) });
    return { ok: true, value: entry.info };
  }

  /** `OnceHandle.stop`: a host group's SIGTERM then SIGKILL, or the in-container end. */
  private async stopOnce(entry: Running, graceMs: number): Promise<void> {
    entry.draining = true;
    this.unpause(entry);
    if (entry.end !== undefined) {
      await this.end(entry);
      return;
    }
    let gone = false;
    void entry.exited.then(() => (gone = true));
    // node-pty's child calls setsid: its pid leads the group everything it started is in.
    this.environment.signalGroup(entry.pty.pid, "SIGTERM");
    await Promise.race([entry.exited, new Promise<void>((resolve) => setTimeout(resolve, graceMs).unref?.())]);
    if (!gone) this.environment.signalGroup(entry.pty.pid, "SIGKILL");
  }

  private flush(entry: Running): void {
    if (entry.timer !== undefined) clearTimeout(entry.timer);
    entry.timer = undefined;
    if (entry.pending === "") return;
    const data = entry.pending;
    entry.pending = "";
    // A headless run's only reader is main (`once.onData`, below), which takes all of it as it comes:
    // acknowledged here, its output never counts toward a pause.
    if (entry.owner !== undefined) entry.unacked += data.length;
    // Past the high watermark the PTY is not read until the renderer catches up: the program
    // blocks on a full buffer instead of growing the IPC queue and xterm's write buffer.
    if (!entry.paused && !entry.draining && entry.unacked > FLOW.high && this.running.has(entry.info.id)) {
      entry.paused = true;
      try {
        entry.pty.pause();
      } catch {
        // Exited: nothing to pause.
      }
      // A program that exits while its output is unread would lose that output to node-pty's
      // 200 ms destroy timer: once it is gone, the rest is read through, acknowledged or not.
      entry.exitCheck = setInterval(() => {
        if (this.environment.processAlive(entry.pty.pid)) return;
        entry.draining = true;
        this.unpause(entry);
      }, PAUSED_EXIT_CHECK_MS);
      entry.exitCheck.unref?.();
    }
    entry.once?.onData(data);
    if (!entry.disowned && entry.owner !== undefined) this.emit(entry.owner, { id: entry.info.id, kind: "data", data });
  }

  /** The renderer drew `chars` of a terminal's output. Whether it was taken. */
  ack(owner: number, id: unknown, chars: unknown): boolean {
    const entry = this.owned(owner, id);
    if (entry === undefined || !Number.isInteger(chars) || (chars as number) < 1 || (chars as number) > MAX_ACK_CHARS) return false;
    entry.unacked = Math.max(0, entry.unacked - (chars as number));
    if (entry.paused && entry.unacked < FLOW.low) this.unpause(entry);
    return true;
  }

  private unpause(entry: Running): void {
    if (entry.exitCheck !== undefined) clearInterval(entry.exitCheck);
    entry.exitCheck = undefined;
    if (!entry.paused) return;
    entry.paused = false;
    try {
      entry.pty.resume();
    } catch {
      // Gone: nothing to resume.
    }
  }

  /** Whether main has stopped reading terminal `id` until its output is drawn (for tests). */
  isPaused(id: number): boolean {
    return this.running.get(id)?.paused ?? false;
  }

  /** The terminal `id`, if `owner` owns it and it is still running. No window owns a headless run. */
  private owned(owner: number, id: unknown): Running | undefined {
    if (typeof id !== "number") return undefined;
    const entry = this.running.get(id);
    return entry !== undefined && entry.owner !== undefined && entry.owner === owner ? entry : undefined;
  }

  /** Where `owner`'s terminal `id` runs, or `undefined` when it owns no such running terminal (`drops.ts`). */
  targetOf(owner: number, id: unknown): TerminalSpec["target"] | undefined {
    return this.owned(owner, id)?.info.spec.target;
  }

  /** Send keystrokes (or a paste) to a terminal. Whether it was taken. */
  write(owner: number, id: unknown, data: unknown): boolean {
    const entry = this.owned(owner, id);
    if (entry === undefined || typeof data !== "string" || data.length > MAX_WRITE_CHARS) return false;
    entry.pty.write(data);
    return true;
  }

  /** Resize a terminal. Whether it was taken. */
  resize(owner: number, id: unknown, cols: unknown, rows: unknown): boolean {
    const entry = this.owned(owner, id);
    if (entry === undefined || !isValidSize(cols, rows)) return false;
    try {
      entry.pty.resize(cols as number, rows as number);
    } catch {
      return false; // Exited between the check and the call: its exit event is on its way.
    }
    return true;
  }

  /**
   * End a terminal's program, and say whether it is seen to have ended. The PTY's exit still
   * arrives as an event. A host program is sent a hangup and is confirmed by its exit. A container
   * program is ended inside the container by the end command, and confirmed only by that command's
   * success: killing the `docker exec` client is not taken to end what it runs.
   */
  async close(owner: number, id: unknown): Promise<TerminalResult<TerminalEnd>> {
    const ended = await this.closeOne(owner, id);
    return ended.ok ? { ok: true, value: ended.value.end } : ended;
  }

  /** `close`, answering what ended and which process it was (`Ended`): what `sessionEnds.ts` records. */
  async closeOne(owner: number, id: unknown): Promise<TerminalResult<Ended>> {
    const entry = this.owned(owner, id);
    if (entry === undefined) return { ok: false, error: "no such terminal" };
    return { ok: true, value: await this.ended(entry) };
  }

  private async ended(entry: Running): Promise<Ended> {
    const { end, proof } = await this.endProved(entry);
    return { owner: entry.owner, spec: entry.info.spec, end, ...(proof === undefined ? {} : { proof }) };
  }

  private async end(entry: Running): Promise<TerminalEnd> {
    return (await this.endProved(entry)).end;
  }

  private async endProved(entry: Running): Promise<{ end: TerminalEnd; proof?: EndProof }> {
    // Read through from now on: a program that writes as it handles its hangup (`make`'s
    // "*** Hangup", a cleanup message) would otherwise block on a full buffer nobody will
    // acknowledge — the renderer stopped listening when it asked for the end — and never exit.
    entry.draining = true;
    this.unpause(entry);
    if (entry.end === undefined) return { end: await this.endHost(entry) };
    try {
      entry.pty.kill();
    } catch {
      // Already gone.
    }
    let result: { code: number | null; output: string };
    try {
      result = await this.environment.run(entry.end.file, entry.end.args, END_TIMEOUT_MS);
    } catch (e) {
      result = { code: null, output: e instanceof Error ? e.message : String(e) };
    }
    if (result.code === 0) {
      // Only a confirmed end proves its process gone; an unconfirmed one proves nothing.
      const proof = parseEndProof(result.output);
      return { end: { target: "container", confirmed: true, detail: "the program in the container ended" }, ...(proof === undefined ? {} : { proof }) };
    }
    const said = withoutProof(result.output);
    return {
      end: {
        target: "container",
        confirmed: false,
        detail: `could not confirm the program in the container ended (${result.code === null ? "the end command did not finish" : `exit ${result.code}`}${said ? `: ${said}` : ""}); it may still be running`,
      },
    };
  }

  /** A host program: hangup, then TERM, then KILL (`HOST_END_MS`), confirmed by its exit. */
  private async endHost(entry: Running): Promise<TerminalEnd> {
    let gone = false;
    void entry.exited.then(() => (gone = true));
    const signal = (sig: string): void => {
      try {
        if (!gone) entry.pty.kill(sig);
      } catch {
        // Already gone.
      }
    };
    const wait = (ms: number): Promise<boolean> =>
      Promise.race([
        entry.exited.then(() => true),
        new Promise<boolean>((resolve) => setTimeout(() => resolve(false), ms).unref?.()),
      ]);
    signal("SIGHUP");
    if (await wait(HOST_END_MS.term)) return { target: "host", confirmed: true, detail: "the program ended" };
    signal("SIGTERM");
    if (await wait(HOST_END_MS.kill - HOST_END_MS.term)) return { target: "host", confirmed: true, detail: "the program ended" };
    signal("SIGKILL");
    if (await wait(HOST_END_MS.giveUp - HOST_END_MS.kill)) return { target: "host", confirmed: true, detail: "the program ended (killed)" };
    return { target: "host", confirmed: false, detail: `the program had not exited ${HOST_END_MS.giveUp / 1000} s after a hangup, TERM and KILL; it may still be running` };
  }

  /**
   * End every terminal `owner` runs (its window closed or reloaded), or every terminal, headless runs
   * included (the app quits). Each is disowned at once — nothing more is sent to a window that is
   * going — and the answer resolves once every end has answered, with what each ended
   * (`sessionEnds.ts` records the sessions among them). Its one caller is `TerminalExits.exit`. A
   * headless run belongs to no window, so no window's close ends it.
   */
  closeAll(owner?: number): Promise<Ended[]> {
    const ends: Promise<Ended>[] = [];
    for (const entry of [...this.running.values()]) {
      if (owner !== undefined && entry.owner !== owner) continue;
      if (entry.timer !== undefined) clearTimeout(entry.timer);
      entry.disowned = true;
      this.running.delete(entry.info.id);
      ends.push(this.ended(entry));
    }
    if (owner === undefined) this.issued.clear();
    else this.issued.delete(owner);
    return Promise.all(ends);
  }

  /** The terminals `owner` runs (never a headless run). */
  list(owner: number): TerminalInfo[] {
    return [...this.running.values()].filter((e) => e.owner === owner).map((e) => e.info);
  }

  /**
   * The Claude sessions running in `owner`'s terminals, or in every window's: the terminals whose spec
   * names a session (never a shell, never a headless run). What closing a window or quitting asks
   * about (`closeQuestion`).
   */
  sessions(owner?: number): TerminalSpec[] {
    return [...this.running.values()]
      .filter((e) => e.owner !== undefined && (owner === undefined || e.owner === owner) && e.info.spec.sessionUuid !== undefined)
      .map((e) => e.info.spec);
  }

  /**
   * What runs in the foreground of `owner`'s terminal `id`: a program's name, or `null` when the shell
   * itself is (idle at its prompt) — what a shell's × asks about (the integrated terminal design,
   * "Ending a working session is never one click"). A host terminal's is node-pty's `process`, compared
   * with the program the PTY started; a container one's is asked inside the container
   * (`FOREGROUND_SCRIPT`), since the PTY's own foreground there is the docker client. An error when it
   * could not be told.
   */
  async foreground(owner: number, id: unknown): Promise<TerminalResult<string | null>> {
    const entry = this.owned(owner, id);
    if (entry === undefined) return { ok: false, error: "no such terminal" };
    if (entry.foreground === undefined) {
      const name = processName(entry.pty.process);
      if (name === undefined) return { ok: false, error: "the terminal's foreground process could not be read" };
      return { ok: true, value: name === processName(entry.file) ? null : name };
    }
    let result: { code: number | null; output: string };
    try {
      result = await this.environment.run(entry.foreground.file, entry.foreground.args, FOREGROUND_TIMEOUT_MS);
    } catch (e) {
      result = { code: null, output: e instanceof Error ? e.message : String(e) };
    }
    if (result.code !== 0) return { ok: false, error: `could not ask the container what runs (${result.output || `exit ${result.code ?? "none"}`})` };
    const name = result.output.trim().split("\n").pop()?.trim() ?? "";
    return { ok: true, value: name === "" ? null : name };
  }
}

/** A process's name as a person reads it: its last path part, without a login shell's leading `-`. */
export function processName(path: string | undefined): string | undefined {
  const base = path?.trim().split("/").pop()?.replace(/^-/, "");
  return base === undefined || base === "" ? undefined : base;
}
