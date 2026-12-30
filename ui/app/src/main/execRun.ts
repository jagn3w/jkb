//! Running an approved run request (the Executions design), in main: the renderer names a request
//! id, and everything else is here — read the request, recompute its tree pin with the host's own
//! jkb (which runs the hooks-off git audit first), move it to running with `exec.begin`, build the
//! terminal spec, run it ONCE headless (a PTY no window owns or sees), and stream what it prints to
//! the request's topic and a log until it ends.
//
// Plain Node (no Electron), so it is tested against a stand-in daemon and a stand-in `jkb exec pin`.
// Everything outside it is injected for the same reason.
//
// What the operator approves is exactly what runs. So the renderer sends only an id: main reads the
// argv, directory and target from the record, and a window cannot turn an approval into a different
// program. The pin is recomputed by the HOST jkb at an absolute path (`HOST_JKB_IN_HOME`, the binary
// scripts/setup.sh installs and the daemon service runs) — never one found on a PATH, and never the
// container's. `exec.begin`'s compare-and-set decides the rest: a pin that differs refuses the
// request (`tree_changed`) — unless Run re-pins it onto a clean checkout of the verified base its
// preview showed (`pinChange`) — an expiry that came due expires it, and a request already begun —
// from this window, another, or another runner — is not begun again. The per-id gate here only
// stops this app asking twice.
//
// Accepted gaps, stated by the design (decided with the operator, 2026-10-16): the run happens in
// place, so files git ignores (`target/`, `node_modules/`) are outside the pin, and a file the
// container changes between the pin check and the moment the run reads it is not caught. No private
// host copy of the tree is made.

import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { accessSync, closeSync, constants, fstatSync, lstatSync, mkdirSync, openSync, readFileSync, readlinkSync, readSync, statSync, writeSync } from "node:fs";
import { uptime } from "node:os";
import { basename, dirname, join } from "node:path";

import {
  EXEC_CHAIN_STEP_GAP_MS,
  EXEC_DIFF_MAX_BYTES,
  EXEC_MAX_CHUNK_BYTES,
  EXEC_MAX_TAIL_BYTES,
  EXEC_MAX_TIMEOUT_MS,
  decodeExecBegun,
  decodeExecChain,
  decodeExecRequest,
  decodeExecRequests,
  escapeArg,
  execChainId,
  execId,
  isLanding,
  parseBaseOutput,
  parseDiffOutput,
  parseRunnerName,
  previewVerdict,
  runnerName,
  samePin,
  TREE_CHANGED,
  type ApiError,
  type BaseAnswer,
  type DiffAnswer,
  type ExecChainView,
  type ExecPin,
  type ExecView,
  type FileSidesAnswer,
  type OpRequest,
  type OpResponse,
  type Outcome,
} from "@jkb/core";

import type {
  ExecBaseAsked,
  ExecChainBaseAsked,
  ExecChainPreview,
  ExecChainRecheck,
  ExecLog,
  ExecPinCheck,
  ExecPreview,
  ExecRecheck,
  ExecRepin,
  ExecRunResult,
  ExecStarted,
  ExecStepPreview,
  PreviewBase,
  ProgramFile,
} from "../shared/bridge";
import { containerPathOf, hostPathOf, parseSpec, type TerminalResult, type TerminalRoots, type TerminalSpec } from "../shared/terminal";
import type { RunFile } from "./update";
import { dockerSearchPath, PATH_KEEP_IN_HOME, type OnceHandle, type OnceRun } from "./terminals";

/** The host jkb main trusts for the pin, under the ACCOUNT's home: what scripts/setup.sh installs. */
export const HOST_JKB_IN_HOME = ".cargo/bin/jkb";

/** Where a run's full output goes, under the account's home: `exec-<n>.log`. */
export const EXEC_LOG_DIR_IN_HOME = ".jkb/logs/exec";

/** How long the headless spawn may take before the run is ended as interrupted. */
export const OPEN_DEADLINE_MS = 30_000;

/** How long a timed-out host program's group gets after SIGTERM before SIGKILL. */
export const KILL_GRACE_MS = 10_000;

/** How much output waits for an unreachable daemon before the stream goes to the log only. */
export const STREAM_BUFFER_BYTES = 4 * 1024 * 1024;

/** How long an `exec.begin` whose answer was lost is waited on before the click is answered. */
export const UNKNOWN_BEGIN_WAIT_MS = 60_000;

/** How long `jkb exec pin` may take: a walk and a blake3 of the work tree. */
export const PIN_TIMEOUT_MS = 2 * 60_000;

/** How long `jkb exec base` may take: one `git ls-remote` over the network. */
export const BASE_TIMEOUT_MS = 30_000;

/**
 * How long the review's live base ask is waited for (the Executions design, "Asking the remote never
 * holds Run"): past it, the offline base stands, labelled not verified.
 */
export const BASE_LIVE_DEADLINE_MS = 10_000;

/** How much longer than the deadline the live ask's process is let run before it is stopped. */
const BASE_LIVE_KILL_AFTER_MS = 2_000;

/** How `jkb exec base` is asked: `offline` asks nothing of the network; `timeoutMs` stops the process. */
export interface BaseOptions {
  readonly offline?: boolean;
  readonly timeoutMs?: number;
}

/** Why Run waits when no diff could be shown for a request in a repository. */
export function noDiffProblem(diff: DiffAnswer | undefined): string {
  const why =
    diff === undefined
      ? "this app cannot compute a diff"
      : diff.state === "error" || diff.state === "refused"
        ? diff.message
        : "the directory is no longer in a repository";
  return `No diff could be shown, so Run waits until one can: ${why}`;
}

/** How many previews run at once (a preview pins twice, asks the remote and diffs a whole tree). */
export const PREVIEWS_AT_ONCE = 2;
/** How many requests' latest preview nonces are kept; the oldest go first. */
export const PREVIEWS_KEPT = 500;
/** How many finished previews are kept for *Review & run* to open on: the newest requests'. */
export const PREFETCHED_KEPT = 20;

/** A request's number, which orders requests by when they were made: `exec-<n>`. */
export function execNumber(id: string): number {
  return Number(id.slice("exec-".length));
}

/**
 * How long an approved chain's next step may take to begin before jkb stops the chain
 * (`jkb_core::exec::chain::CHAIN_STEP_GAP_MS`, generated into `@jkb/core`).
 */
export const CHAIN_STEP_GAP_MS = EXEC_CHAIN_STEP_GAP_MS;

/**
 * How much of that gap the sequencer leaves unused: a step whose preparation runs past the gap less
 * this is not begun, so it can never begin in the instant jkb stops its chain.
 */
export const CHAIN_GAP_MARGIN_MS = 30_000;

/** A counting semaphore: `acquire` waits, first come first served, while `limit` are held. */
export class Semaphore {
  private held = 0;
  private readonly waiting: (() => void)[] = [];

  constructor(private readonly limit: number) {}

  acquire(): Promise<void> {
    if (this.held < this.limit) {
      this.held++;
      return Promise.resolve();
    }
    return new Promise((resolve) => this.waiting.push(resolve));
  }

  release(): void {
    const next = this.waiting.shift();
    if (next !== undefined) next();
    else this.held--;
  }
}

/** What `jkb exec pin --json` answered. */
export type PinAnswer =
  | { readonly kind: "pinned"; readonly pin: ExecPin | null; readonly dir?: string }
  | { readonly kind: "refused"; readonly reason: string; readonly message: string }
  | { readonly kind: "error"; readonly message: string };

/**
 * `jkb exec pin --json`'s output: one object, `{dir, pin, …}` when it pinned (exit 0), or `{dir,
 * refused: {reason, message}}` when it could not (exit 1). Anything else — no object, an exit with no
 * refusal — is an error the runner reports without refusing the request.
 */
export function parsePinOutput(code: number | null, stdout: string, stderr: string): PinAnswer {
  const line = stdout.trim().split("\n").pop() ?? "";
  let parsed: unknown;
  try {
    parsed = JSON.parse(line);
  } catch {
    parsed = undefined;
  }
  const o = parsed as { dir?: unknown; pin?: unknown; refused?: { reason?: unknown; message?: unknown } } | undefined;
  if (typeof o === "object" && o !== null) {
    const r = o.refused;
    if (typeof r === "object" && r !== null && typeof r.reason === "string") {
      return { kind: "refused", reason: r.reason, message: typeof r.message === "string" ? r.message : "" };
    }
    const p = o.pin as { head?: unknown; changes?: unknown } | null | undefined;
    const dir = typeof o.dir === "string" ? { dir: o.dir } : {};
    if (code === 0 && p === null) return { kind: "pinned", pin: null, ...dir };
    if (code === 0 && typeof p === "object" && p !== null && typeof p.head === "string" && typeof p.changes === "string") {
      return { kind: "pinned", pin: { head: p.head, changes: p.changes }, ...dir };
    }
  }
  const why = stderr.trim().split("\n").slice(-6).join("\n");
  return { kind: "error", message: `jkb exec pin ${code === null ? "did not finish" : `failed (exit ${code})`}${why ? `: ${why}` : ""}` };
}

/**
 * What every host run starts through, so the directory it runs in is the one that was pinned, and
 * not whatever a path names by the time the terminal opens. The container writes under the repos
 * mount: between the pin and the spawn it can replace the directory, or a component of its path,
 * with a link anywhere on the host, and a spawn's `cwd` would follow it. So `$1` (the directory) is
 * entered with `cd -P`, and `$2` — its inode, taken on the host when it was resolved and pinned — must
 * be the inode of the directory entered, or nothing runs: one line, `launcherRefusal($3)`, and exit
 * `LAUNCHER_REFUSED`. `$3` is a nonce main makes per run, so a program's own output cannot pass for
 * the launcher's refusal. Only then is the program exec'd, so its PID and process group are the
 * launcher's.
 *
 * The program it is handed never starts with `-` (`launchProgram`): `exec` in macOS's `/bin/sh`
 * (bash 3.2) reads `-a NAME` as an option and runs the word after it from PATH instead. Every tool
 * it runs is named absolutely (`/bin/ls`, as RUN_SH_PATH's rule wants: never the app's PATH);
 * everything else is a builtin. The inode is read with `ls -di`, which every POSIX `ls` has; main
 * also compares the device before the spawn.
 */
export const HOST_LAUNCHER = [
  'd=$1 want=$2 nonce=$3; shift 3',
  'refuse() { printf \'jkb: refusing to run [%s]: %s\\n\' "$nonce" "$1" >&2; exit 125; }',
  'cd -P -- "$d" 2>/dev/null || refuse "cannot enter $d"',
  'i=$(/bin/ls -di .) || refuse "cannot read the inode of $d"',
  'i=${i#"${i%%[! ]*}"}; i=${i%% *}',
  '[ "$i" = "$want" ] || refuse "$d is not the directory that was pinned"',
  'exec "$@"',
].join("\n");

/** The launcher's exit status when it refuses. */
export const LAUNCHER_REFUSED = 125;

/** How the launcher's refusal line starts, for the run's nonce. */
export function launcherRefusal(nonce: string): string {
  return `jkb: refusing to run [${nonce}]:`;
}

/**
 * The program as the launcher execs it: an absolute path as it is; a relative one as `./<path>`, so
 * it is found from the directory the launcher verified and never starts with `-`.
 */
export function launchProgram(file: string): string {
  return file.startsWith("/") ? file : `./${file}`;
}

/** A directory's identity on the host: device and inode, as decimal strings. */
export interface DirIdentity {
  readonly dev: string;
  readonly ino: string;
}

function sameIdentity(a: DirIdentity | undefined, b: DirIdentity | undefined): boolean {
  return a !== undefined && b !== undefined && a.dev === b.dev && a.ino === b.ino;
}

/** Why a single-request path does not take chain step `v`: it is reviewed and run as its chain. */
export function chainStepError(v: Pick<ExecView, "id" | "chain" | "chain_pos">): string {
  return `${v.id} is step ${v.chain_pos ?? "?"} of ${v.chain ?? "a chain"}: review and run the chain`;
}

/** The `exec.refuse` reason a pin refusal becomes: an unpinnable tree is a pin the host cannot reproduce. */
export function refuseReasonFor(pinReason: string): string {
  return pinReason === "dir_gone" || pinReason === "audit_refused" ? pinReason : "tree_changed";
}


/** What the runner reaches outside itself. */
export interface ExecRunnerDeps {
  /** One op of `jkb serve`'s set, as the operator (main's client). */
  op(request: OpRequest): Promise<Outcome<OpResponse>>;
  /** `jkb exec pin --dir <hostDir> --json` by the host jkb. */
  pin(hostDir: string): Promise<PinAnswer>;
  /**
   * `jkb exec base --dir <hostDir> --json` by the host jkb: the base verified on the host (`git
   * ls-remote` on the audited remote URL, else the clean clone). Absent: every preview says the base
   * is unverified. `offline` (every preview): nothing is asked of the network — background work must
   * never prompt, and Run must never wait on it — so only the clean clone's `origin/main` can
   * answer. Without it: the review's live ask (`ExecRunner.askBase`), waited for only until a
   * deadline.
   */
  base?(hostDir: string, options?: BaseOptions): Promise<BaseAnswer>;
  /**
   * `jkb exec diff --dir <hostDir> --base <sha> [--program <path>] --json` by the host jkb. Absent:
   * no diff is shown.
   */
  diff?(hostDir: string, base: string, program?: string): Promise<DiffAnswer>;
  /** The program file at `path`, read without following a link (`readProgramFile`). */
  readProgram?(path: string): ProgramFile;
  /**
   * `jkb exec pin --dir <hostDir> --commit <sha> --objects-from <clone> --json` by the host jkb: the
   * pin of a clean checkout of `sha`, which a chain's `base` step is approved with. Absent: no `base`
   * step can be approved.
   */
  pinCommit?(hostDir: string, sha: string): Promise<PinAnswer>;
  /**
   * File `path` (absolute, under `hostDir`'s repository) as commit `sha` has it, by the Code tab's
   * reader (`jkb code file --base`): a `base` step's program, read from the commit it will run on and
   * not from the disk. Absent: no program file is shown for a `base` step.
   */
  fileAt?(hostDir: string, path: string, sha: string): Promise<FileSidesAnswer>;
  readonly roots: TerminalRoots;
  isDirectory(path: string): boolean;
  /**
   * `path` with every link and `..` resolved, or `undefined` when it does not exist — the OS's own
   * answer (`realpathSync.native`), so its spelling is the one `jkb exec pin` and `pwd -P` give.
   */
  realpath(path: string): string | undefined;
  /** What `path` names now, links followed: its device and inode; `undefined` when it does not exist. */
  identity(path: string): DirIdentity | undefined;
  /** A bare program name, found by run.sh's search (path-keep, then its fixed PATH); or `undefined`. */
  findHostProgram(name: string): string | undefined;
  /** The docker client, as a container terminal finds it, or `undefined`. */
  docker(): string | undefined;
  /**
   * Run `spec` headless, once (`TerminalHost.runHeadless`): a PTY no window owns, whose output only
   * `run` hears. Calls `run.onOpen` or `run.onFail`.
   */
  runHeadless(spec: TerminalSpec, run: OnceRun): void;
  processAlive(pid: number): boolean;
  /** This process, and the boot it runs in: its runner name, and how a stale one is recognised. */
  readonly pid: number;
  readonly boot: string;
  /** The account's home: the log directory is under it. */
  readonly home: string;
  log(message: string): void;
  /** Overrides for the tests. */
  readonly timing?: {
    readonly openDeadlineMs?: number;
    readonly killGraceMs?: number;
    readonly retryMs?: number;
    readonly maxRetryMs?: number;
    readonly bufferBytes?: number;
    readonly unknownWaitMs?: number;
    /** The live base ask's deadline (`BASE_LIVE_DEADLINE_MS`). */
    readonly baseDeadlineMs?: number;
    /** A chain's step gap (`CHAIN_STEP_GAP_MS`), and the margin the sequencer leaves of it. */
    readonly chainGapMs?: number;
    readonly chainGapMarginMs?: number;
  };
}

