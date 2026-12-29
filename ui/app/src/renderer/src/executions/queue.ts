//! The request queue's rules, kept apart from React so they are tested without a window: what
//! Decline sends (never without a note), when Run may be clicked, the one-click gate both buttons
//! take synchronously, and how the history is gathered from `exec.list` pages.

import { EXEC_ENDED_STATES, decodeExecRequests, execId, type ExecView, type OpRequest, type OpResponse, type Outcome } from "@jkb/core";

import type { ExecChainPreview, ExecPreview } from "../../../shared/bridge";

/** `exec.decline` for `id` with `note`, or why not: a decline always tells the session what to ask instead. */
export function declineOp(id: string, note: string): { readonly ok: true; readonly request: OpRequest } | { readonly ok: false; readonly error: string } {
  if (execId(id) === undefined) return { ok: false, error: `not a run request id: ${id}` };
  const trimmed = note.trim();
  if (trimmed === "") return { ok: false, error: "A decline needs a note for the session: say what to ask for instead." };
  return { ok: true, request: { op: "exec.decline", id, note: trimmed } };
}

/** Whether Run may be clicked for this preview, and if not, why. */
export function runBlocked(preview: ExecPreview | undefined): string | undefined {
  if (preview === undefined) return "Reading what would run…";
  if (preview.request.state !== "pending") return `${preview.request.id} is ${preview.request.state}`;
  if (preview.problem !== undefined) return preview.problem;
  if (preview.hostDir === undefined) return "The directory could not be resolved";
  if (preview.nonce === undefined) return "This preview names no nonce for Run: restart the app";
  return undefined;
}

/** Why Run waits while a chain's prefetched preview is re-checked. */
export const CHAIN_RECHECKING = "Re-checking that every step is still what this preview shows…";

/** Why Run waits while the base a `base` step runs on is asked of the remote. */
export const CHAIN_BASE_CHECKING = "A step runs on the verified base; checking it…";

/**
 * Whether Run may be clicked for a chain's preview, and if not, why: no preview yet, one not yet
 * re-checked (`confirmed` false), a problem, a step not resolved, a `base` step whose base is not
 * verified (or whose pin on it is missing), or no nonce. Main holds the same rule
 * (`chainApprovalBlocked`), whatever this says.
 */
export function chainRunBlocked(preview: ExecChainPreview | undefined, confirmed: boolean): string | undefined {
  if (preview === undefined) return "Reading what each step would run…";
  if (!confirmed) return CHAIN_RECHECKING;
  if (preview.chain.state !== "pending") return `${preview.chain.id} is ${preview.chain.state}`;
  if (preview.problem !== undefined) return preview.problem;
  if (preview.steps.length === 0) return "No step could be previewed";
  const unresolved = preview.steps.find((s) => s.hostDir === undefined);
  if (unresolved !== undefined) return `Step ${unresolved.pos}'s directory could not be resolved`;
  const bases = preview.steps.filter((s) => s.pinMode === "base");
  if (bases.length > 0 && preview.baseSha === undefined) {
    const b = preview.base;
    if (b?.state === "unreached") return `A step runs on the verified base, and it could not be verified: ${b.why}`;
    if (b?.state === "unverified") return `A step runs on the verified base, and it could not be verified: ${b.message}`;
    return CHAIN_BASE_CHECKING;
  }
  if (bases.some((s) => s.basePin === undefined)) return "A step's pin on the verified base could not be computed";
  if (preview.nonce === undefined) return "This preview names no nonce for Run: restart the app";
  return undefined;
}

/** What a chain's Run names: the preview's nonce, and each step's directory and host program as shown. */
export function chainShown(preview: ExecChainPreview): { readonly preview: string; readonly steps: readonly { readonly hostDir: string; readonly program?: string }[] } {
  return {
    preview: preview.nonce ?? "",
    steps: preview.steps.map((s) => ({ hostDir: s.hostDir ?? "", ...(s.program === undefined ? {} : { program: s.program }) })),
  };
}

/**
 * One click per request: taken synchronously on click, before any await, so a double click — or Run
 * and Decline together — sends one thing. Released only when what it started failed.
 */
export class ClickGate {
  private readonly held = new Set<string>();

  take(id: string): boolean {
    if (this.held.has(id)) return false;
    this.held.add(id);
    return true;
  }

  release(id: string): void {
    this.held.delete(id);
  }

  holds(id: string): boolean {
    return this.held.has(id);
  }
}

/** The most pages of `exec.list` the queue reads at once (up to 100 requests a page). */
export const MAX_PAGES = 20;

