//! How a placement sizes its terminals (the integrated terminal design, "The pane's size depends on
//! the window alone, so switching sessions never re-flows Claude").
//
// Pure (no DOM, no xterm: the measuring and the resizing are passed in), so the rules are tested
// without a window:
// - **Fit on settle.** A placement's terminals are measured once its area has stopped changing size
//   for `SETTLE_MS`, never on every pixel of a drag: each resize is a SIGWINCH, and Claude repaints
//   on each one.
// - **One size for every terminal of a placement.** The visible terminal is measured; every other
//   one takes the same cols and rows by `term.resize`, with no measuring (a hidden terminal is
//   `display:none`, which cannot be measured, and every terminal of a placement fills the same area).
// - **Open at size.** A terminal's program starts at the placement's size, waiting for the first
//   measurement if there has been none, rather than at xterm's 80x24 and re-flowing on its first fit.
// - A measurement that is zero, or the size already held, changes nothing.

import { isValidSize } from "../../../shared/terminal";

export interface Size {
  readonly cols: number;
  readonly rows: number;
}

/** How long a placement's area must hold one size before its terminals are fitted to it. */
export const SETTLE_MS = 200;

/** The timer functions `Settle` uses; the real ones by default, a fake clock in the tests. */
export interface Timers {
  set(run: () => void, ms: number): unknown;
  clear(handle: unknown): void;
}

const REAL_TIMERS: Timers = {
  set: (run, ms) => setTimeout(run, ms),
  clear: (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
};

/** Runs `run` once `delay` ms have passed with no further `poke`. */
export class Settle {
  private handle: unknown;
  private pending = false;

  constructor(
    private readonly run: () => void,
    private readonly delay: number = SETTLE_MS,
    private readonly timers: Timers = REAL_TIMERS,
  ) {}

  poke(): void {
    if (this.pending) this.timers.clear(this.handle);
    this.pending = true;
    this.handle = this.timers.set(() => {
      this.pending = false;
      this.run();
    }, this.delay);
  }

  dispose(): void {
    if (this.pending) this.timers.clear(this.handle);
    this.pending = false;
  }
}

/** Whether `size` is one a terminal can take: whole, nonzero, within main's bounds (`isValidSize`). */
export function usable(size: Size | undefined): size is Size {
  return size !== undefined && isValidSize(size.cols, size.rows);
}

/** What a placement needs of one of its terminals. */
export interface Member {
  /** The size the terminal would fit its view at, or `undefined` when it cannot be measured now. */
  measure(): Size | undefined;
  /** Take `size` (a no-op when it already has it). */
  resize(size: Size): void;
}

/**
 * One placement's terminals and their one size: the Shells tab's, or the Sessions pane's. The provider
 * says which terminals belong to it and which one is visible; the placement's view reports its
 * area's size changes (`changed`) and each terminal reports its xterm opening (`opened`).
 */
export class Bay<M extends Member = Member> {
  private size: Size | undefined;
  private waiters: ((size: Size) => void)[] = [];
  private readonly settle: Settle;

  constructor(
    /** Every terminal of this placement. */
    private readonly members: () => readonly M[],
    /** The one terminal on screen in this placement, if any. */
    private readonly visible: () => M | undefined,
    delay: number = SETTLE_MS,
    timers: Timers = REAL_TIMERS,
  ) {
    this.settle = new Settle(() => this.measure(), delay, timers);
  }

  /** The size every terminal of this placement has, once it has been measured. */
  get current(): Size | undefined {
    return this.size;
  }

  /** The size a terminal opening here starts at: now when known, else after the first measurement. */
  whenKnown(): Promise<Size> {
    const size = this.size;
    if (size !== undefined) return Promise.resolve(size);
    return new Promise((resolve) => this.waiters.push(resolve));
  }

  /**
   * The placement's area changed size. Measured once it settles; the very first measurement is not
   * delayed, since nothing is drawn at a size yet that it could re-flow.
   */
  changed(): void {
    if (this.size === undefined) this.measure();
    else this.settle.poke();
  }

  /** A terminal's xterm opened: the first one is what makes the first measurement possible. */
  opened(): void {
    if (this.size === undefined) this.measure();
  }

  /**
   * Measure the visible terminal and give every terminal here its size. Answers whether the size
   * changed: not when nothing could be measured (hidden, zero, fonts loading) or it is the same.
   */
  measure(): boolean {
    const measured = this.visible()?.measure();
    if (!usable(measured)) return false;
    const before = this.size;
    if (before !== undefined && before.cols === measured.cols && before.rows === measured.rows) return false;
    const size = { cols: measured.cols, rows: measured.rows };
    this.size = size;
    for (const m of this.members()) m.resize(size);
    const waiting = this.waiters;
    this.waiters = [];
    for (const resolve of waiting) resolve(size);
    return true;
  }

  dispose(): void {
    this.settle.dispose();
  }
}
