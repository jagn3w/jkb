//! The Container tab's actions, run headless by main (the integrated terminal design, "The drawer is
//! gone: shells have their own tab, and Container actions run headless").
//
// Plain Node (no Electron), so it is tested with a stand-in for the headless run. Everything outside
// it is injected for the same reason.
//
// A button names an action; main builds the kit's `run.sh <flag>` (`ContainerKit.spec`) and runs it
// on the path run requests use (`TerminalHost.runHeadless`: a fixed-size PTY no window owns, sees or
// writes to, whose output main reads itself). Each run is a status row — its exit and duration — and
// its output is kept (the last `OUTPUT_MAX` characters) for *Output*, which opens it on demand and
// follows it live while it runs. Nothing switches tab or opens a terminal.

import { CONTAINER_ACTIONS, isContainerAction, type ContainerAction, type ContainerResult } from "@jkb/core";

import { NO_OUTPUT, appendOutput, type ContainerOutput, type ContainerRunEvent, type ContainerRunView } from "../shared/containerRun";
import type { TerminalSpec } from "../shared/terminal";
import type { OnceHandle, OnceRun } from "./terminals";

/** How many runs the tab's rows show: the newest, finished or not. */
export const KEEP_RUNS = 10;

/** How long a stopped run's process group has after SIGTERM before SIGKILL. */
export const STOP_GRACE_MS = 10_000;

export interface ContainerRunsDeps {
  /** The kit's spec for `action` (`ContainerKit.spec`), which checks the action. */
  spec(action: unknown): Promise<ContainerResult<TerminalSpec>>;
  /** Run `spec` headless, once (`TerminalHost.runHeadless`). */
  runHeadless(spec: TerminalSpec, run: OnceRun): void;
  /** Tell every window. */
  emit(event: ContainerRunEvent): void;
  /** An action was handed out: a build, stop or restart may replace the container's boot (`SessionSweeper.changing`). */
  changing(): void;
  readonly now?: () => number;
}

interface Run {
  view: ContainerRunView;
  output: ContainerOutput;
  /** The started program, for *Stop*; `undefined` until it opens. */
  handle?: OnceHandle;
}

/**
 * The runs, newest first, and at most one running: a second action while one runs is refused, as the
 * tab's one-at-a-time gate (`ActionGate`) refuses it on the click. Two `run.sh`s against one container
 * would race.
 */
export class ContainerRuns {
  private readonly runs: Run[] = [];
  private nextId = 1;
  /** Taken from the ask until its run has ended or failed to start. */
  private busy = false;

  constructor(private readonly deps: ContainerRunsDeps) {}

  private now(): number {
    return this.deps.now?.() ?? Date.now();
  }

  /**
   * Run `action` headless. Answers its row once it has started (or failed to), or why it was not
   * asked for at all: not an action, no kit, another action running.
   */
  async start(action: unknown): Promise<ContainerResult<ContainerRunView>> {
    if (!isContainerAction(action)) return { ok: false, error: `not a container action: ${JSON.stringify(action)}` };
    if (this.busy) return { ok: false, error: "another container action is running; wait for it to finish" };
    this.busy = true;
    let spec: ContainerResult<TerminalSpec>;
    try {
      spec = await this.deps.spec(action);
    } catch (e) {
      spec = { ok: false, error: e instanceof Error ? e.message : String(e) };
    }
    if (!spec.ok) {
      this.busy = false;
      return spec;
    }
    this.deps.changing();
    const run: Run = {
      view: { id: this.nextId++, action, label: labelOf(action), startedAt: this.now(), endedAt: null, exitCode: null, signal: null, error: null, stopped: false },
      output: NO_OUTPUT,
    };
    this.runs.unshift(run);
    this.runs.splice(KEEP_RUNS);
    const settle = (view: Partial<ContainerRunView>): void => {
      run.view = { ...run.view, endedAt: this.now(), ...view };
      this.busy = false;
      this.deps.emit({ kind: "run", run: run.view });
    };
    const once: OnceRun = {
      env: {},
      onOpen: (handle) => {
        run.handle = handle;
        this.deps.emit({ kind: "run", run: run.view });
      },
      onData: (data) => {
        const from = run.output.end;
        run.output = appendOutput(run.output, from, data);
        this.deps.emit({ kind: "output", id: run.view.id, from, data });
      },
      onExit: ({ exitCode, signal }) => settle({ exitCode, signal: signal ?? null }),
      onFail: (error) => settle({ error }),
    };
    try {
      this.deps.runHeadless(spec.value, once);
    } catch (e) {
      once.onFail(e instanceof Error ? e.message : String(e));
    }
    return { ok: true, value: run.view };
  }

  /**
   * *Stop* on a running row: its process group gets SIGTERM, then SIGKILL after `STOP_GRACE_MS`
   * (`OnceHandle.stop`). Its row says it was stopped, and its exit ends it as any exit does — which is
   * what releases the one-at-a-time gate, here and in the tab. An error for a run that is not running.
   */
  stop(id: unknown): ContainerResult<ContainerRunView> {
    const run = this.runs.find((r) => r.view.id === id);
    if (run === undefined || run.view.endedAt !== null || run.handle === undefined) return { ok: false, error: "that run is not running" };
    if (!run.view.stopped) {
      run.view = { ...run.view, stopped: true };
      this.deps.emit({ kind: "run", run: run.view });
      void run.handle.stop(STOP_GRACE_MS);
    }
    return { ok: true, value: run.view };
  }

  /** Every kept run's row, newest first. */
  list(): ContainerRunView[] {
    return this.runs.map((r) => r.view);
  }

  /** A run's output as kept, for *Output*; an error for a run no longer kept. */
  output(id: unknown): ContainerResult<ContainerOutput> {
    const run = this.runs.find((r) => r.view.id === id);
    return run === undefined ? { ok: false, error: "that run's output is no longer kept" } : { ok: true, value: run.output };
  }
}

function labelOf(action: ContainerAction): string {
  return CONTAINER_ACTIONS.find((a) => a.id === action)?.label ?? action;
}
