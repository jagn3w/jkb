//! Previews (the Code Factory Preview design): a TCP listener in the dev container, and a forward
//! of one container loopback port to this Mac's loopback, as they cross the bridge.
//
// Plain data and its validators, shared by main (`main/previews.ts`) and the renderer. The renderer
// only ever names a container port and a listen address (`previewOpen`) or a forward's id
// (`previewClose`); main checks both here and builds every command itself.

/** The listen addresses a preview reaches: the container's loopback, or a wildcard that includes it. */
export type ListenAddress = "127.0.0.1" | "0.0.0.0" | "::1" | "::";

/** Every `ListenAddress`. */
export const LISTEN_ADDRESSES: readonly ListenAddress[] = ["127.0.0.1", "0.0.0.0", "::1", "::"];

/**
 * A TCP socket listening in the container. `address` is the decoded local address; only a
 * `ListenAddress` can be forwarded (`isListenAddress`). A listener bound to the container's own IP
 * is listed, never forwarded: the rule stays "loopback only", so the set of targets is closed.
 */
export interface Listener {
  readonly address: string;
  readonly port: number;
  /** The process holding it, when the probe could read it (its own uid's processes only). */
  readonly pid: number | null;
  readonly command: string | null;
  readonly cwd: string | null;
  /** The repository the process runs in: the first path segment under the repos directory. */
  readonly repo: string | null;
  /** The session worktree it runs in, when it is one (`<repo>/.claude/worktrees/<name>`, `<repo>/.jkb/work/<name>`). */
  readonly checkout: string | null;
}

/** One open forward: Mac `127.0.0.1:<hostPort>` relayed to the container's loopback `<containerPort>`. */
export interface Forward {
  readonly id: string;
  readonly containerPort: number;
  readonly target: "tcp4" | "tcp6";
  readonly hostPort: number;
  /** Always `http://127.0.0.1:<hostPort>/` (`forwardUrl`). */
  readonly url: string;
  readonly repo: string | null;
  /** ISO 8601. */
  readonly openedAt: string;
  /** Connections relayed now. */
  readonly connections: number;
  /** Connections closed at once because `MAX_CONNECTIONS` were already open. */
  readonly refused: number;
  /** The tail of the last relay's error output ("Connection refused" when the dev server stopped). */
  readonly lastError: string | null;
}

export type PreviewResult<T> = { readonly ok: true; readonly value: T } | { readonly ok: false; readonly error: string };

/** How many connections one forward relays at a time; the next is closed at once and counted. */
export const MAX_CONNECTIONS = 64;

/** Whether `value` is an address a preview may reach. */
export function isListenAddress(value: unknown): value is ListenAddress {
  return typeof value === "string" && (LISTEN_ADDRESSES as readonly string[]).includes(value);
}

/** Whether `value` is a TCP port: an integer in 1..65535 (never a string, never 0). */
export function isPort(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= 1 && value <= 65535;
}

/** Which loopback a listen address is reached on, from inside the container. */
export function targetOf(address: ListenAddress): "tcp4" | "tcp6" {
  return address === "127.0.0.1" || address === "0.0.0.0" ? "tcp4" : "tcp6";
}

/** The one URL a forward is opened at: the Mac's IPv4 loopback, never a name that may resolve elsewhere. */
export function forwardUrl(hostPort: number): string {
  return `http://127.0.0.1:${hostPort}/`;
}
