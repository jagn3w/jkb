//! The prefetch of run requests' previews, in main (the Executions design, "A request's preview is
//! ready before the operator opens it"): *Review & run* lagged because its preview — the tree pinned
//! and compared, the program file read, the diff computed — ran only when the overlay opened. Main
//! now computes each pending request's preview as soon as it learns of the request, so the overlay
//! opens on it at once and only re-checks it (`ExecRunner.recheck`).
//
// - One request at a time, newest first, and only the newest `PREFETCHED_KEPT`: the preview spawns
//   host jkb and git over a whole tree, and the operator's own previews must not wait behind a queue.
// - Off the window's critical path: nothing here answers a window; it runs in the background.
// - A request that leaves `pending` is dropped, queued or kept.
//
// Main learns of requests from the run-request feed's hints (`learn`), and reads the pending list
// itself (`sync`) at startup, when a window starts listening, and after a gap in the feed.
//
// A chain is prefetched as one entry (`exec-chain-<n>`): its whole preview, which counts as one of
// the newest kept. Its steps are never prefetched on their own: the pending list's rows with a
// `chain` are skipped, and the chain is read from `exec.chain.list`. A chain sorts by its first
// step's number when that is known (from the list), and as the newest when only its hint was heard.

import { decodeExecChains, decodeExecRequests, execChainId, execId, type OpRequest, type OpResponse, type Outcome } from "@jkb/core";

import { PREFETCHED_KEPT, execNumber } from "./execRun";

/** What the prefetcher needs of the runner. */
export interface PrefetchRunner {
  prefetch(id: string): Promise<void>;
  forget(id: string): void;
  keptIds(): readonly string[];
}

export interface PrefetchDeps {
  op(request: OpRequest): Promise<Outcome<OpResponse>>;
  readonly runner: PrefetchRunner;
  log(message: string): void;
}

/** How many pages of the pending list a sync reads at most. */
const SYNC_PAGES = 20;

export class PreviewPrefetcher {
  /** The requests known to be pending. */
  private readonly pending = new Set<string>();
  /** The pending requests whose prefetch was run (finished or not kept): not run again. */
  private readonly done = new Set<string>();
  private draining = false;
  /** The request being prefetched now. */
  private current: string | undefined;
  private syncing: Promise<void> | undefined;
  private syncAgain = false;
  /** The feed's hints while a sync reads the pending list, by request: the latest state heard. */
  private heard: Map<string, string> | undefined;
  /** Each pending chain's place in the newest-first order: its first step's number. */
  private readonly chainOrder = new Map<string, number>();

  constructor(private readonly deps: PrefetchDeps) {}

  /** A hint from the feed: request `id` is now in `state`. */
  learn(rawId: unknown, state: string): void {
    const id = execId(rawId) ?? execChainId(rawId);
    if (id === undefined) return;
    // A chain heard of live is newer than every request known: it was filed just now.
    if (execChainId(id) !== undefined && state === "pending" && !this.chainOrder.has(id)) this.chainOrder.set(id, this.newestKnown() + 0.5);
    this.heard?.set(id, state);
    if (state === "pending") {
      this.pending.add(id);
      this.kick();
    } else {
      this.drop(id);
    }
  }

  /**
   * Read every pending request: the ones no longer pending are dropped, the new ones queued.
   * Coalesced: a sync asked for while one runs runs once more after it.
   */
  sync(): Promise<void> {
    if (this.syncing !== undefined) {
      this.syncAgain = true;
      return this.syncing;
    }
    this.syncing = (async () => {
      do {
        this.syncAgain = false;
        await this.syncOnce();
      } while (this.syncAgain);
    })().finally(() => (this.syncing = undefined));
    return this.syncing;
  }

  /** The order the queue is prefetched in, now: the newest pending requests not yet done, newest first. */
  queued(): string[] {
    return this.newest().filter((id) => !this.done.has(id));
  }

  private newest(): string[] {
    return [...this.pending].sort((a, b) => this.order(b) - this.order(a)).slice(0, PREFETCHED_KEPT);
  }

  /** Where `id` sorts: a request by its number, a chain by its first step's. */
  private order(id: string): number {
    return execChainId(id) === undefined ? execNumber(id) : (this.chainOrder.get(id) ?? 0);
  }