function transient(e: ApiError): boolean {
  return e.code === "unavailable" || e.code === "busy";
}

const sleep = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

/** A request resolved before its tree is pinned: its directories, its program and its spec. */
interface Resolved {
  readonly request: ExecView;
  readonly hostDir: string;
  /** `hostDir`'s identity when it was resolved, which the pin and the launch are held to. */
  readonly identity: DirIdentity;
  /** The host program as the operator is shown it: an absolute path (a host run only). */
  readonly program?: string;
  /** The launcher's refusal nonce for this run (a host run only). */
  readonly nonce?: string;
  readonly containerDir?: string;
  readonly spec: TerminalSpec;
}

/** What the run sequence worked out before `exec.begin`: everything Run needs, and what preview shows. */
interface Prepared extends Resolved {
  readonly pin: PinAnswer;
}

/**
 * A preparation that stopped: the request is refused for `refuse`, or nothing is refused and `error`
 * is said. `step`: the request is a chain's step, which no single-request path handles.
 */
type Stopped = { readonly refuse?: string; readonly error: string; readonly request?: ExecView; readonly partial?: Partial<Prepared>; readonly step?: true };

/** What `prepare` found: everything Run needs, or why it stopped. */
type Preparation = { readonly ok: true; readonly value: Prepared } | { readonly ok: false; readonly stopped: Stopped };

/** What resolving found, before the pin. */
type Resolution = { readonly ok: true; readonly value: Resolved } | { readonly ok: false; readonly stopped: Stopped };

/** A refusal: the `exec.refuse` reason, and why, in the operator's words. */
interface Refusal {
  readonly reason: string;
  readonly why: string;
}

/**
 * Whether request `p` names must be refused because `prepare` stopped with a reason: the one rule
 * Run and the preview both read (`ExecRunner.run`, `ExecRunner.previewNow`), so neither can refuse
 * what the other would let through — the directory is gone or outside the mount (`dir_gone`), the
 * host jkb's audit refused the repository (`audit_refused`), or the tree cannot be pinned or the
 * directory moved while it was pinned (`tree_changed`). A pin taken that is not the request's is
 * `pinChange`'s to decide, which both read too. A fault refuses nothing: a pin the host jkb could
 * not answer, a daemon that did not answer, a request no longer pending, a landing, a program not
 * found.
 */
function refusalFor(p: Preparation): Refusal | undefined {
  if (!p.ok) return p.stopped.refuse === undefined ? undefined : { reason: p.stopped.refuse, why: p.stopped.error };
  return undefined;
}

/**
 * The base a changed tree is weighed against (`pinChange`): the answer in hand, and whether it settles
 * the tree (`live`): the review's live ask answered, verified or `unverified` (then there is no base to
 * re-pin onto, and the label rule refuses). Not live: the clean clone's answer read offline, by the
 * prefetch or a preview before the review asked — or by a live ask that could not reach the remote,
 * whose verified clean-clone answer stands in for it (`unreached`, the reason it gave). Only those
 * wait, since the clean clone may only be behind the remote.
 */
export interface PinChangeBase {
  readonly answer: BaseAnswer | undefined;
  readonly live: boolean;
  /** The live ask was made, and the remote could not be reached: why. */
  readonly unreached?: string;
}

/**
 * What a pin taken now that is not the request's means (`pinChange`):
 * - `rebased`: the tree is exactly a clean checkout of the verified base: Run re-pins it (`repin`);
 * - `refuse`: it is not, and nothing will make it so (`why`, in the operator's words);
 * - `await_live`: its `HEAD` label moved, and the offline base does not settle it — the clean clone
 *   may only be behind the remote — so it waits, refusing nothing, until the live ask answers.
 */
export type PinChange =
  | { readonly kind: "match" }
  | { readonly kind: "rebased"; readonly repin: ExecRepin }
  | { readonly kind: "refuse"; readonly why: string }
  | { readonly kind: "await_live"; readonly why: string };

/** Why a changed tree is refused: what it is not, and what would have survived. */
export function treeChangedWhy(labelMoved: boolean): string {
  const why = labelMoved
    ? "the tree changed since the request, and it is not a clean checkout of the verified base"
    : "the tree changed since the request, and its HEAD did not move, so no pull or checkout explains it";
  return `${why} (a clean checkout of the verified base is the one tree change a request survives, as after a pull of the default branch)`;
}

/**
 * The commit request `request`'s changed tree (`now`) could be re-pinned onto, before the host is
 * asked to pin a clean checkout of it: the verified base, when the tree's `HEAD` label is that
 * commit (a clean checkout's label is its commit, so this filter is free) and the request is a
 * standalone one filed with a pin. `undefined` when none can be.
 */
export function repinCandidate(request: ExecView, now: ExecPin | null, base: PinChangeBase): string | undefined {
  if (request.chain !== undefined || request.pin === undefined || now === null) return undefined;
  const a = base.answer;
  return a?.state === "verified" && a.sha === now.head ? a.sha : undefined;
}

/**
 * The one rule for a request whose tree pins now to `now`: the preview, the live base ask and Run all
 * read it. `commit` is `jkb exec pin --commit <repinCandidate>`'s answer — the pin of a clean checkout
 * of the verified base — asked only when there is a candidate. The tree survives only when it is
 * EXACTLY that checkout, head and changes: a clean checkout of a verified commit holds no
 * container-written byte the pin covers, so the run executes strictly less unreviewed code than the
 * filed one. Never on the `HEAD` label alone: the label only says when to refuse (unmoved: at once;
 * moved: once the remote has answered), never that a run may go ahead, so a container that forges it
 * can only delay its own refusal. A fault (the checkout could not be pinned) refuses nothing.
 */
export function pinChange(request: ExecView, now: ExecPin | null, base: PinChangeBase, commit: PinAnswer | undefined): PinChange {
  if (samePin(now, request.pin)) return { kind: "match" };
  const sha = repinCandidate(request, now, base);
  if (sha !== undefined && now !== null && request.pin !== undefined && base.answer?.state === "verified") {
    if (commit?.kind === "pinned" && samePin(commit.pin, now)) {
      return { kind: "rebased", repin: { base: sha, source: base.answer.source, filedPin: request.pin, pin: now } };
    }
    if (commit === undefined || commit.kind !== "pinned") {
      const why = commit === undefined ? "this app cannot pin a clean checkout of it" : commit.message;
      return { kind: "await_live", why: `The tree changed since the request, and whether it is a clean checkout of the verified base ${sha.slice(0, 12)} could not be checked: ${why}. Nothing runs, and nothing is refused.` };
    }
  }
  if (now === null || request.pin === undefined) {
    return { kind: "refuse", why: `${now === null ? "the directory is no longer in a repository" : "the directory is in a repository now, and was in none"}, so it is not the tree the request was filed from` };
  }
  if (now.head === request.pin.head) return { kind: "refuse", why: treeChangedWhy(false) };
  if (!base.live && sha === undefined) {
    const moved = `The tree changed since the request: its HEAD moved to ${now.head.slice(0, 12)}, which is not the base this machine's clean clone knows.`;
    return {
      kind: "await_live",
      why:
        base.unreached === undefined
          ? `${moved} Opening the review asks the remote whether it is the verified base, and until then nothing runs and nothing is refused.`
          : `${moved} The remote was asked whether it is the verified base, and could not be reached (${base.unreached}), so nothing runs and nothing is refused yet. Check again asks the remote once more; Decline refuses it now.`,
    };
  }
  return { kind: "refuse", why: treeChangedWhy(true) };
}

/** A finished preview main keeps, for *Review & run* to open on before anything is recomputed. */
interface Kept {
  readonly preview: ExecPreview;
  /**
   * The pin of the tree the preview showed: the diff's, or the first pin's when there was no diff.
   * A re-check holds only while the tree still pins to it.
   */
  readonly shownPin: ExecPin | null | undefined;
  /**
   * The base answer the diff was taken against (`diff.against` is its commit, or the request's
   * `HEAD` label when it is unverified): the clean clone's, or a live answer that moved it. What the
   * live ask falls back on, and compares the remote's tip with. Absent when there was no diff to take.
   */
  readonly diffBase?: BaseAnswer;
  /** The preview re-pins the request (`pinChange`'s `rebased`): `shownPin` is its pin. */
  readonly repin?: ExecRepin;
  /**
   * The tree changed and the offline base did not settle it (`pinChange`'s `await_live`): the live
   * base ask classifies it again, against the remote's answer.
   */
  readonly awaitLive?: true;
}

/**
 * How a preview finds its base: `offline` — the clean clone's, never the network, shown as not yet
 * asked (every preview: Run never waits on the network) — or given, by the live ask that found the
 * base moved: the commit to diff against (`answer`) and what the review says of it (`shown`).
 */
type BaseAsk = "offline" | { readonly answer: BaseAnswer; readonly shown: PreviewBase };

/** Why the live ask gave no base: it did not answer within the deadline. */
export function noAnswerWithin(ms: number): string {
  return `the remote did not answer within ${Math.round(ms / 1000)} seconds`;
}

/**
 * What the review takes from a live base ask, the diff on screen having been taken against
 * `diffBase`: the commit to diff against (`answer`) and what is said of it (`shown`).
 * - The remote's own tip (`ls-remote`): that.
 * - The clean clone's, read because the remote could not be reached: `unreached`, with its error.
 * - Anything short of a verified commit — no answer in time (`{ why }`), the ask failing, or an
 *   `unverified` answer however fast — never replaces a verified `diffBase`: the diff on screen
 *   stands, `unreached`, and nothing is recomputed. Taking such an answer would diff against the
 *   request's own `HEAD` label, which the container can move.
 * - With no verified `diffBase` (no clean clone), there is no fetch time to show either way, so a
 *   timeout and a failure both read as `unverified`, and the diff against the `HEAD` label stands.
 */
export function liveBaseShown(live: BaseAnswer | { readonly why: string }, diffBase: BaseAnswer): { readonly answer: BaseAnswer; readonly shown: PreviewBase } {
  if ("state" in live && live.state === "verified") {
    if (live.source === "ls-remote") return { answer: live, shown: live };
    return { answer: live, shown: { state: "unreached", why: live.remoteError ?? "the remote could not be asked", offline: live } };
  }
  const why = !("state" in live) ? live.why : live.state === "unverified" ? live.message : "the directory is no longer in a repository";
  if (diffBase.state === "verified") return { answer: diffBase, shown: { state: "unreached", why, offline: diffBase } };
  return { answer: diffBase, shown: { state: "unverified", message: why } };
}

/** `p`, or `undefined` once `ms` have passed — the timer stopped as soon as `p` settles. */
function within<T>(p: Promise<T>, ms: number): Promise<T | undefined> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => resolve(undefined), ms);
    p.then(
      (v) => {
        clearTimeout(timer);
        resolve(v);
      },
      (e: unknown) => {
        clearTimeout(timer);
        reject(e instanceof Error ? e : new Error(String(e)));
      },
    );
  });
}

/** A finished chain preview main keeps, for its review to open on and for Run to approve. */
interface KeptChain {
  readonly preview: ExecChainPreview;
  /** Each `filed` step's preview as kept for its re-check, by position − 1; `undefined` for a `base` step. */
  readonly filed: readonly (Kept | undefined)[];
  /** The base the `base` steps were previewed against, before the live ask: what a re-check shows again. */
  readonly offline?: PreviewBase;
  /** Its place among the kept previews: its first step's number. */
  readonly order: number;
}

/** A chain step's turn in the sequencer: it started (and `ended` says how it ends), or the chain goes no further. */
type StepTurn =
  | { readonly kind: "started"; readonly started: ExecStarted; readonly ended: Promise<StepEnd> }
  | { readonly kind: "over"; readonly why: string };

/** What a chain's Run names: the preview's nonce, and each step's directory and host program as shown. */
interface ChainShown {
  readonly preview: string;
  readonly steps: readonly { readonly hostDir: string; readonly program?: string }[];
}

function chainShownOf(raw: unknown): ChainShown | undefined {
  const v = raw as { preview?: unknown; steps?: unknown } | null;
  if (typeof v !== "object" || v === null || typeof v.preview !== "string" || !Array.isArray(v.steps)) return undefined;
  const steps: { hostDir: string; program?: string }[] = [];
  for (const raw of v.steps as unknown[]) {
    const st = raw as { hostDir?: unknown; program?: unknown } | null;
    if (typeof st !== "object" || st === null || typeof st.hostDir !== "string" || (st.program !== undefined && typeof st.program !== "string")) return undefined;
    steps.push({ hostDir: st.hostDir, ...(st.program === undefined ? {} : { program: st.program as string }) });
  }
  return { preview: v.preview, steps };
}

/** A step's problem, as the chain says it. */
function stepProblem(pos: number, id: string, why: string): string {
  return `step ${pos} (${id}): ${why}`;
}

/** Whether a live base answer verifies the base: the remote's own answer, never the clean clone read because the remote did not answer. */
function liveVerified(a: BaseAnswer | { readonly why: string }): a is Extract<BaseAnswer, { readonly state: "verified" }> {
  return "state" in a && a.state === "verified" && a.remoteError === undefined;
}

/** Why a live base answer does not verify the base. */
function notVerifiedWhy(a: BaseAnswer | { readonly why: string }): string {
  if (!("state" in a)) return a.why;
  if (a.state === "verified") return a.remoteError ?? "the remote could not be asked";
  if (a.state === "unverified") return a.message;
  return "the directory is no longer in a repository";
}

/**
 * Why chain preview `p` cannot be approved, or `undefined` when it can: main's own rule, whatever
 * the window shows. Every step resolved, no problem, and every `base` step pinned to the base the
 * live ask verified.
 */
export function chainApprovalBlocked(p: ExecChainPreview): string | undefined {
  if (p.chain.state !== "pending") return `${p.chain.id} is ${p.chain.state}, not pending`;
  if (p.problem !== undefined) return p.problem;
  if (p.steps.length === 0 || p.steps.length !== p.chain.steps.length) return `${p.chain.id}'s steps were not all previewed`;
  const unresolved = p.steps.find((s) => s.hostDir === undefined);
  if (unresolved !== undefined) return stepProblem(unresolved.pos, unresolved.request.id, "its directory could not be resolved");
  const bases = p.steps.filter((s) => s.pinMode === "base");
  if (bases.length > 0 && (p.baseSha === undefined || bases.some((s) => s.basePin === undefined))) {
    return "a step runs on the verified base, and the base has not been verified yet";
  }
  return undefined;
}

/**
 * `kept` with its base as it was before the live ask: no verified base, no base pins and no program
 * read from it. A re-check keeps a chain's preview this way, so the base is asked live again before
 * Run can approve it.
 */
function baseUnasked(kept: KeptChain): KeptChain {
  const steps = kept.preview.steps.map((s): ExecStepPreview => {
    if (s.pinMode !== "base") return s;
    const { basePin: _pin, programFile: _file, ...rest } = s;
    return rest;
  });
  const { baseSha: _sha, base: _base, ...rest } = kept.preview;
  return { ...kept, preview: { ...rest, steps, ...(kept.offline === undefined ? {} : { base: kept.offline }) } };
}

/** A side of `jkb code file` as the review shows a program file read from a commit. */
function programFileFrom(path: string, side: FileSidesAnswer): ProgramFile | undefined {
  if (side.state !== "read" || side.old === undefined) return undefined;
  const old = side.old;
  switch (old.kind) {
    case "text":
      return { path, kind: "file", text: old.text, truncated: false, pinned: true };
    case "link":
      return { path, kind: "link", target: old.target, pinned: true };
    case "absent":
      return { path, kind: "absent", pinned: true };
    default:
      return { path, kind: "other", pinned: true };
  }
}