/**
 * Requests listed, whether the read stopped at `MAX_PAGES` with more left unread (`cut`), and whether
 * any were left unread at all (`unread`: `cut`, or `enough` stopped the read early).
 */
export interface Listed {
  readonly requests: readonly ExecView[];
  readonly cut: boolean;
  readonly unread: boolean;
}

/**
 * Every request in `state` (or all), of one `session` when it names one, page by page, up to
 * `MAX_PAGES` — oldest first, or newest first when `newest` — stopping early once `enough` says the
 * rows read so far suffice.
 */
export async function listAll(
  op: (request: OpRequest) => Promise<Outcome<OpResponse>>,
  state: string | undefined,
  options: { readonly newest?: boolean; readonly session?: string; readonly enough?: (rows: readonly ExecView[]) => boolean } = {},
): Promise<Outcome<Listed>> {
  const out: ExecView[] = [];
  let after: number | undefined;
  for (let page = 0; page < MAX_PAGES; page++) {
    const r = await op({
      op: "exec.list",
      ...(options.session === undefined ? {} : { session: options.session }),
      ...(state === undefined ? {} : { state }),
      ...(after === undefined ? {} : { after }),
      ...(options.newest === true ? { newest_first: true } : {}),
    });
    if (!r.ok) return r;
    const d = decodeExecRequests(r.value);
    if (!d.ok) return d;
    out.push(...d.value.requests);
    if (d.value.next === undefined) return { ok: true, value: { requests: out, cut: false, unread: false } };
    if (options.enough?.(out) === true) return { ok: true, value: { requests: out, cut: false, unread: true } };
    after = d.value.next;
  }
  return { ok: true, value: { requests: out, cut: true, unread: true } };
}

/** How many requests the history shows. */
export const HISTORY_SHOWN = 50;

/** One entry of the history: a request, or a chain's ended steps under one row. */
export type HistoryEntry =
  | { readonly kind: "run"; readonly request: ExecView }
  | { readonly kind: "chain"; readonly chain: string; readonly steps: readonly ExecView[] };

/**
 * Ended requests as the history draws them, from a newest-first list: rows that share a `chain`
 * grouped under one chain entry, at the place of its newest step, its steps in their order.
 */
export function historyEntries(newestFirst: readonly ExecView[]): readonly HistoryEntry[] {
  const out: HistoryEntry[] = [];
  const chains = new Map<string, ExecView[]>();
  for (const v of newestFirst) {
    if (v.chain === undefined) {
      out.push({ kind: "run", request: v });
      continue;
    }
    const steps = chains.get(v.chain);
    if (steps !== undefined) {
      steps.push(v);
      continue;
    }
    const mine = [v];
    chains.set(v.chain, mine);
    out.push({ kind: "chain", chain: v.chain, steps: mine });
  }
  for (const steps of chains.values()) steps.sort((a, b) => (a.chain_pos ?? 0) - (b.chain_pos ?? 0));
  return out;
}

/** The requests of `entries`, each chain's steps with it. */
export function entryRows(entries: readonly HistoryEntry[]): readonly ExecView[] {
  return entries.flatMap((e) => (e.kind === "run" ? [e.request] : e.steps));
}

/**
 * The history from a newest-first read: requests that left the queue for good, at most `limit`
 * entries — a chain, every step of it, counting as one.
 */
export function history(newestFirst: readonly ExecView[], limit = HISTORY_SHOWN): readonly ExecView[] {
  return entryRows(historyEntries(newestFirst.filter((v) => EXEC_ENDED_STATES.includes(v.state))).slice(0, limit));
}

/** How many history entries `rows` make: a chain counting as one. */
function entriesOf(rows: readonly ExecView[]): number {
  return historyEntries(rows.filter((v) => EXEC_ENDED_STATES.includes(v.state))).length;
}

/** Whether a newest-first read holds enough of the history to show. */
export function historyFull(rows: readonly ExecView[]): boolean {
  return entriesOf(rows) >= HISTORY_SHOWN;
}

/**
 * How each line of a unified diff is drawn: `diff `, `index `, `---` and `+++` are a file's header
 * only between its `diff ` line and its first `@@`; inside a hunk a line starting `+++` is an added
 * `++…` line, and `---` a removed `--…` one.
 */
export function diffLineKinds(lines: readonly string[]): readonly ("meta" | "hunk" | "add" | "del" | "ctx")[] {
  let header = false;
  return lines.map((line) => {
    if (line.startsWith("diff ")) {
      header = true;
      return "meta";
    }
    if (line.startsWith("@@")) {
      header = false;
      return "hunk";
    }
    if (header) return "meta";
    if (line.startsWith("+")) return "add";
    if (line.startsWith("-")) return "del";
    return "ctx";
  });
}