  private newestKnown(): number {
    let n = 0;
    for (const id of this.pending) n = Math.max(n, this.order(id));
    return n;
  }

  private drop(id: string): void {
    this.pending.delete(id);
    this.chainOrder.delete(id);
    this.done.delete(id);
    this.deps.runner.forget(id);
    // A request older than the newest `PREFETCHED_KEPT` may be among them now: one whose preview
    // is not kept (pushed out by newer ones, or overtaken) is prefetched again.
    const kept = new Set(this.deps.runner.keptIds());
    for (const d of [...this.done]) if (!kept.has(d) && d !== this.current) this.done.delete(d);
    this.kick();
  }

  private async syncOnce(): Promise<void> {
    // The hints heard while the list is read are newer than the pages they arrived after: a request
    // made after its page was read is not dropped, and one that left is not queued again.
    const heard = new Map<string, string>();
    this.heard = heard;
    try {
      await this.readPending(heard);
    } finally {
      this.heard = undefined;
    }
  }

  private async readPending(heard: ReadonlyMap<string, string>): Promise<void> {
    const seen = new Set<string>();
    const add = (): void => {
      for (const id of seen) if ((heard.get(id) ?? "pending") === "pending") this.pending.add(id);
      this.kick();
    };
    let after: number | undefined;
    for (let page = 0; ; page++) {
      const r = await this.deps.op({ op: "exec.list", state: "pending", ...(after === undefined ? {} : { after }) });
      if (!r.ok) {
        this.deps.log(`prefetching previews: reading the pending requests: ${r.error.message}`);
        return;
      }
      const read = decodeExecRequests(r.value);
      if (!read.ok) return;
      // A chain's steps are its chain's, prefetched with it below.
      for (const v of read.value.requests) if (v.state === "pending" && v.chain === undefined) seen.add(v.id);
      if (read.value.next === undefined) break;
      // Cut: what was not read is not known to have left, so nothing is dropped.
      if (page + 1 >= SYNC_PAGES) {
        await this.readPendingChains(seen);
        add();
        return;
      }
      after = read.value.next;
    }
    // The pending chains, read whole or not at all: a chain not known to have left is not dropped.
    const chainsRead = await this.readPendingChains(seen);
    const gone = (id: string): boolean => (chainsRead || execChainId(id) === undefined) && !seen.has(id) && heard.get(id) !== "pending";
    for (const id of [...this.pending]) if (gone(id)) this.drop(id);
    for (const id of this.deps.runner.keptIds()) if (gone(id)) this.drop(id);
    add();
  }

  /** Add every pending chain to `seen`, with its order; whether the list was read whole. */
  private async readPendingChains(seen: Set<string>): Promise<boolean> {
    let after: number | undefined;
    for (let page = 0; page < SYNC_PAGES; page++) {
      const r = await this.deps.op({ op: "exec.chain.list", state: "pending", ...(after === undefined ? {} : { after }) });
      if (!r.ok) {
        this.deps.log(`prefetching previews: reading the pending chains: ${r.error.message}`);
        return false;
      }
      const read = decodeExecChains(r.value);
      if (!read.ok) return false;
      for (const c of read.value.chains) {
        if (c.state !== "pending") continue;
        seen.add(c.id);
        const first = c.steps[0];
        if (first !== undefined) this.chainOrder.set(c.id, execNumber(first.id));
      }
      if (read.value.next === undefined) return true;
      after = read.value.next;
    }
    return false;
  }

  private kick(): void {
    if (this.draining) return;
    this.draining = true;
    void this.drain().finally(() => {
      this.draining = false;
      // A request learned of between the last pick and now.
      if (this.queued().length > 0) this.kick();
    });
  }

  private async drain(): Promise<void> {
    for (;;) {
      const next = this.queued()[0];
      if (next === undefined) return;
      this.done.add(next);
      this.current = next;
      try {
        await this.deps.runner.prefetch(next);
      } catch (e) {
        this.deps.log(`prefetching ${next}'s preview: ${e instanceof Error ? e.message : String(e)}`);
      } finally {
        this.current = undefined;
      }
    }
  }
}