/** How a run ended, once its end was sent: what a chain's sequencer goes on from. */
interface StepEnd {
  readonly outcome: string;
  readonly exitStatus?: number;
}

/** A preview as `previewNow` computed it, before it is stamped with its nonce and time. */
type Computed = Kept;

/**
 * Whether two reads of a program file show the same thing (`pinned` aside: the diff says that). Only
 * what the queue shows is compared — a file's first `PROGRAM_SHOWN_BYTES` — and a file the pin covers
 * is covered whole by the tree check besides.
 */
function sameProgramFile(a: ProgramFile, b: ProgramFile): boolean {
  if (a.path !== b.path || a.kind !== b.kind) return false;
  if (a.kind === "file" && b.kind === "file") return a.text === b.text && a.truncated === b.truncated;
  if (a.kind === "link" && b.kind === "link") return a.target === b.target;
  return true;
}

export class ExecRunner {
  /** Requests this app has begun, or is between the click and `exec.begin` for. */
  private readonly taken = new Set<string>();
  /** The previews running now; the rest wait ([`PREVIEWS_AT_ONCE`]). */
  private readonly previews = new Semaphore(PREVIEWS_AT_ONCE);
  /**
   * Each request's latest preview, by its nonce: Run must name it, so a click can only run the
   * request whose preview is on screen, and only that preview — never another request's that a
   * window still showed for a frame, nor one replaced since by *Check again*. `window`: a window
   * has asked about the request (a preview, a re-check, or the prefetched preview handed to it), so
   * no prefetch may issue it a nonce again — that would refuse the preview on its screen.
   */
  private readonly previewed = new Map<string, { readonly nonce: string; readonly window: boolean }>();
  /** Finished previews, by request: the newest [`PREFETCHED_KEPT`] requests' latest. */
  private readonly kept = new Map<string, Kept>();
  /**
   * The re-pin each request's latest preview showed, by its nonce: what Run begins a changed tree on.
   * Kept apart from `kept`, which drops all but the newest requests' previews, so an older request's
   * re-pin is never lost to newer ones; bounded as `previewed` is.
   */
  private readonly repins = new Map<string, { readonly nonce: string; readonly repin: ExecRepin }>();
  /** Finished chain previews, by chain: each counts as one of [`PREFETCHED_KEPT`] with `kept`. */
  private readonly keptChains = new Map<string, KeptChain>();
  /** The prefetches running now, by request: *Review & run* waits on one rather than starting another. */
  private readonly prefetching = new Map<string, Promise<void>>();
  /** Requests that left `pending`: a preview finishing after that is not kept. */
  private readonly left = new Set<string>();
  readonly runner: string;

  constructor(private readonly deps: ExecRunnerDeps) {
    this.runner = runnerName(deps.pid, deps.boot);
  }

  private get timing(): Required<NonNullable<ExecRunnerDeps["timing"]>> {
    const t = this.deps.timing ?? {};
    return {
      openDeadlineMs: t.openDeadlineMs ?? OPEN_DEADLINE_MS,
      killGraceMs: t.killGraceMs ?? KILL_GRACE_MS,
      retryMs: t.retryMs ?? 250,
      maxRetryMs: t.maxRetryMs ?? 5_000,
      bufferBytes: t.bufferBytes ?? STREAM_BUFFER_BYTES,
      unknownWaitMs: t.unknownWaitMs ?? UNKNOWN_BEGIN_WAIT_MS,
      baseDeadlineMs: t.baseDeadlineMs ?? BASE_LIVE_DEADLINE_MS,
      chainGapMs: t.chainGapMs ?? CHAIN_STEP_GAP_MS,
      chainGapMarginMs: t.chainGapMarginMs ?? CHAIN_GAP_MARGIN_MS,
    };
  }

  private async status(id: string): Promise<Outcome<ExecView>> {
    const r = await this.deps.op({ op: "exec.status", id });
    return r.ok ? decodeExecRequest(r.value) : r;
  }

  /**
   * The request, its directories, its spec and its pin now — or why Run cannot start. Every
   * single-request path comes through here (preview, prefetch, re-check, the pin check, Run), so a
   * chain's step is stopped here, once, with no refusal: it is reviewed and run as its chain.
   */
  private async prepare(id: string): Promise<Preparation> {
    const stop = (s: Stopped): Preparation => ({ ok: false, stopped: s });
    const read = await this.status(id);
    if (!read.ok) return stop({ error: `could not read ${id}: ${read.error.message}` });
    const request = read.value;
    if (request.chain !== undefined) {
      return stop({ error: chainStepError(request), request, step: true });
    }
    if (request.state !== "pending") return stop({ error: `${id} is ${request.state}, not pending`, request });
    // A landing is the dev container's land runner's to run, never Run's: it carries no pin, so
    // every path past here (a pin, a diff, a directory) would only ever report it changed. Every
    // preview, prefetch and Run comes through here, even one reaching a landing by id.
    if (isLanding(request)) return stop({ error: `${id} is a landing: the dev container's land runner runs it, not Run`, request });
    return this.pinResolved(this.resolve(request));
  }

  /** Chain step `view`, resolved and pinned now: what its turn in the sequencer, or its filed preview, needs. */
  private async prepareStep(view: ExecView): Promise<Preparation> {
    const r = this.resolveStep(view);
    return r.ok ? this.pinResolved(r) : r;
  }

  /** Chain step `view`, resolved but not pinned: a `base` step's preview, which has no live pin. */
  private resolveStep(view: ExecView): Resolution {
    if (view.state !== "pending") return { ok: false, stopped: { error: `${view.id} is ${view.state}, not pending`, request: view } };
    if (isLanding(view)) return { ok: false, stopped: { error: `${view.id} is a landing`, request: view } };
    return this.resolve(view);
  }

  /** `r`'s tree pinned, its directory held to the one resolved. */
  private async pinResolved(r: Resolution): Promise<Preparation> {
    if (!r.ok) return r;
    const stop = (s: Stopped): Preparation => ({ ok: false, stopped: s });
    const { request, hostDir, identity } = r.value;
    const pin = await this.deps.pin(hostDir);
    const prepared: Prepared = { ...r.value, pin };
    if (pin.kind === "refused") {
      return stop({ refuse: refuseReasonFor(pin.reason), error: `the pin could not be recomputed (${pin.reason}): ${pin.message}`, request, partial: prepared });
    }
    if (pin.kind === "error") return stop({ error: pin.message, request, partial: prepared });
    // The pin's own canonical directory must be the one just resolved, and it must still be: a link
    // retargeted in between would pin one tree and run in another. Compared by identity, not by
    // spelling, so a case-insensitive file system's spelling is no false "moved".
    const now = this.deps.identity(hostDir);
    if (!sameIdentity(now, identity) || (pin.dir !== undefined && !sameIdentity(this.deps.identity(pin.dir), identity))) {
      return stop({ refuse: "tree_changed", error: `the directory moved while it was pinned (${hostDir}, then ${pin.dir})`, request, partial: prepared });
    }
    return { ok: true, value: prepared };
  }

  /** `request`'s directories, program and spec, resolved on the host: no pin yet. */
  private resolve(request: ExecView): Resolution {
    const id = request.id;
    const stop = (s: Stopped): Resolution => ({ ok: false, stopped: s });
    // The directory is RESOLVED before anything is decided about it. `hostPathOf` maps by path text,
    // and the container writes under the repos mount: a `..` in the request, or a link it planted
    // there, would otherwise carry a host run anywhere on the host while the preview showed a path
    // under the mount. A container-side directory must resolve under the host's real repos root;
    // the resolved path is what is shown, pinned and spawned.
    const { roots } = this.deps;
    const spelled = request.dir_side === "host" ? hostPathOf(request.dir, roots) ?? request.dir : hostPathOf(request.dir, roots);
    const hostDir = spelled === undefined ? undefined : this.deps.realpath(spelled);
    if (hostDir === undefined || !this.deps.isDirectory(hostDir)) {
      return stop({ refuse: "dir_gone", error: `${request.dir} is not a directory the host can reach`, request });
    }
    const identity = this.deps.identity(hostDir);
    if (identity === undefined) return stop({ refuse: "dir_gone", error: `${hostDir} is gone`, request });
    const reposReal = this.deps.realpath(roots.hostReposReal) ?? roots.hostReposReal;
    if (request.dir_side === "container" && hostDir !== reposReal && !hostDir.startsWith(`${reposReal}/`)) {
      return stop({ refuse: "dir_gone", error: `${request.dir} resolves to ${hostDir}, outside the repos mount the container shares`, request });
    }
    let containerDir: string | undefined;
    if (request.target === "container") {
      containerDir = containerPathOf(hostDir, roots);
      if (containerDir === undefined) {
        return stop({ refuse: "dir_gone", error: `${hostDir} is not under the repos mount, so the container cannot reach it`, request });
      }
      if (this.deps.docker() === undefined) return stop({ error: "docker not found (looked where run.sh looks)", request, partial: { hostDir, containerDir } });
    }

    const [program, ...args] = request.argv;
    let argv: string[];
    let shown: string | undefined;
    let nonce: string | undefined;
    if (request.target === "host") {
      // A relative program is exec'd by the launcher from the directory it verified; it is SHOWN
      // joined to that directory. A bare name is found where run.sh looks.
      const relative = !program!.startsWith("/") && program!.includes("/");
      const file = program!.startsWith("/") ? program! : relative ? program! : this.deps.findHostProgram(program!);
      if (file === undefined) {
        return stop({ error: `${escapeArg(program!)} is not found where run.sh looks for programs; ask for it by path`, request, partial: { hostDir, identity } });
      }
      shown = relative ? join(hostDir, file) : file;
      nonce = randomUUID();
      argv = ["/bin/sh", "-c", HOST_LAUNCHER, "jkb-exec", hostDir, identity.ino, nonce, launchProgram(file), ...args];
    } else {
      argv = [...request.argv];
    }
    const spec = parseSpec({
      target: request.target,
      cwd: request.target === "host" ? hostDir : containerDir,
      argv,
      title: `${id}: ${escapeArg(basename(program!)).slice(0, 120)}`,
      sessionUuid: randomUUID(),
    });
    if (!spec.ok) return stop({ error: `${id} cannot be run as a terminal: ${spec.error}`, request, partial: { hostDir, identity } });
    return {
      ok: true,
      value: {
        request,
        hostDir,
        identity,
        ...(shown === undefined ? {} : { program: shown }),
        ...(nonce === undefined ? {} : { nonce }),
        ...(containerDir === undefined ? {} : { containerDir }),
        spec: spec.value,
      },
    };
  }

  /**
   * Whether request `id`'s directory still matches the pin it was asked with, checked now: the Code
   * tab's banner over a review's directory (the Code tab design, "Reached from a review"). The
   * directory is resolved and pinned exactly as Run's preparation does it, and the pin compared with
   * the request's. Changes nothing: no preview is made and no nonce issued, so the preview on the
   * review's screen is still the one Run must name, and Run's own re-check still decides.
   */
  async pinCheck(rawId: unknown): Promise<TerminalResult<ExecPinCheck>> {
    const id = execId(rawId);
    if (id === undefined) return { ok: false, error: `not a run request id: ${JSON.stringify(rawId)}` };
    const p = await this.prepare(id);
    const checkedAt = Date.now();
    if (!p.ok && p.stopped.step === true) return { ok: false, error: p.stopped.error };
    if (!p.ok) {
      const { request, refuse, error } = p.stopped;
      if (request !== undefined && request.state !== "pending") return { ok: true, value: { state: "not_pending", requestState: request.state, checkedAt } };
      // The directory moved while it was pinned: Run refuses it as a changed tree.
      if (refuse === "tree_changed") return { ok: true, value: { state: "differs", checkedAt } };
      return { ok: true, value: { state: "unchecked", message: error, checkedAt } };
    }
    const { pin, request } = p.value;
    // `prepare` stops on every other kind of pin answer, so this is a pin taken now.
    const now = pin.kind === "pinned" ? pin.pin : undefined;
    return { ok: true, value: { state: samePin(now, request.pin) ? "match" : "differs", checkedAt } };
  }

  /**
   * What Run would do now, for the queue to show before it is clicked. Changes nothing.
   *
   * Pin, diff, pin: `prepare` takes the first pin, the diff carries the pin of exactly the tree it
   * showed, and a last pin is taken after it. Unless all three are the request's — or, for a tree
   * re-pinned onto the verified base (`pinChange`), all three that clean checkout's — the tree moved
   * and the verdict says Run will not take it — here, in main, so a window cannot say otherwise. The diff is
   * against the base the clean clone already knows, or, failing that, the request's own `HEAD`
   * label, and nothing here touches the network: the window asks the remote after (`askBase`), and
   * Run never waits for that.
   */
  async preview(rawId: unknown): Promise<TerminalResult<ExecPreview>> {
    const id = execId(rawId);
    if (id === undefined) return { ok: false, error: `not a run request id: ${JSON.stringify(rawId)}` };
    // The latest preview is the one ASKED last, not the one that finished last: the window keeps the
    // answer to its last ask, so main's latest must be that one too, or two overlapping previews of
    // one request (Check again while one loads) would refuse the preview on screen.
    const nonce = this.windowAsks(id);
    // At most `PREVIEWS_AT_ONCE` previews run together, the rest wait their turn: each spawns host
    // jkb and git over a whole tree, and how many requests are pending is up to the sessions.
    await this.previews.acquire();
    try {
      const shown = await this.previewNow(id, "offline");
      if (!shown.ok) {
        // Nothing was shown, so no nonce of it stands: a chain's step, say, which only its chain runs.
        if (this.isLatest(id, nonce)) this.previewed.delete(id);
        return shown;
      }
      return { ok: true, value: this.stamp(id, nonce, shown.value) };
    } finally {
      this.previews.release();
    }
  }

  /**
   * A window asks about request `id`: a new nonce, its latest from now — any earlier one is refused
   * by Run — and the request is the window's from here on: no prefetch issues it a nonce again.
   */
  private windowAsks(id: string): string {
    return this.issue(id, true);
  }

  /** Whether a window has asked about request `id` (its latest nonce is a window's). */
  private windowAsked(id: string): boolean {
    return this.previewed.get(id)?.window === true;
  }

  /**
   * The prefetch's nonce for request `id`, or `undefined` once a window has asked about it: the
   * one place a prefetch gets a nonce, so none can replace the preview on a window's screen.
   */
  private prefetchIssues(id: string): string | undefined {
    return this.windowAsked(id) ? undefined : this.issue(id, false);
  }

  private issue(id: string, window: boolean): string {
    const nonce = randomUUID();
    this.previewed.delete(id);
    this.previewed.set(id, { nonce, window });
    // Kept for the requests previewed lately only: a nonce is good until the next preview anyway.
    if (this.previewed.size > PREVIEWS_KEPT) this.previewed.delete(this.previewed.keys().next().value as string);
    return nonce;
  }

  /** Whether `nonce` is request `id`'s latest: the one preview Run may act on. */
  private isLatest(id: string, nonce: string): boolean {
    return this.previewed.get(id)?.nonce === nonce;
  }

  /**
   * `computed` as the window is given it: with its nonce and the time it was checked — and kept, for
   * *Review & run* to open on, while it is the request's latest and the request still waits.
   */
  private stamp(id: string, nonce: string, computed: Computed, computedAt?: number): ExecPreview {
    const now = Date.now();
    const preview: ExecPreview = { ...computed.preview, nonce, checkedAt: now, computedAt: computedAt ?? now };
    if (this.isLatest(id, nonce)) {
      this.repins.delete(id);
      if (computed.repin !== undefined) this.repins.set(id, { nonce, repin: computed.repin });
      if (this.repins.size > PREVIEWS_KEPT) this.repins.delete(this.repins.keys().next().value as string);
    }
    this.keep(id, nonce, { ...computed, preview });
    return preview;
  }

