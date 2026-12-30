//! The Work floor's feed, in the main process: one fetcher for each window, reading `work.floor`
//! for each distinct ask its views hold, and forwarding what changed.
//
// Cheap by construction. A read sends the `seq` it last got, and the daemon answers `{unchanged}`
// after two indexed lookups when nothing moved, so the steady state is one tiny read per ask every
// `MIN_GAP_MS`. Two views of one window asking the same thing share one fetch (the ask is the key);
// a window that is hidden says so and its fetcher stops until it is shown. A `busy` daemon backs the
// fetcher off 5 → 10 → 20 → 40 → 60 s, and the window is told once, with when the next try is, so it
// draws one line rather than a stream of errors.

import { decodeFloorAnswer, type Floor, type FloorAsk } from "@jkb/core";

import type { FloorFeedEvent } from "../shared/bridge";
import type { FeedOp } from "./topicFeeds";

/** The least time between two reads of one ask. */
export const MIN_GAP_MS = 5_000;
/** The longest a busy daemon backs a fetcher off. */
export const MAX_BACKOFF_MS = 60_000;

/** The key two asks share when they ask the same thing. */
export function askKey(ask: FloorAsk): string {
  const repos = [...(ask.repos ?? [])].sort();
  return JSON.stringify({ repos, session: ask.session ?? null });
}

/** The next back-off after `delay` on a busy answer: doubled, from `MIN_GAP_MS` up to `MAX_BACKOFF_MS`. */
export function nextBackoff(delay: number): number {
  return Math.min(MAX_BACKOFF_MS, Math.max(MIN_GAP_MS, delay * 2));
}

interface Watch {
  readonly ask: FloorAsk;
  refs: number;
  seq: string | undefined;
  floor: Floor | undefined;
  delay: number;
  busy: boolean;
}

interface Fetcher {
  readonly watches: Map<string, Watch>;
  visible: boolean;
  timer: ReturnType<typeof setTimeout> | undefined;
  running: boolean;
}

/** What the feed needs of its world, so a test can drive it. */
export interface FloorFeedOptions {
  readonly setTimer?: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  readonly clearTimer?: (t: ReturnType<typeof setTimeout>) => void;
  readonly log?: (message: string) => void;
}

/** Every window's floor fetcher. */
export class FloorFeed {
  private readonly fetchers = new Map<number, Fetcher>();
  private readonly setTimer: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  private readonly clearTimer: (t: ReturnType<typeof setTimeout>) => void;

  constructor(
    private readonly op: FeedOp,
    private readonly deliver: (owner: number, event: FloorFeedEvent) => void,
    private readonly options: FloorFeedOptions = {},
  ) {
    this.setTimer = options.setTimer ?? ((fn, ms) => setTimeout(fn, ms));
    this.clearTimer = options.clearTimer ?? ((t) => clearTimeout(t));
  }

  /**
   * Have `owner` hear the floor `ask` names. Answers its key, the one its events carry. A second
   * watch of the same ask shares the first's reads; one already read is delivered again at once.
   */
  watch(owner: number, ask: FloorAsk): string {
    const key = askKey(ask);
    const f = this.fetcher(owner);
    const w = f.watches.get(key);
    if (w !== undefined) {
      w.refs += 1;
      if (w.floor !== undefined) this.deliver(owner, { kind: "floor", key, floor: w.floor });
      return key;
    }
    f.watches.set(key, { ask: { ...(ask.repos === undefined ? {} : { repos: [...ask.repos] }), ...(ask.session === undefined ? {} : { session: ask.session }) }, refs: 1, seq: undefined, floor: undefined, delay: MIN_GAP_MS, busy: false });
    this.schedule(owner, f, 0);
    return key;
  }

  /** Stop one watch of `key`. The last one stops its reads. */
  unwatch(owner: number, key: string): void {
    const f = this.fetchers.get(owner);
    const w = f?.watches.get(key);
    if (f === undefined || w === undefined) return;
    w.refs -= 1;
    if (w.refs <= 0) f.watches.delete(key);
    if (f.watches.size === 0) this.closeAll(owner);
  }

