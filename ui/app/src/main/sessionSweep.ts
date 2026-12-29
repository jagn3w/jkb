//! The container's session sweep, asked for by the app (the Sessions tab design, "A dead session is
//! proved ended, so Resume appears without waiting"; the session registry design, "A sweep can be
//! asked for, not only run at a start").
//
// Plain Node (no Electron), so it is tested with a stand-in for the headless run. Everything outside
// it is injected for the same reason.
//
// A killed `claude` sends no `SessionEnd`, and only a sweep from its own instance can prove its process
// gone. So main runs `jkb notify sweep` headless IN THE CONTAINER, on the path run requests use
// (`TerminalHost.runHeadless`): each time the container is seen coming up (at app start if it is
// already up, else once it is, and after a rebuild or restart from the app), and whenever the Sessions
// tab's *Live elsewhere* asks (*Check again*). The app runs no program on the host for it.
//
// The binary is the container's pinned one, `$JKB_HOOK_BIN` (root-owned, the one the managed hooks
// and the run-request forwarder run outside the sandbox with the credential readable), never a `jkb`
// found on a PATH the sandbox can write. Without it nothing runs: no fallback.

import type { SweepAnswer } from "../shared/bridge";
import type { TerminalRoots, TerminalSpec } from "../shared/terminal";
import type { OnceHandle, OnceRun } from "./terminals";

/**
 * What runs in the container: the pinned `jkb`, `notify sweep --json`. `exec`, so the run's exit is
 * the sweep's own.
 */
export const SWEEP_SCRIPT =
  '[ -n "${JKB_HOOK_BIN:-}" ] || { echo "jkb: JKB_HOOK_BIN is not set in this container, so there is no pinned jkb to sweep with" >&2; exit 127; }; ' +
  'exec "$JKB_HOOK_BIN" --json notify sweep';

/** How long a sweep may take, docker's start-up included, before it is stopped. Its own budget is ~2 s. */
export const SWEEP_TIMEOUT_MS = 30_000;

/** How long a stopped sweep's process gets before it is killed. */
export const SWEEP_KILL_GRACE_MS = 2_000;

/** The output kept for an answer: the sweep prints one line per session, so this is generous. */
export const SWEEP_OUTPUT_MAX = 64 * 1024;

/** The headless spec the sweep runs as: a container program, in the repos directory, which exists. */
export function sweepSpec(roots: TerminalRoots): TerminalSpec {
  return { target: "container", cwd: roots.containerRepos, argv: ["/bin/sh", "-c", SWEEP_SCRIPT], title: "jkb notify sweep" };
}

/**
 * The sessions a sweep's output names as ended: its `{"ended": [...]}` line (a PTY ends lines with
 * `\r\n`, and stderr is mixed in), or `undefined` when there is none.
 */
export function parseSwept(output: string): readonly string[] | undefined {
  for (const line of output.split(/\r?\n/).reverse()) {
    const t = line.trim();
    if (!t.startsWith("{")) continue;
    try {
      const v = JSON.parse(t) as unknown;
      if (typeof v === "object" && v !== null && Array.isArray((v as { ended?: unknown }).ended)) {
        const ended = (v as { ended: unknown[] }).ended;
        if (ended.every((s) => typeof s === "string")) return ended as string[];
      }
    } catch {
      // Not the sweep's line.
    }
  }
  return undefined;
}