  private keep(id: string, nonce: string, kept: Kept): void {
    if (!this.isLatest(id, nonce) || this.left.has(id) || kept.preview.request.state !== "pending") return;
    this.kept.set(id, kept);
    this.evict();
  }

  /**
   * The newest requests' and chains' previews only, a chain counting as one: the one made longest ago
   * goes first (a chain is as old as its first step).
   */
  private evict(): void {
    const order = (k: string): number => this.keptChains.get(k)?.order ?? execNumber(k);
    while (this.kept.size + this.keptChains.size > PREFETCHED_KEPT) {
      let oldest: string | undefined;
      for (const k of [...this.kept.keys(), ...this.keptChains.keys()]) if (oldest === undefined || order(k) < order(oldest)) oldest = k;
      this.kept.delete(oldest as string);
      this.keptChains.delete(oldest as string);
    }
  }

  /** Request or chain `id` left `pending` (begun, approved, declined, refused, expired): its kept preview goes. */
  forget(id: string): void {
    this.kept.delete(id);
    this.keptChains.delete(id);
    this.left.add(id);
    if (this.left.size > PREVIEWS_KEPT) this.left.delete(this.left.values().next().value as string);
  }

  /** The requests and chains whose preview is kept now. */
  keptIds(): string[] {
    return [...this.kept.keys(), ...this.keptChains.keys()];
  }

  /**
   * Compute request `id`'s preview ahead of *Review & run*, and keep it (the prefetch: the Executions
   * design, "A request's preview is ready before the operator opens it"). It never touches a request
   * a window has asked about — before it starts, or by the time it finished — so the nonce on a
   * window's screen stays the latest: `prefetchIssues` refuses it one. Nothing is done for a request
   * whose preview is kept already, or is being computed. It never touches the network: its base is
   * the offline one (`base`'s `offline`), shown as not asked yet, and asked live when the review
   * opens — background work must never prompt for a passphrase, a confirming agent or a credential.
   */
  async prefetch(id: string): Promise<void> {
    if (execChainId(id) !== undefined) return this.chainPrefetch(id);
    if (this.kept.has(id) || this.prefetching.has(id) || this.left.has(id) || this.windowAsked(id)) return;
    const job = (async () => {
      await this.previews.acquire();
      try {
        if (this.windowAsked(id) || this.left.has(id)) return;
        const shown = await this.previewNow(id, "offline");
        if (!shown.ok) return;
        const nonce = this.prefetchIssues(id);
        if (nonce !== undefined) this.stamp(id, nonce, shown.value);
      } finally {
        this.previews.release();
      }
    })();
    this.prefetching.set(id, job);
    try {
      await job;
    } finally {
      this.prefetching.delete(id);
    }
  }

  /**
   * Request `id`'s kept preview, for *Review & run* to open on at once — or `null`: none was kept,
   * and the window computes one. A prefetch of it still running is waited for, not started again.
   * Changes nothing; Run stays the window's to enable only once `recheck` confirmed it.
   */
  async prefetched(rawId: unknown): Promise<TerminalResult<ExecPreview | null>> {
    const id = execId(rawId);
    if (id === undefined) return { ok: false, error: `not a run request id: ${JSON.stringify(rawId)}` };
    const running = this.prefetching.get(id);
    if (running !== undefined) await running;
    const kept = this.kept.get(id)?.preview ?? null;
    // On a window's screen from now: its nonce stays the latest until the window asks again.
    if (kept?.nonce !== undefined && this.isLatest(id, kept.nonce)) this.previewed.set(id, { nonce: kept.nonce, window: true });
    return { ok: true, value: kept };
  }

  /**
   * The cheap re-check of the preview on screen (nonce `rawNonce`), when the review opens: is the
   * tree still the one it showed, and is its program file unchanged — neither of which touches the
   * network. Both hold: the same preview, checked now, under a new nonce. Anything else: the preview
   * computed again in full (against the offline base), and `changed` saying what moved. Either way
   * the answer's nonce is the request's latest, and Run must name it. The base is asked of the
   * remote after, by `askBase`, which Run does not wait for.
   */
  async recheck(rawId: unknown, rawNonce: unknown): Promise<TerminalResult<ExecRecheck>> {
    const id = execId(rawId);
    if (id === undefined) return { ok: false, error: `not a run request id: ${JSON.stringify(rawId)}` };
    if (typeof rawNonce !== "string") return { ok: false, error: "a re-check names the preview on screen by its nonce" };
    const nonce = this.windowAsks(id);
    const kept = this.kept.get(id);
    await this.previews.acquire();
    try {
      const changed = kept === undefined || kept.preview.nonce !== rawNonce ? ["a newer preview replaced the one shown"] : await this.changedSince(kept, () => this.prepare(id));
      if (changed.length === 0 && kept !== undefined) {
        const holds = this.stamp(id, nonce, kept, kept.preview.computedAt);
        return { ok: true, value: { holds: true, preview: holds } };
      }
      const shown = await this.previewNow(id, "offline");
      if (!shown.ok) return shown;
      return { ok: true, value: { holds: false, changed, preview: this.stamp(id, nonce, shown.value) } };
    } finally {
      this.previews.release();
    }
  }

  /**
   * The review's one live base ask, for the preview on screen (nonce `rawNonce`): the remote is
   * asked (`git ls-remote`, on the host) and waited for only `baseDeadlineMs` (the Executions design,
   * "Asking the remote never holds Run"). No answer in time, or the remote unreachable: the offline
   * base the diff was taken against stands, labelled `unreached`. The remote's tip is the commit the
   * diff was taken against: it stands, relabelled. Another commit: the preview is computed again in
   * full against it, under a new nonce. Nothing here gates Run, which the re-check already decided:
   * a relabelled preview keeps its nonce, so a Run clicked meanwhile still names the latest.
   */
  async askBase(rawId: unknown, rawNonce: unknown): Promise<TerminalResult<ExecBaseAsked>> {
    const id = execId(rawId);
    if (id === undefined) return { ok: false, error: `not a run request id: ${JSON.stringify(rawId)}` };
    if (typeof rawNonce !== "string") return { ok: false, error: "a base ask names the preview on screen by its nonce" };
    const current = (): Kept | undefined => {
      const k = this.kept.get(id);
      return k?.preview.nonce === rawNonce && this.isLatest(id, rawNonce) ? k : undefined;
    };
    const kept = current();
    if (kept === undefined) return { ok: true, value: { state: "superseded" } };
    const was = kept.preview;
    const { diffBase } = kept;
    // Only a preview that took a diff has a base to ask about: one in no repository, or one that
    // could not be resolved, has none.
    if (diffBase === undefined || was.hostDir === undefined || this.deps.base === undefined) {
      return { ok: true, value: { state: "stands", preview: was } };
    }
    const deadline = this.timing.baseDeadlineMs;
    let live: BaseAnswer | { readonly why: string };
    try {
      live = (await within(this.deps.base(was.hostDir, { timeoutMs: deadline + BASE_LIVE_KILL_AFTER_MS }), deadline)) ?? { why: noAnswerWithin(deadline) };
    } catch (e) {
      live = { why: `the base could not be asked: ${e instanceof Error ? e.message : String(e)}` };
    }
    const found = liveBaseShown(live, diffBase);
    const now = current();
    if (now === undefined) return { ok: true, value: { state: "superseded" } };
    // A changed tree the offline base could not settle: weighed again, against this answer. A re-pin,
    // a refusal (both under a new nonce), or — the remote unreached — the same wait.
    if (kept.awaitLive === true) {
      await this.previews.acquire();
      try {
        const shown = await this.previewNow(id, found);
        if (!shown.ok) return shown;
        // Refused by this very ask, it has left the queue: the window is shown why, whatever else
        // replaced its preview meanwhile.
        const refused = shown.value.preview.request.state !== "pending";
        if (!refused && current() === undefined) return { ok: true, value: { state: "superseded" } };
        const nonce = this.windowAsks(id);
        return { ok: true, value: { state: "moved", changed: ["the remote was asked whether the changed tree is the verified base"], preview: this.stamp(id, nonce, shown.value) } };
      } finally {
        this.previews.release();
      }
    }
    const head = was.request.pin?.head;
    const against = found.answer.state === "verified" ? found.answer.sha : head;
    if (was.diff === undefined || was.diff.against === against) {
      const relabelled: Kept = { ...now, preview: { ...now.preview, base: found.shown } };
      this.keep(id, rawNonce, relabelled);
      return { ok: true, value: { state: "stands", preview: relabelled.preview } };
    }
    // The remote's tip is not the commit the diff was taken against: take it again, against that.
    // The new nonce is issued only once it is computed, and only if the preview on screen is still
    // the latest: until then Run takes the one on screen, and a newer ask meanwhile wins.
    await this.previews.acquire();
    try {
      const shown = await this.previewNow(id, found);
      if (!shown.ok) return shown;
      if (current() === undefined) return { ok: true, value: { state: "superseded" } };
      const nonce = this.windowAsks(id);
      return { ok: true, value: { state: "moved", changed: ["the base moved since the preview was prepared"], preview: this.stamp(id, nonce, shown.value) } };
    } finally {
      this.previews.release();
    }
  }

  /**
   * What moved since `kept` was computed — the tree and the program file, never the base: nothing,
   * or each change in the operator's words.
   */
  private async changedSince(kept: Kept, prepare: () => Promise<Preparation>): Promise<string[]> {
    const was = kept.preview;
    // A preview Run could not take is computed again in full: whatever stopped it may have cleared.
    if (was.problem !== undefined || was.verdict?.state === "changed") return ["it could not be run when it was last checked, so it was checked again in full"];
    const p = await prepare();
    if (!p.ok) return [p.stopped.error];
    const changed: string[] = [];
    const now = p.value;
    if (now.hostDir !== was.hostDir) changed.push(`the directory now resolves to ${escapeArg(now.hostDir)}`);
    if (now.program !== was.program) changed.push(`the program now resolves to ${now.program === undefined ? "nothing" : escapeArg(now.program)}`);
    const pin = now.pin.kind === "pinned" ? now.pin.pin : undefined;
    if (pin === undefined || !samePin(pin, kept.shownPin)) changed.push("the tree changed since it was checked");
    // The program file as `reviewTree` finds it, resolved again: a directory on its path retargeted
    // since (an ignored link, say) makes it another file, whatever the old path still holds.
    const top = was.diff?.state === "shown" ? was.diff.top : undefined;
    const file = this.programFileOf(now.request, now.hostDir, now.program, top);
    if (file?.path !== was.programFile?.path) {
      changed.push(file === undefined ? "the program file is no longer in the repository" : `the program file now resolves to ${escapeArg(file.path)}`);
    } else if (file !== undefined && was.programFile !== undefined && !sameProgramFile(file, was.programFile)) {
      changed.push("the program file changed since it was checked");
    }
    // The base is not asked here: it only chooses what the diff is taken against, and the remote is
    // asked after, by `askBase`, which Run does not wait for.
    return changed;
  }

  /** The resolved path of the program `argv[0]` names (a path), its last component never followed. */
  private programPathOf(request: ExecView, hostDir: string, program: string | undefined): string | undefined {
    const argv0 = request.argv[0] ?? "";
    const file = program ?? (argv0.includes("/") ? (argv0.startsWith("/") ? hostPathOf(argv0, this.deps.roots) : join(hostDir, argv0)) : undefined);
    const fileDir = file === undefined ? undefined : this.deps.realpath(dirname(file));
    return file === undefined || fileDir === undefined ? undefined : join(fileDir, basename(file));
  }

  /** The program file as the queue shows it: read when its resolved path lies in the repository at `top`. */
  private programFileOf(request: ExecView, hostDir: string, program: string | undefined, top: string | undefined): ProgramFile | undefined {
    const real = this.programPathOf(request, hostDir, program);
    if (real === undefined || top === undefined || !real.startsWith(`${top}/`) || this.deps.readProgram === undefined) return undefined;
    return this.deps.readProgram(real);
  }

  /**
   * Request `id`'s preview, computed now. When the first look at it — `prepare`, before the diff —
   * finds a cause Run would refuse on (`refusalFor`, or a changed tree `pinChange` refuses), the
   * request is refused here and then, so the
   * operator is never left to decline a request jkb already knows will not run: the session is told
   * at once and re-files in one call. Not while this app is running it: Run's own check decides. A
   * tree that changes only during the preview (the first pin matched, a later one did not) refuses
   * nothing: Run's re-check decides that too.
   */
  private async previewNow(id: string, baseAsk: BaseAsk): Promise<TerminalResult<Computed>> {
    const p = await this.prepare(id);
    if (!p.ok && p.stopped.step === true) return { ok: false, error: p.stopped.error };
    // A pin that is not the request's is weighed against the base in hand (`pinChange`): a re-pin,
    // a refusal, or a wait for the remote.
    const weighed = p.ok ? await this.weigh(p.value, baseAsk) : undefined;
    const change = weighed?.change;
    const once = this.previewOf(p, false, change);
    if (!once.ok) return once;
    const { refusal } = once.value;
    if (refusal !== undefined && !this.taken.has(id)) {
      const r = await this.refuse(id, refusal);
      if (r.ok) {
        const problem = `${id} will not run, so it was refused: ${refusal.why}. The session that asked has been told, and can ask again.`;
        return { ok: true, value: { preview: { ...once.value.preview, request: r.value, problem }, shownPin: undefined } };
      }
      this.deps.log(`refusing ${id} (${refusal.reason}) at its preview failed: ${r.error.message}`);
    }
    const ask = weighed?.ask ?? baseAsk;
    if (change?.kind === "await_live") {
      // Nothing to review until the remote has answered: the preview says so, and keeps the base
      // the review's live ask (`askBase`) weighs the tree against again.
      const answer = weighed?.answer;
      const base: PreviewBase | undefined = typeof ask === "object" ? ask.shown : answer;
      return {
        ok: true,
        value: {
          preview: { ...once.value.preview, ...(base === undefined ? {} : { base }) },
          shownPin: undefined,
          awaitLive: true,
          ...(answer === undefined ? {} : { diffBase: answer }),
        },
      };
    }
    return this.reviewed(once.value.preview, ask, change?.kind === "rebased" ? change.repin : undefined);
  }

  /**
   * `pinChange` for prepared request `v`, when its pin now is not the request's, with the base it was
   * weighed against: the live ask's answer, or the clean clone's read offline — returned as a base ask
   * too (`ask`), so the review that follows diffs against the same answer without asking again.
   * `undefined` when the pin is the request's, or none was taken.
   */
  private async weigh(v: Prepared, baseAsk: BaseAsk): Promise<{ readonly change: PinChange; readonly ask: BaseAsk; readonly answer?: BaseAnswer } | undefined> {
    const { request, pin, hostDir } = v;
    if (pin.kind !== "pinned" || samePin(pin.pin, request.pin)) return undefined;
    let ask: BaseAsk = baseAsk;
    let answer: BaseAnswer | undefined;
    if (typeof baseAsk === "object") answer = baseAsk.answer;
    else if (this.deps.base !== undefined && request.pin !== undefined) {
      answer = await this.deps.base(hostDir, { offline: true });
      ask = { answer, shown: { state: "not_asked", offline: answer } };
    }
    // The live ask's answer settles it — verified, or unverified (no base to re-pin onto) — unless
    // the remote could not be reached and the clean clone's verified answer stands in: that one may
    // only be behind the remote, so the tree waits. With no way to ask any base, there is nothing to
    // wait for.
    const shown = typeof baseAsk === "object" ? baseAsk.shown : undefined;
    const unreached = shown?.state === "unreached" && shown.offline.state === "verified" ? shown.why : undefined;
    const live = shown === undefined ? this.deps.base === undefined : unreached === undefined;
    const base: PinChangeBase = { answer, live, ...(unreached === undefined ? {} : { unreached }) };
    const sha = repinCandidate(request, pin.pin, base);
    const commit = sha === undefined || this.deps.pinCommit === undefined ? undefined : await this.deps.pinCommit(hostDir, sha);
    return { change: pinChange(request, pin.pin, base, commit), ask, ...(answer === undefined ? {} : { answer }) };
  }

