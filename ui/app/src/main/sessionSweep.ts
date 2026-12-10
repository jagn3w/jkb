//! The container's session sweep, asked for by the app (the Sessions tab design, "A dead session is
//! proved ended, so Resume appears without waiting"; the session registry design, "A sweep can be
//! asked for, not only run at a start").
//
// Plain Node (no Electron), so it is tested with a stand-in for the headless run. Everything outside
// it is injected for the same reason.
//
// A killed `claude` sends no `SessionEnd`, and only a sweep from its own instance can prove its process
// gone. So main runs `jkb notify sweep` headless IN THE CONTAINER, on the path run requests use
// (`TerminalHost.runHeadless`): once at app start, once the container is up, and again whenever the
// Sessions tab's *Live elsewhere* asks (*Check again*). The app runs no program on the host for it.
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
  log(message: string): void;
  readonly timeoutMs?: number;
}

/**
 * The asked-for sweeps. One runs at a time: a second ask while one runs gets that one's answer, since
 * a sweep that started after the ask began would prove nothing more. The start's sweep runs once per
 * app run (`atStart`), and every window asking for it gets the same answer, to re-read after.
 */
export class SessionSweeper {
  private running: Promise<SweepAnswer> | undefined;
  private start: Promise<SweepAnswer> | undefined;

  constructor(private readonly deps: SweepDeps) {}

  /**
   * The sweep at app start: once the container is up (asked of the kit), run once; a container that
   * is not running is answered as such and nothing runs. The same promise for every caller.
   */
  atStart(): Promise<SweepAnswer> {
    this.start ??= (async (): Promise<SweepAnswer> => {
      let up: boolean;
      try {
        up = await this.deps.containerRunning();
      } catch (e) {
        up = false;
        this.deps.log(`the start's session sweep: could not ask whether the container runs: ${e instanceof Error ? e.message : String(e)}`);
      }
      if (!up) return { ok: false, error: "the container is not running, so its sessions were not swept" };
      return this.sweep();
    })();
    return this.start;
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