/** The last few non-empty lines of a failed sweep's output, plain: what it is reported by. */
function tail(output: string, n = 4): string {
  return output
    .replace(/\x1b\[[0-9;?]*[A-Za-z]/g, "")
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter((l) => l !== "")
    .slice(-n)
    .join("\n");
}

export interface SweepDeps {
  readonly roots: TerminalRoots;
  /** Run `spec` headless, once (`TerminalHost.runHeadless`). */
  runHeadless(spec: TerminalSpec, run: OnceRun): void;
  /** Whether the dev container is running (the kit's `run.sh --status`). */
  containerRunning(): Promise<boolean>;
  /** A sweep run because the container came up has finished: every window re-reads the registry. */
  onSwept(answer: SweepAnswer): void;
  log(message: string): void;
  readonly timeoutMs?: number;
  /** How often the container is asked about while it is not known to be up. */
  readonly pollMs?: number;
  /** How long after a Container action a running answer may still be the old boot. */
  readonly settleMs?: number;
  readonly now?: () => number;
}

/** How often main asks whether the container is up, while it is not known to be. */
export const UP_POLL_MS = 60_000;

/** How long after a Container action is handed out a running container may still be the old boot. */
export const CHANGE_SETTLE_MS = 5 * 60_000;

/**
 * The asked-for sweeps. One runs at a time: a second ask while one runs gets that one's answer, since
 * a sweep that started after the ask began would prove nothing more.
 *
 * **A sweep runs each time the container is seen coming up** (the design's "at app start, once the
 * container is up"), not once per app run: an app opened before its container, or a container rebuilt
 * or restarted while the app runs, leaves the previous boot's sessions live until that boot's sweep
 * proves them gone. "Coming up" is a running container observed after one that was not, or not yet,
 * known to be: by main's own poll (`watch`, every `UP_POLL_MS`, only while it is not known to be up), by
 * every `--status` a window asks for (`observe`), and after any Container action main hands out
 * (`changing`: a build, stop or restart may replace the boot, so every running answer for
 * `CHANGE_SETTLE_MS` is swept, and the first after it). Each such sweep's answer goes to `onSwept`,
 * which tells every window to re-read.
 * Residual: a restart from outside the app, seen only as running before and after, is not noticed;
 * *Check again* covers it.
 */
export class SessionSweeper {
  private running: Promise<SweepAnswer> | undefined;
  /** The container's state as last observed: `undefined` until first asked. */
  private up: boolean | undefined;
  private timer: ReturnType<typeof setTimeout> | undefined;
  private stopped = false;
  /** Until when a running answer may still be the boot a Container action is replacing. */
  private settleUntil = 0;

  constructor(private readonly deps: SweepDeps) {}

  /** Start watching: ask now, and again every `pollMs` while the container is not known to be up. */
  watch(): void {
    this.stopped = false;
    void this.poll();
  }

  /** Stop watching (the app is quitting). */
  stop(): void {
    this.stopped = true;
    if (this.timer !== undefined) clearTimeout(this.timer);
    this.timer = undefined;
  }

  /**
   * The container was seen running or not. A running one after anything else starts a sweep, whose
   * answer goes to `onSwept`. While it is not known to be up, the poll continues.
   */
  observe(running: boolean): void {
    const was = this.up;
    // While a Container action may still be replacing the boot (`changing`), a running answer may be
    // the old boot: it is swept (harmless — a sweep ends only what it proves gone), but it is not yet
    // taken as up, so the poll goes on and the new boot is swept too once it runs.
    this.up = running && this.now() >= this.settleUntil;
    if (running && was !== true) {
      void this.sweep().then((answer) => this.deps.onSwept(answer));
    }
    this.schedule();
  }

  /**
   * A Container action was handed out: a build, stop or restart may replace the boot. Every running
   * answer for the next `CHANGE_SETTLE_MS` is swept, and the first one after it as well.
   */
  changing(): void {
    this.up = false;
    this.settleUntil = this.now() + (this.deps.settleMs ?? CHANGE_SETTLE_MS);
    this.schedule();
  }

  private now(): number {
    return this.deps.now?.() ?? Date.now();
  }

  private schedule(): void {
    if (this.stopped || this.up === true || this.timer !== undefined) return;
    this.timer = setTimeout(() => {
      this.timer = undefined;
      void this.poll();
    }, this.deps.pollMs ?? UP_POLL_MS);
  }

  private async poll(): Promise<void> {
    if (this.stopped) return;
    let up: boolean;
    try {
      up = await this.deps.containerRunning();
    } catch (e) {
      up = false;
      this.deps.log(`session sweep: could not ask whether the container runs: ${e instanceof Error ? e.message : String(e)}`);
    }
    if (!this.stopped) this.observe(up);
  }

  /** Run the sweep now (*Check again*), or join the one running. */
  sweep(): Promise<SweepAnswer> {
    this.running ??= this.runOnce().finally(() => {
      this.running = undefined;
    });
    return this.running;
  }

  private runOnce(): Promise<SweepAnswer> {
    return new Promise<SweepAnswer>((resolve) => {
      let output = "";
      let settled = false;
      let timer: ReturnType<typeof setTimeout> | undefined;
      const done = (answer: SweepAnswer): void => {
        if (settled) return;
        settled = true;
        if (timer !== undefined) clearTimeout(timer);
        if (!answer.ok) this.deps.log(`session sweep: ${answer.error}`);
        else if (answer.ended.length > 0) this.deps.log(`session sweep ended: ${answer.ended.join(", ")}`);
        resolve(answer);
      };
      const run: OnceRun = {
        env: {},
        onOpen: (handle: OnceHandle) => {
          timer = setTimeout(() => {
            void handle.stop(SWEEP_KILL_GRACE_MS);
            done({ ok: false, error: `the sweep did not finish within ${Math.round((this.deps.timeoutMs ?? SWEEP_TIMEOUT_MS) / 1000)}s` });
          }, this.deps.timeoutMs ?? SWEEP_TIMEOUT_MS);
        },
        onData: (data) => {
          if (output.length < SWEEP_OUTPUT_MAX) output += data.slice(0, SWEEP_OUTPUT_MAX - output.length);
        },
        onExit: ({ exitCode }) => {
          const ended = parseSwept(output);
          // A failing step still ended what it ended before it failed: say both.
          if (exitCode === 0 && ended !== undefined) done({ ok: true, ended });
          else done({ ok: false, error: tail(output) || `the sweep exited ${exitCode}`, ended: ended ?? [] });
        },
        onFail: (error) => done({ ok: false, error: `the sweep did not start: ${error}` }),
      };
      try {
        this.deps.runHeadless(sweepSpec(this.deps.roots), run);
      } catch (e) {
        run.onFail(e instanceof Error ? e.message : String(e));
      }
    });
  }
}