  /**
   * A preview as `previewOf` gave it, its tree reviewed: the base, the diff and the program file, and
   * the pin taken again after the diff (pin → diff → pin). Refuses nothing.
   */
  private async reviewed(v: ExecPreview, baseAsk: BaseAsk, repin?: ExecRepin): Promise<TerminalResult<Computed>> {
    const firstPin = v.pin.state === "match" ? (v.request.pin ?? null) : v.pin.state === "differs" ? v.pin.now : undefined;
    const shown = { ok: true as const, value: { preview: v, shownPin: firstPin } };
    if (v.request.state !== "pending" || v.hostDir === undefined || v.pin.state === "refused" || v.pin.state === "error" || v.pin.state === "base") return shown;
    const pin1 = v.pin.state === "match" ? (v.request.pin ?? null) : v.pin.now;
    const { shown: extra, diffBase } = await this.reviewTree(v.request, v.hostDir, v.program, baseAsk);
    const pin2 = await this.deps.pin(v.hostDir);
    const pinAfter = pin2.kind === "pinned" ? pin2.pin : undefined;
    const diffPin = extra.diff?.state === "shown" ? extra.diff.pin : undefined;
    // A re-pinned preview is held to the tree it re-pins onto: every pin must be that clean checkout.
    let verdict = previewVerdict(repin?.pin ?? v.request.pin, [pin1, diffPin, pinAfter]);
    // The diff saw a file change under it, or the last pin could not be taken: the tree moved.
    if ((extra.diff?.state === "refused" && extra.diff.reason === "tree_changed") || pin2.kind === "refused") {
      verdict = { state: "changed", message: TREE_CHANGED };
    }
    // A request in a repository is run only after its diff was shown: a preview that could not
    // produce one (the base's objects missing, the diff failing) blocks Run as a moved tree does —
    // a `problem`, which the queue cannot click past (operator, 2026-11-01). An unverified base
    // that still produced a diff against the HEAD label does not block; it is warned about.
    const noDiff = v.request.pin !== undefined && extra.diff?.state !== "shown" ? noDiffProblem(extra.diff) : undefined;
    const problem = v.problem ?? (verdict.state === "changed" ? verdict.message : noDiff);
    return {
      ok: true,
      value: {
        preview: { ...v, ...extra, verdict, ...(problem === undefined ? {} : { problem }), ...(repin === undefined ? {} : { repin }) },
        shownPin: repin?.pin ?? diffPin ?? firstPin,
        ...(diffBase === undefined ? {} : { diffBase }),
        ...(repin === undefined ? {} : { repin }),
      },
    };
  }

  /** The base, the diff and the program file, for a pending request in a resolved directory. */
  private async reviewTree(
    request: ExecView,
    hostDir: string,
    program: string | undefined,
    baseAsk: BaseAsk,
  ): Promise<{ readonly shown: Pick<ExecPreview, "base" | "diff" | "programFile">; readonly diffBase?: BaseAnswer }> {
    if (request.pin === undefined) return { shown: {} };
    const answer: BaseAnswer =
      this.deps.base === undefined
        ? { state: "unverified", message: "this app cannot verify a base" }
        : typeof baseAsk === "object"
          ? baseAsk.answer
          : await this.deps.base(hostDir, { offline: true });
    const against = answer.state === "verified" ? answer.sha : request.pin.head;
    // An offline base is never shown as verified: the diff is taken against it, and the review asks
    // the remote after (`askBase`), saying meanwhile that it is checking.
    const base: PreviewBase = this.deps.base === undefined ? answer : typeof baseAsk === "object" ? baseAsk.shown : { state: "not_asked", offline: answer };
    // The program file: argv[0] as a path, its directory resolved, its last component never followed.
    const real = this.programPathOf(request, hostDir, program);
    const diff: DiffAnswer | undefined = this.deps.diff === undefined ? undefined : await this.deps.diff(hostDir, against, real);
    const top = diff?.state === "shown" ? diff.top : undefined;
    // Shown when it lies in the repository, marked with whether the pin covers it.
    const read = this.programFileOf(request, hostDir, program, top);
    const programFile: ProgramFile | undefined = read === undefined ? undefined : { ...read, pinned: diff?.state === "shown" && diff.programPinned === true };
    return {
      shown: {
        base,
        ...(diff === undefined ? {} : { diff: { ...diff, against } }),
        ...(programFile === undefined ? {} : { programFile }),
      },
      diffBase: answer,
    };
  }

  /**
   * What `p` (a preparation, or for a chain's `base` step — `base` — a resolution with no pin) shows
   * as a preview, before its tree is reviewed, and the refusal Run would act on.
   */
  private previewOf(p: Preparation | Resolution, base: boolean, change?: PinChange): TerminalResult<{ readonly preview: ExecPreview; readonly refusal?: Refusal }> {
    const refusal = base ? undefined : (refusalFor(p as Preparation) ?? (change?.kind === "refuse" ? { reason: "tree_changed", why: change.why } : undefined));
    const facts: Partial<Prepared> = p.ok ? p.value : { ...(p.stopped.partial ?? {}) };
    const request = p.ok ? p.value.request : p.stopped.request;
    if (request === undefined) return { ok: false, error: p.ok ? "" : p.stopped.error };
    const pinNow = facts.pin;
    const pin: ExecPreview["pin"] =
      base && p.ok
        ? { state: "base" }
        : pinNow === undefined
        ? { state: "error", message: p.ok ? "" : p.stopped.error }
        : pinNow.kind === "refused"
          ? { state: "refused", reason: refuseReasonFor(pinNow.reason), message: pinNow.message }
          : pinNow.kind === "error"
            ? { state: "error", message: pinNow.message }
            : samePin(pinNow.pin, request.pin)
              ? { state: "match" }
              : { state: "differs", now: pinNow.pin };
    const differs =
      request.chain === undefined
        ? "the tree changed since the request: Run refuses it (tree_changed)"
        : "the tree changed since the chain was filed, so Run cannot approve it: decline the chain, and the session can file it again";
    // A standalone request's changed tree says what `pinChange` made of it: a re-pin is no problem.
    const changed =
      change === undefined ? differs : change.kind === "rebased" || change.kind === "match" ? undefined : change.kind === "await_live" ? change.why : `${change.why}: Run refuses it (tree_changed)`;
    const problem = !p.ok ? p.stopped.error : pin.state === "differs" ? changed : undefined;
    const program = facts.program;
    return {
      ok: true,
      value: {
        preview: {
          request,
          argvShown: request.argv.map(escapeArg),
          ...(facts.hostDir === undefined ? {} : { hostDir: facts.hostDir }),
          ...(facts.containerDir === undefined ? {} : { containerDir: facts.containerDir }),
          ...(program === undefined ? {} : { program, programShown: escapeArg(program) }),
          timeoutMs: request.timeout_ms,
          pin,
          ...(problem === undefined ? {} : { problem }),
        },
        ...(refusal === undefined ? {} : { refusal }),
      },
    };
  }

  /**
   * Refuse request `id` for `refusal` (`exec.refuse`, a compare-and-set on `pending`, so it cannot
   * undo a Run that began): the request is told, through its result, as of any refusal, and leaves
   * the queue for its history. The refused request, or why the refusal failed.
   */
  private async refuse(id: string, refusal: Refusal): Promise<Outcome<ExecView>> {
    const r = await this.deps.op({ op: "exec.refuse", id, reason: refusal.reason });
    if (!r.ok) return r;
    this.forget(id);
    return decodeExecRequest(r.value);
  }

  /**
   * Run request `rawId`, headless: what started, or why nothing did. The per-id gate is taken before
   * the first await (`ActionGate`'s rule), and is never released once `exec.begin` moved the request
   * to running: one run per request from this app, whatever happens. No window opens anything: main
   * spawns the program itself, and its status and output are read from the request.
   */
  async run(rawId: unknown, rawShown: unknown): Promise<ExecRunResult> {
    const id = execId(rawId);
    if (id === undefined) return { ok: false, error: `not a run request id: ${JSON.stringify(rawId)}` };
    const shown = rawShown as { hostDir?: unknown; program?: unknown; preview?: unknown } | null;
    if (
      typeof shown !== "object" ||
      shown === null ||
      typeof shown.hostDir !== "string" ||
      (shown.program !== undefined && typeof shown.program !== "string") ||
      typeof shown.preview !== "string"
    ) {
      return { ok: false, error: "Run names what its preview showed: the preview, the directory, and the host program for a host run" };
    }
    if (this.taken.has(id)) return { ok: false, error: `${id} has already been run from this app` };
    // Only the request's latest preview: nothing is refused, the window just shows it again.
    if (!this.isLatest(id, shown.preview)) {
      // A chain's step never has a preview of its own: say which chain to run instead.
      const read = await this.status(id);
      if (read.ok && read.value.chain !== undefined) return { ok: false, error: chainStepError(read.value) };
      return { ok: false, error: `${id}'s preview on screen is not its latest: check it again before Run` };
    }
    this.taken.add(id);
    let begun = false;
    try {
      const p = await this.prepare(id);
      const refusal = refusalFor(p);
      if (refusal !== undefined) {
        const r = await this.refuse(id, refusal);
        if (!r.ok) return { ok: false, error: `${refusal.why}; and refusing ${id} failed: ${r.error.message}` };
        return { ok: false, error: `${id} was refused (${refusal.reason}): ${refusal.why}` };
      }
      if (!p.ok) return { ok: false, error: p.stopped.error };
      const { request } = p.value;
      // What runs must be what the operator was shown: a directory or program that resolves
      // differently now — a link retargeted inside the mount, say — refuses the request.
      if (p.value.hostDir !== shown.hostDir || p.value.program !== shown.program) {
        const why = `it now resolves to ${p.value.hostDir}${p.value.program === undefined ? "" : ` running ${escapeArg(p.value.program)}`}, not what the preview showed`;
        const r = await this.refuse(id, { reason: "tree_changed", why });
        if (!r.ok) return { ok: false, error: `${why}; and refusing ${id} failed: ${r.error.message}` };
        return { ok: false, error: `${id} was refused (tree_changed): ${why}` };
      }
      const pin = p.value.pin.kind === "pinned" ? p.value.pin.pin : null;
      // A tree that is not the request's runs only as the preview on screen re-pinned it, onto exactly
      // this tree. Otherwise nothing begins and nothing is refused: it moved since that preview, and
      // the preview computed again says what becomes of it (`pinChange`) — not running is as safe as
      // refusing, and loses no click to a pull that landed between the preview and the click.
      let repinBase: string | undefined;
      if (!samePin(pin, request.pin)) {
        const shownRepin = this.repins.get(id);
        const repin = shownRepin?.nonce === shown.preview ? shownRepin.repin : undefined;
        if (repin === undefined || !samePin(pin, repin.pin)) {
          this.kept.delete(id);
          this.repins.delete(id);
          return { ok: false, recheck: true, error: `${id}'s tree changed since its preview, so nothing ran and nothing was refused: it is checked again` };
        }
        repinBase = repin.base;
      }
      const started = await this.begin(id, pin, repinBase);
      if (!started.ok) {
        if (started.held === true) begun = true;
        return { ok: false, error: started.error };
      }
      begun = true;
      this.forget(id);
      const notStarted = await this.start(p.value).started;
      if (notStarted !== undefined) return { ok: false, error: `${id} began, but nothing started: ${notStarted}; it ends interrupted` };
      const shownArgv = p.value.program === undefined ? [...request.argv] : [p.value.program, ...request.argv.slice(1)];
      return { ok: true, value: { id, argv: shownArgv, timeoutMs: request.timeout_ms } };
    } finally {
      if (!begun) this.taken.delete(id);
    }
  }

  /**
   * `exec.begin`, and on a lost answer whether it took under this runner. An answer lost to an
   * unreachable daemon leaves the outcome unknown: the record is read until it says, for up to
   * `unknownWaitMs`. Still unknown then, the click is answered with that, the gate stays held
   * (`held`), and the record is read on in the background: if the begin did take, the request is
   * finished `interrupted` under this runner rather than left `running` with nothing running it.
   */
  private async begin(id: string, pin: ExecPin | null, repinBase?: string): Promise<TerminalResult<null> & { readonly held?: boolean; readonly notRun?: boolean }> {
    const r = await this.deps.op({
      op: "exec.begin",
      id,
      runner: this.runner,
      ...(pin === null ? {} : { recomputed_pin: pin }),
      ...(repinBase === undefined ? {} : { repin_base: repinBase }),
    });
    if (r.ok) {
      const b = decodeExecBegun(r.value);
      if (!b.ok) return { ok: false, error: b.error.message };
      if (b.value.begun === "running") return { ok: true, value: null };
      // A chain's step its chain stopped before it reached (the operator's Stop, or the gap rule).
      if (b.value.begun === "not_run") {
        const v = b.value.request;
        return { ok: false, notRun: true, error: `${v.chain ?? "its chain"} stopped before step ${v.chain_pos ?? "?"} (${id})` };
      }
      const why = b.value.begun === "refused" ? `refused (${b.value.request.refuse_reason ?? "tree_changed"}): the tree changed since the request` : b.value.begun;
      return { ok: false, error: `${id} was ${why}` };
    }
    const t = this.timing;
    const until = Date.now() + t.unknownWaitMs;
    let pause = t.retryMs;
    for (;;) {
      const now = await this.status(id);
      if (now.ok) {
        if (now.value.state === "running" && now.value.runner === this.runner) return { ok: true, value: null };
        return { ok: false, error: `could not begin ${id}: ${r.error.message}` };
      }
      if (Date.now() >= until) break;
      await sleep(pause);
      pause = Math.min(pause * 2, t.maxRetryMs);
    }
    void this.settleUnknown(id);
    return {
      ok: false,
      held: true,
      error: `could not tell whether ${id} began (${r.error.message}); if it did, it is ended as interrupted once jkb serve answers`,
    };
  }

  /** Read `id` until the record answers; a begin that took under this runner is ended `interrupted`. */
  private async settleUnknown(id: string): Promise<void> {
    const t = this.timing;
    let pause = t.retryMs;
    for (;;) {
      const now = await this.status(id);
      if (now.ok) {
        if (now.value.state === "running" && now.value.runner === this.runner) {
          this.deps.log(`${id}: its begin took after all, with nothing started; ending it as interrupted`);
          await new ExecStream(id, this.runner, this.deps, t, false).finish("interrupted", undefined);
        } else {
          this.taken.delete(id);
        }
        return;
      }
      await sleep(pause);
      pause = Math.min(pause * 2, t.maxRetryMs);
    }
  }