  /** Whether `owner` is on screen: a hidden window reads nothing, and a shown one reads at once. */
  visible(owner: number, visible: boolean): void {
    const f = this.fetchers.get(owner);
    if (f === undefined || f.visible === visible) return;
    f.visible = visible;
    if (!visible) {
      if (f.timer !== undefined) this.clearTimer(f.timer);
      f.timer = undefined;
    } else {
      this.schedule(owner, f, 0);
    }
  }

  /** End `owner`'s fetcher (its window closed or reloaded), or every one. */
  closeAll(owner?: number): void {
    for (const [o, f] of this.fetchers) {
      if (owner !== undefined && o !== owner) continue;
      if (f.timer !== undefined) this.clearTimer(f.timer);
      this.fetchers.delete(o);
    }
  }

  private fetcher(owner: number): Fetcher {
    let f = this.fetchers.get(owner);
    if (f === undefined) {
      f = { watches: new Map(), visible: true, timer: undefined, running: false };
      this.fetchers.set(owner, f);
    }
    return f;
  }

  private schedule(owner: number, f: Fetcher, ms: number): void {
    if (!f.visible || f.running) return;
    if (f.timer !== undefined) this.clearTimer(f.timer);
    f.timer = this.setTimer(() => {
      f.timer = undefined;
      void this.tick(owner, f);
    }, ms);
  }

  /** One round: read every watch of the window, then wait the longest delay any asked for. */
  private async tick(owner: number, f: Fetcher): Promise<void> {
    if (this.fetchers.get(owner) !== f || !f.visible) return;
    f.running = true;
    let wait = MIN_GAP_MS;
    try {
      for (const [key, w] of [...f.watches]) {
        await this.read(owner, key, w);
        wait = Math.max(wait, w.delay);
      }
    } finally {
      f.running = false;
    }
    if (this.fetchers.get(owner) === f && f.watches.size > 0) this.schedule(owner, f, wait);
  }

  private async read(owner: number, key: string, w: Watch): Promise<void> {
    const out = await this.op({ op: "work.floor", ...w.ask, ...(w.seq === undefined ? {} : { since_seq: w.seq }) });
    if (!out.ok) {
      if (out.error.code === "busy") {
        w.delay = nextBackoff(w.busy ? w.delay : MIN_GAP_MS / 2);
        if (!w.busy) this.deliver(owner, { kind: "busy", key, retry_in_ms: w.delay });
        w.busy = true;
      } else {
        this.options.log?.(`work.floor: ${out.error.code}: ${out.error.message}`);
        this.deliver(owner, { kind: "error", key, message: out.error.message });
      }
      return;
    }
    w.delay = MIN_GAP_MS;
    const wasBusy = w.busy;
    w.busy = false;
    const answer = decodeFloorAnswer(out.value["floor"]);
    if (answer === undefined) {
      this.deliver(owner, { kind: "error", key, message: "the daemon's work.floor answer is malformed (a newer jkb?)" });
      return;
    }
    if (answer.kind === "unchanged" && w.floor !== undefined) {
      // A window told the daemon was busy is told it answers again.
      if (wasBusy) this.deliver(owner, { kind: "floor", key, floor: w.floor });
      return;
    }
    if (answer.kind === "unchanged") {
      // Unchanged, yet nothing was kept: read the whole floor next time.
      w.seq = undefined;
      return;
    }
    w.seq = answer.floor.seq;
    w.floor = answer.floor;
    this.deliver(owner, { kind: "floor", key, floor: answer.floor });
  }
}

/** A window's ask, checked: at most 64 repository keys and one session id, each a short string. */
export function floorAsk(v: unknown): FloorAsk {
  if (typeof v !== "object" || v === null || Array.isArray(v)) throw new Error("a floor ask is an object");
  const { repos, session, ...rest } = v as { repos?: unknown; session?: unknown };
  if (Object.keys(rest).length > 0) throw new Error(`a floor ask has no ${Object.keys(rest).join(", ")}`);
  const short = (s: unknown): s is string => typeof s === "string" && s.length > 0 && s.length <= 256;
  if (repos !== undefined && (!Array.isArray(repos) || repos.length > 64 || !repos.every(short))) throw new Error("a floor ask's repos are up to 64 repository keys");
  if (session !== undefined && !short(session)) throw new Error("a floor ask's session is a session id");
  return { ...(repos === undefined ? {} : { repos: repos as string[] }), ...(session === undefined ? {} : { session }) };
}
