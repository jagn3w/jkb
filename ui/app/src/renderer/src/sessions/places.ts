//! Each session's checkout as main reads it from git's files — its branch and repo, the caller's
//! reading `session.summary` is given (the Sessions tab design, "The header's branch is the
//! checkout's current branch") — and which sessions a summary reads, and when. Kept apart from React
//! so both rules are tested without a window.
//
// The branch is only ever the caller's reading (summary.rs's module doc): nothing here takes one from
// a session's tasks. A checkout that switches branches is read again, so the header follows it.

import type { GitPlace, SessionHint } from "@jkb/core";

import { directoryGone } from "./workspace";

/** How often the shown live session's checkout is read again. */
export const PLACE_REREAD_MS = 30_000;
/** How often the sessions on screen are summarized again, besides Refresh, a selection, and a request of the shown session moving. */
export const SUMMARY_REREAD_MS = 60_000;

/** A checkout's reading, with when it was taken. */
export type PlaceRead =
  | { readonly ok: true; readonly place: GitPlace; readonly at: number }
  /**
   * The latest read failed (`gone`: the directory no longer exists). `last` is the last reading that
   * worked, kept so the header can still say the branch, as last seen at that time.
   */
  | { readonly ok: false; readonly gone: boolean; readonly at: number; readonly last: { readonly place: GitPlace; readonly at: number } | null };

/** What main's `sessions.place` answers. */
export type PlaceAnswer = { readonly ok: true; readonly value: GitPlace } | { readonly ok: false; readonly error: string };

/** A reading after `was`: the new place, or the failure keeping the last place that was read. */
export function placeAfter(was: PlaceRead | undefined, cwd: string, answer: PlaceAnswer, at: number): PlaceRead {
  if (answer.ok) return { ok: true, place: answer.value, at };
  const last = was === undefined ? null : was.ok ? { place: was.place, at: was.at } : was.last;
  return { ok: false, gone: directoryGone(cwd, answer.error), at, last };
}

/** The place a reading says, now or as last seen: the current one, else the last that worked. */
export function placeOf(p: PlaceRead | undefined): { readonly place: GitPlace; readonly at: number; readonly current: boolean } | undefined {
  if (p === undefined) return undefined;
  if (p.ok) return { place: p.place, at: p.at, current: true };
  return p.last === null ? undefined : { place: p.last.place, at: p.last.at, current: false };
}

/** What a summary is told of a session's checkout: its branch and repo as last read, if ever. */
export function hintOf(row: { readonly session: string; readonly cwd: string }, p: PlaceRead | undefined): SessionHint {
  const seen = placeOf(p);
  if (seen === undefined) return { session: row.session };
  return { session: row.session, repo: seen.place.repo, ...(seen.place.branch === null ? {} : { branch: seen.place.branch }) };
}

/**
 * The checkouts, read again by directory, with at most one read in flight per directory: a directory
 * asked again while it is being read waits for that read rather than starting another.
 */
export class PlaceReader {
  private readings: ReadonlyMap<string, PlaceRead> = new Map();
  private readonly inFlight = new Map<string, Promise<void>>();

  constructor(
    private readonly read: (cwd: string) => Promise<PlaceAnswer>,
    private readonly now: () => number = Date.now,
  ) {}

  /** Every reading so far, by directory. */
  get places(): ReadonlyMap<string, PlaceRead> {
    return this.readings;
  }

  /** Read `dirs` again (empty ones are skipped); resolves once each has its new reading. */
  async reread(dirs: readonly string[]): Promise<ReadonlyMap<string, PlaceRead>> {
    const waits: Promise<void>[] = [];
    for (const cwd of new Set(dirs)) {
      if (cwd === "") continue;
      let wait = this.inFlight.get(cwd);
      if (wait === undefined) {
        wait = this.read(cwd).then(
          (answer) => this.land(cwd, answer),
          (e: unknown) => this.land(cwd, { ok: false, error: e instanceof Error ? e.message : String(e) }),
        );
        this.inFlight.set(cwd, wait);
        void wait.finally(() => this.inFlight.delete(cwd));
      }
      waits.push(wait);
    }
    await Promise.all(waits);
    return this.readings;
  }

  private land(cwd: string, answer: PlaceAnswer): void {
    const next = new Map(this.readings);
    next.set(cwd, placeAfter(this.readings.get(cwd), cwd, answer, this.now()));
    this.readings = next;
  }
}

/** Why the sessions are summarized again. */
export type SummaryTrigger =
  /** Refresh, a selection, More sessions opening, or the timer: every session on screen. */
  | "screen"
  /** A request moved: only the shown session, whose rail and Work show it. */
  | "request";

/**
 * Which sessions a summary reads: only those on screen — the strip's, the one shown, and, while More
 * sessions is open, the ones it lists — and for a request moving, only the one shown. Summarizing
 * every named session on every request change queued History's own read behind it on the daemon's
 * one writer thread (measured 2026-12-17: History hung about 10 s on open).
 */
export function summaryTargets(trigger: SummaryTrigger, screen: readonly string[], shown: string | undefined): readonly string[] {
  if (trigger === "request") return shown === undefined ? [] : [shown];
  return [...new Set(shown === undefined ? screen : [...screen, shown])];
}

/** A summary to send: its sessions, and whether their checkouts are read again first. */
export type SummaryAsk = { readonly targets: readonly string[]; readonly reread: boolean };

/**
 * At most one `session.summary` in flight. A trigger while one is in flight sends nothing: its
 * sessions join a pending set, and when the answer arrives the pending set is sent once, as one
 * request. Measured 2026-12-24 (`jkb serve` op log): each run-request move fired another summary,
 * and two or three queued back to back on the daemon, one waiting 16 s and then running its own
 * 11 s; coalesced, that burst is one running and one pending.
 *
 * Which answer may replace which is still the caller's generation rule (an older answer never
 * replaces a newer one); this only decides when a request is sent.
 */
export class SummaryCoalescer {
  private flying = false;
  private pending = new Set<string>();
  private pendingReread = false;

  /**
   * A trigger asks for `targets`: send them now (nothing is in flight), or wait for the flight to
   * land. Asking for nothing sends nothing.
   */
  ask(targets: readonly string[], reread: boolean): { readonly send: SummaryAsk } | "wait" {
    if (targets.length === 0) return "wait";
    if (!this.flying) {
      this.flying = true;
      return { send: { targets: [...new Set(targets)], reread } };
    }
    for (const t of targets) this.pending.add(t);
    this.pendingReread ||= reread;
    return "wait";
  }

  /** The flight landed (or failed): the pending sessions to send next, as one request, or none. */
  done(): SummaryAsk | undefined {
    if (this.pending.size === 0) {
      this.flying = false;
      return undefined;
    }
    const next = { targets: [...this.pending], reread: this.pendingReread };
    this.pending = new Set();
    this.pendingReread = false;
    return next;
  }
}
