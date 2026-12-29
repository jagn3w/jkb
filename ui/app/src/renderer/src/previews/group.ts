//! The Previews strip's rows, as a pure function of what main said (the Code Factory Preview design):
//! the container's listeners grouped by the repository each one's process runs in, then by session
//! worktree, each row with its open forward when it has one.

import { isListenAddress, type Forward, type Listener } from "../../../shared/preview";

/** One listener as the strip shows it. */
export interface PreviewRow {
  readonly listener: Listener;
  /** Whether a preview can reach it: bound to loopback or a wildcard (never the container's own IP). */
  readonly forwardable: boolean;
  /** The forward open for its port, if any. */
  readonly forward: Forward | undefined;
}

/** The rows of one checkout: the repository's own directory (`checkout` null) or a session worktree. */
export interface CheckoutGroup {
  readonly checkout: string | null;
  readonly rows: readonly PreviewRow[];
}

/** A repository's rows; `repo` null is "Other": no process the probe could read, or one outside the repos. */
export interface RepoGroup {
  readonly repo: string | null;
  readonly checkouts: readonly CheckoutGroup[];
}

/** IPv4 before IPv6, then by spelling. */
const v6 = (address: string): number => (address.includes(":") ? 1 : 0);
const byPort = (a: PreviewRow, b: PreviewRow): number =>
  a.listener.port - b.listener.port || v6(a.listener.address) - v6(b.listener.address) || a.listener.address.localeCompare(b.listener.address);

/**
 * The strip's groups: repositories by name, then "Other" last; within one, its own directory first,
 * then its worktrees by name; rows by port, then address (IPv4 first). A listener whose process the probe could
 * not read (another uid's) is under "Other", whatever its directory.
 */
export function groupListeners(listeners: readonly Listener[], forwards: readonly Forward[] = []): RepoGroup[] {
  const repos = new Map<string | null, Map<string | null, PreviewRow[]>>();
  for (const listener of listeners) {
    const repo = listener.pid === null ? null : listener.repo;
    const checkout = repo === null ? null : listener.checkout;
    const row: PreviewRow = {
      listener,
      forwardable: isListenAddress(listener.address),
      forward: forwards.find((f) => f.containerPort === listener.port),
    };
    const checkouts = repos.get(repo) ?? new Map<string | null, PreviewRow[]>();
    repos.set(repo, checkouts);
    const rows = checkouts.get(checkout) ?? [];
    checkouts.set(checkout, rows);
    rows.push(row);
  }
  const order = <K extends string | null>(a: K, b: K): number => (a === b ? 0 : a === null ? -1 : b === null ? 1 : a.localeCompare(b));
  return [...repos.entries()]
    .sort(([a], [b]) => (a === b ? 0 : a === null ? 1 : b === null ? -1 : a.localeCompare(b)))
    .map(([repo, checkouts]) => ({
      repo,
      checkouts: [...checkouts.entries()]
        .sort(([a], [b]) => order(a, b))
        .map(([checkout, rows]) => ({ checkout, rows: [...rows].sort(byPort) })),
    }));
}

/** Forwards whose port no listener shows now (the dev server stopped, or the probe has not run yet). */
export function strayForwards(listeners: readonly Listener[], forwards: readonly Forward[]): Forward[] {
  return forwards.filter((f) => !listeners.some((l) => l.port === f.containerPort));
}