  /**
   * Spawn `prepared` headless, and own what follows: the timeout and the stream. `started` resolves
   * once it started (`undefined`) or did not (why; the run is then ended interrupted). The spawn is
   * bounded by the open deadline: one that has not answered by then ends the run, and a start after
   * it is stopped. `ended` resolves once the run's end was sent (`exec.finish`), with how it ended:
   * what a chain's sequencer waits on before the next step's turn.
   */
  private start(prepared: Prepared): { readonly started: Promise<string | undefined>; readonly ended: Promise<StepEnd> } {
    const { request, spec, hostDir, identity, nonce } = prepared;
    const id = request.id;
    let refusedByLauncher: boolean | undefined;
    const t = this.timing;
    let stream: ExecStream | undefined;
    let timedOut = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let settled = false;
    let answer: (notStarted: string | undefined) => void = () => undefined;
    const answered = new Promise<string | undefined>((resolve) => (answer = resolve));
    let over: (end: StepEnd) => void = () => undefined;
    const ended = new Promise<StepEnd>((resolve) => (over = resolve));
    const end = (outcome: string, exitStatus: number | undefined): void => {
      if (settled) return;
      settled = true;
      clearTimeout(deadline);
      if (timer !== undefined) clearTimeout(timer);
      const s = stream ?? new ExecStream(id, this.runner, this.deps, t, false);
      const done = (): void => over(exitStatus === undefined ? { outcome } : { outcome, exitStatus });
      s.finish(outcome, exitStatus).then(done, done);
    };
    const run: OnceRun = {
      env: { JKB_EXEC_REQUEST: id },
      // At the spawn, once more: the directory is still the one pinned (the launcher checks again).
      ...(spec.target === "host"
        ? {
            verify: () =>
              sameIdentity(this.deps.identity(hostDir), identity)
                ? undefined
                : `${hostDir} is no longer the directory that was pinned; nothing was run`,
          }
        : {}),
      onOpen: (handle: OnceHandle) => {
        clearTimeout(deadline);
        // Started after the deadline ended the run: nothing may run for a request already ended.
        if (settled) {
          void handle.stop(t.killGraceMs);
          return;
        }
        answer(undefined);
        stream = new ExecStream(id, this.runner, this.deps, t, true);
        timer = setTimeout(() => {
          timedOut = true;
          void handle.stop(t.killGraceMs);
        }, Math.min(request.timeout_ms, EXEC_MAX_TIMEOUT_MS));
      },
      onData: (data) => {
        refusedByLauncher ??= nonce !== undefined && data.startsWith(launcherRefusal(nonce));
        stream?.push(data);
      },
      onExit: ({ exitCode, signal }) => {
        // The launcher refused (the directory was swapped at the last moment): nothing ran.
        if (exitCode === LAUNCHER_REFUSED && refusedByLauncher === true) end("interrupted", undefined);
        else if (timedOut) end("timed_out", signal ?? exitCode);
        else if (signal !== undefined && signal > 0) end("signalled", signal);
        else end("exited", exitCode);
      },
      onFail: (error) => {
        this.deps.log(`${id}: the program did not start: ${error}`);
        answer(error);
        end("interrupted", undefined);
      },
    };
    const deadline = setTimeout(() => {
      const why = `it did not start within ${Math.round(t.openDeadlineMs / 1000)}s`;
      this.deps.log(`${id}: ${why}`);
      answer(why);
      end("interrupted", undefined);
    }, t.openDeadlineMs);
    try {
      this.deps.runHeadless(spec, run);
    } catch (e) {
      run.onFail(e instanceof Error ? e.message : String(e));
    }
    return { started: answered, ended };
  }

  // ---- chains --------------------------------------------------------------------------------
  //
  // A chain is reviewed and run as one thing (the Executions design, chains): one preview listing every
  // step, under one nonce, and one Run that approves the chain — with the pins of its `base` steps
  // that this preview computed — and then begins its steps in order, each through the run path
  // above. Core stays the authority on order (`check_turn`): this only asks, and never resumes a
  // chain after a restart.

  private async chainStatus(id: string): Promise<Outcome<ExecChainView>> {
    const r = await this.deps.op({ op: "exec.chain.status", id });
    return r.ok ? decodeExecChain(r.value) : r;
  }

  /** What Run would do for chain `rawId` now: every step previewed, in order. Changes nothing. */
  async chainPreview(rawId: unknown): Promise<TerminalResult<ExecChainPreview>> {
    const id = execChainId(rawId);
    if (id === undefined) return { ok: false, error: `not a chain id: ${JSON.stringify(rawId)}` };
    const nonce = this.windowAsks(id);
    // A chain is one preview: it holds one of the `PREVIEWS_AT_ONCE` slots for all its steps.
    await this.previews.acquire();
    try {
      const computed = await this.chainPreviewNow(id);
      if (!computed.ok) {
        if (this.isLatest(id, nonce)) this.previewed.delete(id);
        return computed;
      }
      return { ok: true, value: this.stampChain(id, nonce, computed.value) };
    } finally {
      this.previews.release();
    }
  }

  /** Compute chain `id`'s preview ahead of its review, and keep it, as `prefetch` does for a request. */
  async chainPrefetch(id: string): Promise<void> {
    if (this.keptChains.has(id) || this.prefetching.has(id) || this.left.has(id) || this.windowAsked(id)) return;
    const job = (async () => {
      await this.previews.acquire();
      try {
        if (this.windowAsked(id) || this.left.has(id)) return;
        const computed = await this.chainPreviewNow(id);
        if (!computed.ok) return;
        const nonce = this.prefetchIssues(id);
        if (nonce !== undefined) this.stampChain(id, nonce, computed.value);
      } finally {
        this.previews.release();
      }
    })();
    this.prefetching.set(id, job);
    try {
      await job;
    } finally {
      this.prefetching.delete(id);
    }
  }

  /** Chain `rawId`'s kept preview, or `null`, as `prefetched` does for a request. */
  async chainPrefetched(rawId: unknown): Promise<TerminalResult<ExecChainPreview | null>> {
    const id = execChainId(rawId);
    if (id === undefined) return { ok: false, error: `not a chain id: ${JSON.stringify(rawId)}` };
    const running = this.prefetching.get(id);
    if (running !== undefined) await running;
    const kept = this.keptChains.get(id)?.preview ?? null;
    if (kept?.nonce !== undefined && this.isLatest(id, kept.nonce)) this.previewed.set(id, { nonce: kept.nonce, window: true });
    return { ok: true, value: kept };
  }

  /**
   * The cheap re-check of the chain preview on screen (nonce `rawNonce`): each `filed` step's tree and
   * program file, and each `base` step's directory and program, as `recheck` does for a request. Both
   * hold: the same preview under a new nonce — its base asked again, since Run approves a base only
   * as the remote answered it while the review was open. Anything else: the chain previewed again.
   */
  async chainRecheck(rawId: unknown, rawNonce: unknown): Promise<TerminalResult<ExecChainRecheck>> {
    const id = execChainId(rawId);
    if (id === undefined) return { ok: false, error: `not a chain id: ${JSON.stringify(rawId)}` };
    if (typeof rawNonce !== "string") return { ok: false, error: "a re-check names the preview on screen by its nonce" };
    const nonce = this.windowAsks(id);
    const kept = this.keptChains.get(id);
    await this.previews.acquire();
    try {
      const changed = kept === undefined || kept.preview.nonce !== rawNonce ? ["a newer preview replaced the one shown"] : await this.chainChangedSince(kept);
      if (changed.length === 0 && kept !== undefined) {
        const holds = this.stampChain(id, nonce, baseUnasked(kept), kept.preview.computedAt);
        return { ok: true, value: { holds: true, preview: holds } };
      }
      const computed = await this.chainPreviewNow(id);
      if (!computed.ok) return computed;
      return { ok: true, value: { holds: false, changed, preview: this.stampChain(id, nonce, computed.value) } };
    } finally {
      this.previews.release();
    }
  }

  /** What moved in chain preview `kept` since it was computed, each in the operator's words. */
  private async chainChangedSince(kept: KeptChain): Promise<string[]> {
    const was = kept.preview;
    if (was.problem !== undefined) return ["it could not be run when it was last checked, so it was checked again in full"];
    const read = await this.chainStatus(was.chain.id);
    if (!read.ok) return [`could not read ${was.chain.id}: ${read.error.message}`];
    const chain = read.value;
    if (chain.state !== "pending") return [`${chain.id} is ${chain.state}, not pending`];
    const changed: string[] = [];
    for (const [i, step] of chain.steps.entries()) {
      const shown = was.steps[i];
      if (shown === undefined || shown.request.id !== step.id) return ["its steps are not the ones shown"];
      const label = `step ${shown.pos}`;
      const k = kept.filed[i];
      if (shown.pinMode === "filed" && k !== undefined) {
        for (const c of await this.changedSince(k, () => this.prepareStep(step))) changed.push(`${label}: ${c}`);
        continue;
      }
      const r = this.resolveStep(step);
      if (!r.ok) changed.push(`${label}: ${r.stopped.error}`);
      else if (r.value.hostDir !== shown.hostDir) changed.push(`${label}: the directory now resolves to ${escapeArg(r.value.hostDir)}`);
      else if (r.value.program !== shown.program) changed.push(`${label}: the program now resolves to ${r.value.program === undefined ? "nothing" : escapeArg(r.value.program)}`);
    }
    return changed;
  }

  /**
   * The chain's live base ask, for the preview on screen (nonce `rawNonce`): the one place Run waits
   * on the network, because a `base` step runs only on the base verified live. Each `base` step's
   * directory asks the remote (`jkb exec base`, within the deadline); every answer must be the remote's
   * own, and all the same commit B. Then each `base` step is pinned to a clean checkout of B
   * (`pinCommit`) and its program read from B, and the preview is kept with them under a new nonce:
   * what Run approves is exactly what this computed. No answer in time, an unverified one, or two
   * different bases: the preview stands with the base labelled, and Run stays blocked.
   */
  async chainAskBase(rawId: unknown, rawNonce: unknown): Promise<TerminalResult<ExecChainBaseAsked>> {
    const id = execChainId(rawId);
    if (id === undefined) return { ok: false, error: `not a chain id: ${JSON.stringify(rawId)}` };
    if (typeof rawNonce !== "string") return { ok: false, error: "a base ask names the preview on screen by its nonce" };
    const current = (): KeptChain | undefined => {
      const k = this.keptChains.get(id);
      return k?.preview.nonce === rawNonce && this.isLatest(id, rawNonce) ? k : undefined;
    };
    const kept = current();
    if (kept === undefined) return { ok: true, value: { state: "superseded" } };
    const bases = kept.preview.steps.filter((s) => s.pinMode === "base");
    if (bases.length === 0 || bases.some((s) => s.hostDir === undefined)) return { ok: true, value: { state: "checked", preview: kept.preview } };
    // The preview on screen, its base relabelled: the same nonce, since Run stays blocked on it.
    const relabel = (shown: PreviewBase, problem?: string): TerminalResult<ExecChainBaseAsked> => {
      const now = current();
      if (now === undefined) return { ok: true, value: { state: "superseded" } };
      const p = now.preview.problem ?? problem;
      const kc: KeptChain = { ...now, preview: { ...now.preview, base: shown, ...(p === undefined ? {} : { problem: p }) } };
      this.keepChain(id, rawNonce, kc);
      return { ok: true, value: { state: "checked", preview: kc.preview } };
    };
    const ask = this.deps.base;
    const pinCommit = this.deps.pinCommit;
    if (ask === undefined || pinCommit === undefined) return relabel({ state: "unverified", message: "this app cannot verify the base a step runs on" });
    const deadline = this.timing.baseDeadlineMs;
    const dirs = [...new Set(bases.map((s) => s.hostDir as string))];
    const answers = await Promise.all(
      dirs.map(async (dir): Promise<BaseAnswer | { readonly why: string }> => {
        try {
          return (await within(ask(dir, { timeoutMs: deadline + BASE_LIVE_KILL_AFTER_MS }), deadline)) ?? { why: noAnswerWithin(deadline) };
        } catch (e) {
          return { why: `the base could not be asked: ${e instanceof Error ? e.message : String(e)}` };
        }
      }),
    );
    const unverified = answers.find((a) => !liveVerified(a));
    if (unverified !== undefined) {
      const why = notVerifiedWhy(unverified);
      const offline = kept.offline?.state === "not_asked" ? kept.offline.offline : undefined;
      return relabel(offline?.state === "verified" ? { state: "unreached", why, offline } : { state: "unverified", message: why });
    }
    const verified = answers.filter(liveVerified);
    const first = verified[0] as Extract<BaseAnswer, { readonly state: "verified" }>;
    const shas = [...new Set(verified.map((a) => a.sha))];
    if (shas.length > 1) return relabel(first, `the base steps name different bases (${shas.map((x) => x.slice(0, 12)).join(", ")}), and one Run approves one`);
    const sha = first.sha;
    const steps: ExecStepPreview[] = [];
    let problem = kept.preview.problem;
    for (const st of kept.preview.steps) {
      if (st.pinMode !== "base" || st.hostDir === undefined) {
        steps.push(st);
        continue;
      }
      const pin = await pinCommit(st.hostDir, sha);
      const basePin = pin.kind === "pinned" && pin.pin !== null && pin.pin.head === sha ? pin.pin : undefined;
      if (basePin === undefined) {
        const why = pin.kind === "pinned" ? "it pinned another commit" : pin.message;
        problem ??= stepProblem(st.pos, st.request.id, `the pin of a clean checkout of ${sha.slice(0, 12)} could not be computed: ${why}`);
      }
      const real = this.programPathOf(st.request, st.hostDir, st.program);
      const programFile = real === undefined || this.deps.fileAt === undefined ? undefined : programFileFrom(real, await this.deps.fileAt(st.hostDir, real, sha));
      const { programFile: _onDisk, basePin: _before, ...rest } = st;
      steps.push({ ...rest, ...(basePin === undefined ? {} : { basePin }), ...(programFile === undefined ? {} : { programFile }) });
    }
    if (current() === undefined) return { ok: true, value: { state: "superseded" } };
    const nonce = this.windowAsks(id);
    const kc: KeptChain = { ...kept, preview: { ...kept.preview, steps, base: first, baseSha: sha, ...(problem === undefined ? {} : { problem }) } };
    return { ok: true, value: { state: "checked", preview: this.stampChain(id, nonce, kc, kept.preview.computedAt) } };
  }

  /**
   * Chain `id`'s preview, computed now, against the offline base: never refusing anything. A pending
   * chain step cannot be refused (core's `check_turn`), and declining it is the operator's act.
   */
  private async chainPreviewNow(id: string): Promise<TerminalResult<KeptChain>> {
    const read = await this.chainStatus(id);
    if (!read.ok) return { ok: false, error: `could not read ${id}: ${read.error.message}` };
    const chain = read.value;
    const order = execNumber((chain.steps[0] as ExecView).id);
    const bare = (problem: string): TerminalResult<KeptChain> => ({ ok: true, value: { preview: { chain, steps: [], problem }, filed: [], order } });
    if (chain.state !== "pending") return bare(`${id} is ${chain.state}, not pending`);
    const moved = chain.steps.find((s) => s.state !== "pending");
    if (moved !== undefined) return bare(`its step ${moved.id} is ${moved.state}, not pending`);
    const steps: ExecStepPreview[] = [];
    const filed: (Kept | undefined)[] = [];
    let problem: string | undefined;
    let baseDir: string | undefined;
    for (const step of chain.steps) {
      const pos = step.chain_pos ?? steps.length + 1;
      if (step.pin_mode === "base") {
        // No diff and no live pin: it runs only on a clean checkout of the verified base.
        const once = this.previewOf(this.resolveStep(step), true);
        if (!once.ok) return once;
        const v = once.value.preview;
        steps.push({ ...v, pos, pinMode: "base" });
        filed.push(undefined);
        baseDir ??= v.hostDir;
        if (v.problem !== undefined) problem ??= stepProblem(pos, step.id, v.problem);
      } else {
        const once = this.previewOf(await this.prepareStep(step), false);
        if (!once.ok) return once;
        const r = await this.reviewed(once.value.preview, "offline");
        if (!r.ok) return r;
        const v = r.value.preview;
        steps.push({ ...v, pos, pinMode: "filed" });
        filed.push(r.value);
        if (v.problem !== undefined) problem ??= stepProblem(pos, step.id, v.problem);
      }
    }
    // The base the `base` steps run on, as the clean clone already knows it: never shown verified
    // until the review asks the remote (`chainAskBase`).
    let offline: PreviewBase | undefined;
    if (steps.some((s) => s.pinMode === "base")) {
      offline =
        this.deps.base === undefined
          ? { state: "unverified", message: "this app cannot verify a base" }
          : baseDir === undefined
            ? { state: "unverified", message: "a step's directory could not be resolved" }
            : { state: "not_asked", offline: await this.deps.base(baseDir, { offline: true }) };
    }
    const preview: ExecChainPreview = { chain, steps, ...(offline === undefined ? {} : { base: offline }), ...(problem === undefined ? {} : { problem }) };
    return { ok: true, value: { preview, filed, ...(offline === undefined ? {} : { offline }), order } };
  }

  /** `kc` as the window is given it, stamped with its nonce and time, and kept while it is the chain's latest. */
  private stampChain(id: string, nonce: string, kc: KeptChain, computedAt?: number): ExecChainPreview {
    const now = Date.now();
    const preview: ExecChainPreview = { ...kc.preview, nonce, checkedAt: now, computedAt: computedAt ?? now };
    this.keepChain(id, nonce, { ...kc, preview });
    return preview;
  }

  private keepChain(id: string, nonce: string, kc: KeptChain): void {
    if (!this.isLatest(id, nonce) || this.left.has(id) || kc.preview.chain.state !== "pending" || kc.preview.steps.length === 0) return;
    this.keptChains.set(id, kc);
    this.evict();
  }

  /**
   * Approve chain `rawId` and run it: the sequencer. The per-chain gate is taken before the first
   * await, and kept once the chain is approved. Only the chain's latest preview is approved, and only
   * when main's own rule lets it (`chainApprovalBlocked`); every `filed` step is prepared again, and
   * any difference from its preview, or from what the window showed, approves nothing — the chain
   * stays pending, for the operator to decline (main never declines on its own). Then
   * `exec.chain.approve` with the base pins the preview computed, and step 1 is begun through the
   * run path. The answer is step 1's start; the rest runs here, in main, each step begun only after
   * the one before it exited 0, so a window that closes stops nothing.
   */
  async chainRun(rawId: unknown, rawShown: unknown): Promise<TerminalResult<ExecStarted>> {
    const id = execChainId(rawId);
    if (id === undefined) return { ok: false, error: `not a chain id: ${JSON.stringify(rawId)}` };
    const shown = chainShownOf(rawShown);
    if (shown === undefined) return { ok: false, error: "Run names what its preview showed: the preview, and each step's directory and host program" };
    if (this.taken.has(id)) return { ok: false, error: `${id} has already been run from this app` };
    if (!this.isLatest(id, shown.preview)) return { ok: false, error: `${id}'s preview on screen is not its latest: check it again before Run` };
    const kept = this.keptChains.get(id);
    if (kept === undefined || kept.preview.nonce !== shown.preview) return { ok: false, error: `${id}'s preview is no longer kept: check it again before Run` };
    const blocked = chainApprovalBlocked(kept.preview);
    if (blocked !== undefined) return { ok: false, error: blocked };
    if (shown.steps.length !== kept.preview.steps.length) return { ok: false, error: `Run names ${shown.steps.length} steps, and ${id} has ${kept.preview.steps.length}` };
    const notApproved = (why: string): TerminalResult<ExecStarted> => ({
      ok: false,
      error: `${why}. ${id} was not approved, and nothing ran: check it again, or decline it so the session can file it again`,
    });
    this.taken.add(id);
    let approved = false;
    try {
      const read = await this.chainStatus(id);
      if (!read.ok) return { ok: false, error: `could not read ${id}: ${read.error.message}` };
      const chain = read.value;
      if (chain.state !== "pending") return { ok: false, error: `${id} is ${chain.state}, not pending` };
      if (chain.steps.length !== kept.preview.steps.length) return notApproved(`${id}'s steps are not the ones shown`);
      for (const [i, step] of chain.steps.entries()) {
        const was = kept.preview.steps[i] as ExecStepPreview;
        const asShown = shown.steps[i] as ChainShown["steps"][number];
        if (was.request.id !== step.id || step.state !== "pending") return notApproved(`step ${i + 1} is not the step shown`);
        if (asShown.hostDir !== was.hostDir || asShown.program !== was.program) return notApproved(`step ${was.pos}: the window shows another directory or program than its preview`);
        if (was.pinMode !== "filed") continue;
        const p = await this.prepareStep(step);
        if (!p.ok) return notApproved(stepProblem(was.pos, step.id, p.stopped.error));
        const pin = p.value.pin.kind === "pinned" ? p.value.pin.pin : undefined;
        if (!samePin(pin, step.pin)) return notApproved(stepProblem(was.pos, step.id, "the tree changed since the chain was filed"));
        if (p.value.hostDir !== was.hostDir || p.value.program !== was.program) return notApproved(stepProblem(was.pos, step.id, "it now resolves to another directory or program than its preview showed"));
      }
      const t = this.timing;
      // The first step's turn runs from the approval: measured before it is asked for.
      const deadline = Date.now() + t.chainGapMs - t.chainGapMarginMs;
      const basePins = kept.preview.steps.filter((s) => s.pinMode === "base").map((s) => ({ pos: s.pos, pin: s.basePin as ExecPin }));
      const r = await this.deps.op({
        op: "exec.chain.approve",
        id,
        ...(basePins.length === 0 ? {} : { base_sha: kept.preview.baseSha, base_pins: basePins }),
      });
      if (!r.ok) return { ok: false, error: `approving ${id} failed: ${r.error.message}; nothing ran` };
      approved = true;
      this.forget(id);
      const first = await this.runStep(id, chain.steps[0] as ExecView, shown.steps[0] as ChainShown["steps"][number], deadline);
      if (first.kind === "over") return { ok: false, error: `${id} was approved, but ${first.why}` };
      void this.sequence(id, chain.steps, shown.steps, first.ended);
      return { ok: true, value: first.started };
    } finally {
      if (!approved) this.taken.delete(id);
    }
  }

  /** The chain's steps after the first, in order: each begun only once the one before it exited 0. */
  private async sequence(id: string, steps: readonly ExecView[], shown: ChainShown["steps"], first: Promise<StepEnd>): Promise<void> {
    try {
      let ended = first;
      for (let i = 1; i < steps.length; i++) {
        const end = await ended;
        if (end.outcome !== "exited" || end.exitStatus !== 0) {
          this.deps.log(`${id}: step ${i} ended ${end.outcome}${end.exitStatus === undefined ? "" : ` ${end.exitStatus}`}, so no later step begins`);
          return;
        }
        const t = this.timing;
        const turn = await this.runStep(id, steps[i] as ExecView, shown[i] as ChainShown["steps"][number], Date.now() + t.chainGapMs - t.chainGapMarginMs);
        if (turn.kind === "over") return;
        ended = turn.ended;
      }
      await ended;
    } catch (e) {
      this.deps.log(`${id}: the sequencer stopped: ${e instanceof Error ? e.message : String(e)}`);
    }
  }

  /**
   * Step `step`'s turn: prepared again by `deadline` (the gap less its margin: past it, it is not
   * begun, and jkb stops the chain), refused when it is gone, its repository refused, or it resolves
   * to another directory or program than shown — core allows that refusal in its turn and stops the
   * chain — then begun and started. `begun = not_run` (the chain was stopped), a refusal or an expiry
   * ends it quietly: core has stopped the chain already.
   */
  private async runStep(chainId: string, step: ExecView, asShown: ChainShown["steps"][number], deadline: number): Promise<StepTurn> {
    const pos = step.chain_pos ?? 0;
    const over = (why: string): StepTurn => {
      this.deps.log(`${chainId}: ${why}`);
      return { kind: "over", why };
    };
    const read = await this.status(step.id);
    if (!read.ok) return over(`step ${pos} (${step.id}) could not be read: ${read.error.message}`);
    if (read.value.state === "not_run") return over(`${chainId} stopped before step ${pos}`);
    const p = await within(this.prepareStep(read.value), Math.max(0, deadline - Date.now()));
    if (p === undefined || Date.now() > deadline) return over(`step ${pos} (${step.id}) was not ready to begin in time, so jkb stops the chain`);
    if (!p.ok) {
      const reason = p.stopped.refuse;
      if (reason === undefined) return over(`step ${pos} (${step.id}) could not be prepared: ${p.stopped.error}`);
      const r = await this.refuse(step.id, { reason, why: p.stopped.error });
      return over(`step ${pos} (${step.id}) was refused (${reason}): ${p.stopped.error}${r.ok ? "" : `; and refusing it failed: ${r.error.message}`}`);
    }
    if (p.value.hostDir !== asShown.hostDir || p.value.program !== asShown.program) {
      const why = `it now resolves to ${p.value.hostDir}${p.value.program === undefined ? "" : ` running ${escapeArg(p.value.program)}`}, not what the review showed`;
      const r = await this.refuse(step.id, { reason: "tree_changed", why });
      return over(`step ${pos} (${step.id}) was refused (tree_changed): ${why}${r.ok ? "" : `; and refusing it failed: ${r.error.message}`}`);
    }
    const pin = p.value.pin.kind === "pinned" ? p.value.pin.pin : null;
    this.taken.add(step.id);
    const begun = await this.begin(step.id, pin);
    if (!begun.ok) return over(begun.error);
    this.forget(step.id);
    const { started, ended } = this.start(p.value);
    const notStarted = await started;
    if (notStarted !== undefined) return over(`step ${pos} (${step.id}) began, but nothing started: ${notStarted}; it ends interrupted, which stops the chain`);
    const { request, program } = p.value;
    const argv = program === undefined ? [...request.argv] : [program, ...request.argv.slice(1)];
    return { kind: "started", started: { id: step.id, chain: chainId, argv, timeoutMs: request.timeout_ms }, ended };
  }

  /** Decline pending chain `rawId`, every step with it, with the note the session reads. */
  async chainDecline(rawId: unknown, rawNote: unknown): Promise<TerminalResult<ExecChainView>> {
    const id = execChainId(rawId);
    if (id === undefined) return { ok: false, error: `not a chain id: ${JSON.stringify(rawId)}` };
    const note = typeof rawNote === "string" ? rawNote.trim() : "";
    if (note === "") return { ok: false, error: "A decline needs a note for the session: say what to ask for instead." };
    const r = await this.deps.op({ op: "exec.chain.decline", id, note });
    if (!r.ok) return { ok: false, error: r.error.message };
    const chain = decodeExecChain(r.value);
    if (!chain.ok) return { ok: false, error: chain.error.message };
    this.forget(id);
    return { ok: true, value: chain.value };
  }

  /** Stop approved chain `rawId`: its running step finishes, and the sequencer's next begin answers `not_run`. */
  async chainStop(rawId: unknown): Promise<TerminalResult<ExecChainView>> {
    const id = execChainId(rawId);
    if (id === undefined) return { ok: false, error: `not a chain id: ${JSON.stringify(rawId)}` };
    const r = await this.deps.op({ op: "exec.chain.stop", id });
    if (!r.ok) return { ok: false, error: r.error.message };
    const chain = decodeExecChain(r.value);
    return chain.ok ? { ok: true, value: chain.value } : { ok: false, error: chain.error.message };
  }

  /**
   * At startup: every `running` request whose runner is another Code Factory — one from an earlier
   * boot, or one whose process is gone — died with that app, and its PTY with it. Each is finished as
   * `interrupted` in that runner's name, with what its log holds. Retries while the daemon is down,
   * `attempts` times.
   */
  async reconcile(attempts = 10): Promise<number> {
    const t = this.timing;
    for (let attempt = 0; attempt < attempts; attempt++) {
      const done = await this.reconcileOnce();
      if (done !== undefined) return done;
      await sleep(Math.min(t.maxRetryMs * 6, t.retryMs * 2 ** attempt));
    }
    return 0;
  }

  private async reconcileOnce(): Promise<number | undefined> {
    let after: number | undefined;
    const stale: ExecView[] = [];
    for (;;) {
      const r = await this.deps.op({ op: "exec.list", state: "running", ...(after === undefined ? {} : { after }) });
      if (!r.ok) {
        this.deps.log(`reconciling run requests: ${r.error.message}`);
        return undefined;
      }
      const page = decodeExecRequests(r.value);
      if (!page.ok) return 0;
      for (const v of page.value.requests) {
        const who = v.runner === undefined ? undefined : parseRunnerName(v.runner);
        if (who === undefined || v.runner === this.runner) continue;
        if (who.boot !== this.deps.boot || !this.deps.processAlive(who.pid)) stale.push(v);
      }
      if (page.value.next === undefined) break;
      after = page.value.next;
    }
    let n = 0;
    for (const v of stale) {
      const log = readLogTail(this.deps.home, v.id);
      const r = await this.deps.op({
        op: "exec.finish",
        id: v.id,
        runner: v.runner,
        outcome: "interrupted",
        tail_b64: log?.tail.toString("base64") ?? "",
        total_bytes: log?.total ?? 0,
        ...(log === undefined ? {} : { log_path: log.path }),
      });
      if (r.ok) n++;
      else this.deps.log(`finishing ${v.id} as interrupted: ${r.error.message}`);
    }
    return n;
  }
}

// ---- the log ---------------------------------------------------------------------------------

/**
 * The run's log directory under `home`, walked one component at a time and refused if any component
 * below `home` is a link: `~/.jkb/logs` is writable from the dev container, so a link planted there
 * (`exec` pointed at another host directory, say) would have main create, or read, the log wherever it
 * points. Every log access comes through here: `openLog` with `create` (a missing component is made),
 * and both readers (`openLogForReading`) without it (a missing one means there is no log). The leaf
 * is then opened `O_NOFOLLOW` (and `O_EXCL` to write). Between the check and the open is the residual
 * race, as for the daemon token (`daemon.ts`).
 */
function logDir(home: string, create: boolean): { dir: string } | { error: string } {
  const notPlain = { error: `${EXEC_LOG_DIR_IN_HOME} under the home is not a plain directory (a link?)` };
  let at = home;
  for (const part of EXEC_LOG_DIR_IN_HOME.split("/")) {
    at = join(at, part);
    try {
      if (!lstatSync(at).isDirectory()) return notPlain;
    } catch (e) {
      if (!create) return { error: `${at}: ${(e as { code?: string }).code ?? String(e)}` };
      try {
        mkdirSync(at, { mode: 0o700 });
      } catch {
        return notPlain;
      }
      if (!lstatSync(at).isDirectory()) return notPlain;
    }
  }
  return { dir: at };
}

/** The log path a request's output goes to. */
export function logPathFor(home: string, id: string): string {
  return join(home, EXEC_LOG_DIR_IN_HOME, `${id}.log`);
}

/** Open request `id`'s log for this run: a new file, mode 0600, never through a link. */
function openLog(home: string, id: string): { fd: number; path: string } | { error: string } {
  const dir = logDir(home, true);
  if ("error" in dir) return dir;
  const path = join(dir.dir, `${id}.log`);
  try {
    const fd = openSync(path, constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL | (constants.O_NOFOLLOW ?? 0), 0o600);
    return { fd, path };
  } catch (e) {
    return { error: `could not create ${path}: ${(e as { code?: string }).code ?? String(e)}` };
  }
}

/**
 * Open request `id`'s log to read it: through no link, neither in the directory (`logDir`) nor at the
 * leaf, and without blocking on anything but a regular file (the caller `fstat`s the fd).
 */
function openLogForReading(home: string, id: string): { fd: number; path: string } | { error: string; path: string } {
  const path = logPathFor(home, id);
  const dir = logDir(home, false);
  if ("error" in dir) return { error: dir.error, path };
  try {
    return { fd: openSync(path, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0)), path };
  } catch (e) {
    return { error: (e as { code?: string }).code ?? String(e), path };
  }
}

/** The last `EXEC_MAX_TAIL_BYTES` of request `id`'s log and its size, read without following a link. */
function readLogTail(home: string, id: string): { tail: Buffer; total: number; path: string } | undefined {
  const opened = openLogForReading(home, id);
  if ("error" in opened) return undefined;
  const { fd, path } = opened;
  try {
    const st = fstatSync(fd);
    if (!st.isFile()) return undefined;
    const len = Math.min(st.size, EXEC_MAX_TAIL_BYTES);
    const tail = Buffer.alloc(len);
    readSync(fd, tail, 0, len, st.size - len);
    return { tail, total: st.size, path };
  } catch {
    return undefined;
  } finally {
    closeSync(fd);
  }
}

/** The most of a log *Open full log* reads: its last 8 MiB. */
export const FULL_LOG_MAX_BYTES = 8 * 1024 * 1024;

/**
 * Request `id`'s whole log (its last `max` bytes) for the Output overlay's *Open full log*: read by
 * main, from the path main names itself (never one the renderer sent), without following a link and
 * without blocking on anything but a regular file. Its bytes decoded as UTF-8; the renderer escapes
 * them as it does every run's output.
 */
export function readFullLog(
  home: string,
  id: unknown,
  max: number = FULL_LOG_MAX_BYTES,
): { ok: true; value: ExecLog } | { ok: false; error: string } {
  if (execId(id) === undefined) return { ok: false, error: "not a run request id" };
  const opened = openLogForReading(home, id as string);
  if ("error" in opened) return { ok: false, error: `no log at ${opened.path}: ${opened.error}` };
  const { fd, path } = opened;
  try {
    const st = fstatSync(fd);
    if (!st.isFile()) return { ok: false, error: `${path} is not a regular file` };
    const len = Math.min(st.size, max);
    const buf = Buffer.alloc(len);
    readSync(fd, buf, 0, len, st.size - len);
    return { ok: true, value: { path, text: buf.toString("utf8"), totalBytes: st.size, skippedBytes: st.size - len } };
  } catch (e) {
    return { ok: false, error: `reading ${path}: ${String(e)}` };
  } finally {
    closeSync(fd);
  }
}

// ---- the stream ------------------------------------------------------------------------------

type Queued = { kind: "bytes"; bytes: Buffer } | { kind: "gap"; bytes: number };

/**
 * One run's output: to the log, to a 256 KiB ring (the row's tail), and to `exec.output` in order,
 * in chunks of at most `EXEC_MAX_CHUNK_BYTES`. Sends retry while the daemon is unreachable; what
 * waits is capped (`STREAM_BUFFER_BYTES`), and past it output goes to the log only, with one line in
 * the stream saying how much did not reach it and where it is — so the waiting session sees the gap
 * rather than a stream that merely looks complete.
 */
export class ExecStream {
  private readonly queue: Queued[] = [];
  private queued = 0;
  private inFlight: Queued | undefined;
  private pumping: Promise<void> | undefined;
  private stopped = false;
  private total = 0;
  private readonly ring: Buffer[] = [];
  private ringBytes = 0;
  private readonly log: { fd: number; path: string } | undefined;

  constructor(
    private readonly id: string,
    private readonly runner: string,
    private readonly deps: Pick<ExecRunnerDeps, "op" | "home" | "log">,
    private readonly t: { readonly retryMs: number; readonly maxRetryMs: number; readonly bufferBytes: number },
    withLog: boolean,
  ) {
    if (withLog) {
      const opened = openLog(deps.home, id);
      if ("error" in opened) deps.log(`${id}: no log: ${opened.error}`);
      else this.log = opened;
    }
  }

  /** Output as the terminal shows it. */
  push(data: string): void {
    const bytes = Buffer.from(data, "utf8");
    if (bytes.length === 0) return;
    this.total += bytes.length;
    if (this.log !== undefined) {
      try {
        writeSync(this.log.fd, bytes);
      } catch (e) {
        this.deps.log(`${this.id}: writing the log: ${String(e)}`);
      }
    }
    this.ring.push(bytes);
    this.ringBytes += bytes.length;
    while (this.ringBytes - (this.ring[0]?.length ?? 0) >= EXEC_MAX_TAIL_BYTES) this.ringBytes -= this.ring.shift()!.length;
    if (this.stopped) return;
    if (this.queued + bytes.length > this.t.bufferBytes) {
      const last = this.queue[this.queue.length - 1];
      if (last?.kind === "gap" && last !== this.inFlight) last.bytes += bytes.length;
      else this.queue.push({ kind: "gap", bytes: bytes.length });
    } else {
      this.queued += bytes.length;
      let rest = bytes;
      const last = this.queue[this.queue.length - 1];
      if (last?.kind === "bytes" && last !== this.inFlight && last.bytes.length < EXEC_MAX_CHUNK_BYTES) {
        const room = EXEC_MAX_CHUNK_BYTES - last.bytes.length;
        last.bytes = Buffer.concat([last.bytes, rest.subarray(0, room)]);
        rest = rest.subarray(room);
      }
      for (let i = 0; i < rest.length; i += EXEC_MAX_CHUNK_BYTES) this.queue.push({ kind: "bytes", bytes: rest.subarray(i, i + EXEC_MAX_CHUNK_BYTES) });
    }
    this.pumping ??= this.pump().finally(() => (this.pumping = undefined));
  }

  /** The tail the row keeps: the last `EXEC_MAX_TAIL_BYTES`. */
  tail(): Buffer {
    const all = Buffer.concat(this.ring);
    return all.subarray(Math.max(0, all.length - EXEC_MAX_TAIL_BYTES));
  }

  private notice(bytes: number): Buffer {
    const where = this.log === undefined ? "no log could be written" : `the full output is in ${this.log.path}`;
    return Buffer.from(`\r\n[jkb: ${bytes} bytes of output did not reach this stream while jkb serve could not take them; ${where}]\r\n`);
  }

  /** `op`, retried while the daemon is unreachable or busy. */
  private async send(request: OpRequest): Promise<Outcome<OpResponse>> {
    let pause = this.t.retryMs;
    for (;;) {
      const r = await this.deps.op(request);
      if (r.ok || !transient(r.error)) return r;
      await sleep(pause);
      pause = Math.min(pause * 2, this.t.maxRetryMs);
    }
  }

  private async pump(): Promise<void> {
    while (this.queue.length > 0 && !this.stopped) {
      const item = this.queue[0]!;
      this.inFlight = item;
      const bytes = item.kind === "bytes" ? item.bytes : this.notice(item.bytes);
      const r = await this.send({ op: "exec.output", id: this.id, runner: this.runner, chunk_b64: bytes.toString("base64") });
      this.inFlight = undefined;
      if (!r.ok && r.error.code !== "queue_full") {
        // Not ours to report on any more (another runner, a request that ended): the log is the record.
        this.deps.log(`${this.id}: output is going to the log only: ${r.error.message}`);
        this.stopped = true;
        this.queue.length = 0;
        this.queued = 0;
        return;
      }
      this.queue.shift();
      if (item.kind === "bytes") this.queued -= item.bytes.length;
    }
  }

  /** The run ended: send what waits, then `exec.finish`, retried until it is taken. */
  async finish(outcome: string, exitStatus: number | undefined): Promise<void> {
    while (this.pumping !== undefined) await this.pumping;
    if (this.log !== undefined) {
      try {
        closeSync(this.log.fd);
      } catch {
        // Closed already.
      }
    }
    const r = await this.send({
      op: "exec.finish",
      id: this.id,
      runner: this.runner,
      outcome,
      ...(exitStatus === undefined ? {} : { exit_status: exitStatus }),
      tail_b64: this.tail().toString("base64"),
      total_bytes: this.total,
      ...(this.log === undefined ? {} : { log_path: this.log.path }),
    });
    if (!r.ok) this.deps.log(`${this.id}: exec.finish was refused: ${r.error.message}`);
  }
}

// ---- the real machine ------------------------------------------------------------------------

/**
 * This boot's identity, so a runner name from an earlier boot is known to be dead whatever its pid:
 * Linux's `boot_id`, macOS's `kern.boottime` seconds, or the boot time to the minute.
 */
export function bootId(): string {
  try {
    const id = readFileSync("/proc/sys/kernel/random/boot_id", "utf8").trim();
    if (/^[0-9a-f-]{8,64}$/.test(id)) return id;
  } catch {
    // Not Linux.
  }
  try {
    const out = execFileSync("/usr/sbin/sysctl", ["-n", "kern.boottime"], { encoding: "utf8", timeout: 5_000 });
    const sec = /sec = (\d+)/.exec(out)?.[1];
    if (sec !== undefined) return `t${sec}`;
  } catch {
    // No sysctl.
  }
  return `m${Math.round((Date.now() / 1000 - uptime()) / 60)}`;
}

/** `jkb exec pin` by the host jkb at `home`'s `HOST_JKB_IN_HOME`, run by `run` (`machineRunner`). */
export function machinePin(home: string, run: RunFile): (hostDir: string) => Promise<PinAnswer> {
  const jkb = join(home, HOST_JKB_IN_HOME);
  return async (hostDir) => {
    try {
      accessSync(jkb, constants.X_OK);
      if (!statSync(jkb).isFile()) throw new Error("not a file");
    } catch {
      return { kind: "error", message: `no jkb at ${jkb} — scripts/setup.sh installs it; the pin is recomputed only by the host's own jkb` };
    }
    const r = await run(jkb, ["--json", "exec", "pin", "--dir", hostDir], PIN_TIMEOUT_MS);
    return parsePinOutput(r.code, r.stdout, r.stderr);
  };
}

/**
 * `jkb exec pin --commit <sha>` by the host jkb: the pin of a clean checkout of `sha`, its objects
 * copied from `hostDir`'s repository or the clean clone (`cloneDir`) and verified. What a chain's
 * `base` step is approved with.
 */
export function machinePinCommit(home: string, run: RunFile, cloneDir: string): (hostDir: string, sha: string) => Promise<PinAnswer> {
  const jkb = join(home, HOST_JKB_IN_HOME);
  return async (hostDir, sha) => {
    if (!hostJkbOk(jkb)) return { kind: "error", message: `no jkb at ${jkb} — scripts/setup.sh installs it` };
    if (!/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(sha)) return { kind: "error", message: `${sha} is not a commit id` };
    const r = await run(jkb, ["--json", "exec", "pin", "--dir", hostDir, "--commit", sha, ...(isDir(cloneDir) ? ["--objects-from", cloneDir] : [])], PIN_TIMEOUT_MS);
    return parsePinOutput(r.code, r.stdout, r.stderr);
  };
}

/**
 * `jkb exec base` by the host jkb, the clean clone (`cloneDir`) consulted when the remote cannot be
 * asked. `offline`: `--offline`, which asks nothing of the network — only the clean clone's
 * `origin/main` can answer (every preview's base, never shown as verified). `timeoutMs`: when the
 * process is stopped (`BASE_TIMEOUT_MS` unless given; the review's live ask gives its deadline's).
 */
export function machineBase(
  home: string,
  run: RunFile,
  cloneDir: string,
): (hostDir: string, options?: BaseOptions) => Promise<BaseAnswer> {
  const jkb = join(home, HOST_JKB_IN_HOME);
  return async (hostDir, options) => {
    if (!hostJkbOk(jkb)) return { state: "unverified", message: `no jkb at ${jkb}` };
    const trust = trustedRemotes(home).flatMap((url) => ["--trust", url]);
    const r = await run(
      jkb,
      [
        "--json", "exec", "base", "--dir", hostDir,
        ...(isDir(cloneDir) ? ["--clone", cloneDir] : []),
        ...trust,
        ...(options?.offline === true ? ["--offline"] : []),
      ],
      options?.timeoutMs ?? BASE_TIMEOUT_MS,
    );
    return parseBaseOutput(r.code, r.stdout, r.stderr);
  };
}

/** `jkb exec diff` by the host jkb, the clean clone offered as a second source of the base's objects. */
export function machineDiff(home: string, run: RunFile, cloneDir: string): (hostDir: string, base: string, program?: string) => Promise<DiffAnswer> {
  const jkb = join(home, HOST_JKB_IN_HOME);
  return async (hostDir, base, program) => {
    if (!hostJkbOk(jkb)) return { state: "error", message: `no jkb at ${jkb}` };
    const r = await run(
      jkb,
      [
        "--json", "exec", "diff", "--dir", hostDir, "--base", base, "--max", String(EXEC_DIFF_MAX_BYTES),
        ...(isDir(cloneDir) ? ["--objects-from", cloneDir] : []),
        ...(program === undefined ? [] : ["--program", program]),
      ],
      PIN_TIMEOUT_MS,
    );
    return parseDiffOutput(r.code, r.stdout, r.stderr);
  };
}

/**
 * The remotes the operator trusts beyond the clean clone's: one URL per line of
 * `~/.jkb/trusted-remotes` under the ACCOUNT's home (blank lines and `#` comments skipped). The dev
 * container mounts only `~/.jkb/claude-memory` and `~/.jkb/logs`, so it cannot write this file; it
 * is read without following a link, and anything not a plain file reads as no list.
 */
export function trustedRemotes(home: string): string[] {
  const path = join(home, TRUSTED_REMOTES_IN_HOME);
  let fd: number;
  try {
    fd = openSync(path, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0));
  } catch {
    return [];
  }
  try {
    const st = fstatSync(fd);
    if (!st.isFile() || st.size > 64 * 1024) return [];
    const buf = Buffer.alloc(st.size);
    readSync(fd, buf, 0, st.size, 0);
    return buf
      .toString("utf8")
      .split("\n")
      .map((l) => l.trim())
      .filter((l) => l !== "" && !l.startsWith("#") && !l.startsWith("-"));
  } finally {
    closeSync(fd);
  }
}

/** The operator's list of trusted remotes, under the account's home. */
export const TRUSTED_REMOTES_IN_HOME = ".jkb/trusted-remotes";

/** Whether the host `jkb` at `jkb` is an executable file. */
export function hostJkbOk(jkb: string): boolean {
  try {
    accessSync(jkb, constants.X_OK);
    return statSync(jkb).isFile();
  } catch {
    return false;
  }
}

/** Whether `path` is a directory (links followed). */
export function isDir(path: string): boolean {
  try {
    return statSync(path).isDirectory();
  } catch {
    return false;
  }
}

/** How much of a program file the queue shows. */
export const PROGRAM_SHOWN_BYTES = 256 * 1024;

/**
 * The program file at `path` as the queue shows it, read without following a link: a link is shown
 * as one (its target's text), never read through.
 */
export function readProgramFile(path: string): ProgramFile {
  let st;
  try {
    st = lstatSync(path);
  } catch {
    return { path, kind: "absent" };
  }
  if (st.isSymbolicLink()) {
    try {
      return { path, kind: "link", target: readlinkSync(path) };
    } catch {
      return { path, kind: "absent" };
    }
  }
  if (!st.isFile()) return { path, kind: "other" };
  let fd: number;
  try {
    fd = openSync(path, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0));
  } catch {
    return { path, kind: "absent" };
  }
  try {
    const f = fstatSync(fd);
    if (!f.isFile()) return { path, kind: "other" };
    const len = Math.min(f.size, PROGRAM_SHOWN_BYTES);
    const buf = Buffer.alloc(len);
    const n = readSync(fd, buf, 0, len, 0);
    return { path, kind: "file", text: buf.subarray(0, n).toString("utf8"), truncated: f.size > PROGRAM_SHOWN_BYTES };
  } finally {
    closeSync(fd);
  }
}

/** A bare program name, found as run.sh finds its own: each absolute line of path-keep, then its fixed PATH. */
export function machineFindProgram(home: string): (name: string) => string | undefined {
  return (name) => {
    if (name.includes("/") || name === "") return undefined;
    let keep: string | undefined;
    try {
      keep = readFileSync(join(home, PATH_KEEP_IN_HOME), "utf8");
    } catch {
      keep = undefined;
    }
    for (const dir of dockerSearchPath(keep)) {
      const file = join(dir, name);
      try {
        accessSync(file, constants.X_OK);
        if (statSync(file).isFile()) return file;
      } catch {
        // Not here.
      }
    }
    return undefined;
  };
}
