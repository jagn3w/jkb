//! Previews (the Code Factory Preview design): a dev server listening on the container's loopback,
//! forwarded on demand to THIS MAC'S loopback, by a relay main owns.
//
// Plain Node (no Electron), like terminals.ts and container.ts, so it is tested with a stand-in
// `docker` and real sockets outside the app. Spawning and listening are injected for that reason.
//
// The boundary, which the design declares as a security change:
// - Main listens on 127.0.0.1 only. A bind error never retries another host address: 127.0.0.1 or
//   nothing. Never 0.0.0.0, never ::, never a published container port.
// - Every accepted connection is relayed through its own `docker exec -i <container> /usr/bin/socat -
//   TCP4:127.0.0.1:<port>` (or `TCP6:[::1]:<port>`): the channel container terminals already use,
//   to the container's own loopback, which the egress firewall allows in every state. Nothing on the
//   Mac becomes reachable FROM the container: the relay carries only connections the Mac opens.
// - The renderer names only a container port and a listen address (or a forward's id). Main checks
//   both (`isPort`, `isListenAddress`) and builds every argv here. No op, CLI command, MCP tool or run
//   request can open a forward: only the operator's click in the app does.
// - A forward never takes the port `jkb serve` uses, even when it is free (`reserved`): a VS Code
//   forward once held the host's 127.0.0.1:7117 and crash-looped jkb serve (container.json's label).
// - Nothing is persisted: forwards live in this process and close when the app quits (`closeAll`).

import { spawn as spawnChild, type ChildProcessWithoutNullStreams } from "node:child_process";
import { randomUUID } from "node:crypto";
import { createServer, type Server, type Socket } from "node:net";

import {
  MAX_CONNECTIONS,
  forwardUrl,
  isListenAddress,
  isPort,
  targetOf,
  type Forward,
  type Listener,
  type PreviewResult,
} from "../shared/preview";
import { CONTAINER_NAME, CONTAINER_REPOS, hostEnv } from "./terminals";

/**
 * Lists the container's TCP listeners: a fixed script, run as `docker exec <container> /bin/sh -c
 * LISTENERS_SCRIPT jkb-preview-listeners`, which takes no argument from anyone. It reads
 * /proc/net/tcp and /proc/net/tcp6 for LISTEN sockets (state 0A), maps each socket's inode to the
 * process holding it through the /proc/<pid>/fd links it can read (its own uid's processes), and
 * prints one record per listener, each field ended by a NUL and the record by one more:
 *   `<tcp|tcp6>\0<local address and port, as /proc writes them>\0<state>\0<pid or ->\0<cwd or ->\0<comm or ->\0\0`
 * NUL, because it is the one byte a directory or a command name cannot hold: a cwd or comm with a
 * tab or a newline in it is one field of one record, never a second, made-up listener. No field is
 * ever empty (an unread cwd or comm is `-`), so an empty field is a record's end and nothing else.
 * The cwd keeps a newline it ends with (only `readlink`'s own is cut). The address stays in /proc's
 * hex and is decoded by `parseListeners`, where it is tested. /proc,
 * not `ss`: it needs nothing the image may lack (iproute2 is not one of its declared packages).
 */
export const LISTENERS_SCRIPT = [
  "sockets=$(find /proc/[0-9]*/fd -maxdepth 1 -lname 'socket:\\[*\\]' -printf '%h %l\\n' 2>/dev/null)",
  "for t in tcp tcp6; do",
  '  [ -r "/proc/net/$t" ] || continue',
  "  while read -r _sl local _rem st rest; do",
  '    [ "$st" = 0A ] || continue',
  "    set -- $rest",
  "    inode=$6 pid=- cwd=- comm=-",
  '    m=$(printf \'%s\\n\' "$sockets" | grep -m1 -F " socket:[$inode]")',
  '    if [ -n "$m" ]; then',
  "      p=${m#/proc/}; pid=${p%%/*}",
  '      cwd=$(readlink "/proc/$pid/cwd" 2>/dev/null && printf x) && cwd=${cwd%?x} || cwd=-',
  '      comm=$(cat "/proc/$pid/comm" 2>/dev/null) || comm=-',
  "    fi",
  "    printf '%s\\000%s\\000%s\\000%s\\000%s\\000%s\\000\\000' \"$t\" \"$local\" \"$st\" \"$pid\" \"${cwd:--}\" \"${comm:--}\"",
  '  done <"/proc/net/$t"',
  "done",
].join("\n");

/** The relay's program in the container: the image installs `socat` (Dockerfile, for Claude Code's sandbox). */
export const CONTAINER_SOCAT = "/usr/bin/socat";

/** How long the listener probe may take. */
export const LISTENERS_TIMEOUT_MS = 15_000;

/** How much of the probe's output is read: a container has tens of listeners, not thousands. */
const LISTENERS_MAX_BYTES = 1024 * 1024;

/**
 * How long a relay's docker client is given, after its Mac socket ended and its stdin was closed,
 * before it is killed. The EOF reaches socat through `docker exec -i`; socat half-closes and exits
 * after its own 0.5 s, and its exit ends the client.
 */
export const RELAY_GRACE_MS = 5_000;

/** How much of a relay's error output is kept as its forward's `lastError`. */
const LAST_ERROR_BYTES = 2048;

/** What main knows about the machine, injected so the tests can stand a `docker` up anywhere. */
export interface PreviewEnvironment {
  /** The `docker` client, by absolute path, or `undefined` when none was found (`dockerSearchPath`). */
  docker(): string | undefined;
  /** Where `docker` was looked for, for the message when it was not found. */
  dockerSearched(): readonly string[];
  /** The container `docker exec` enters (`containerName`). */
  readonly container: string;
  /** Start `file` with `args`, without a shell, its three stdio streams piped. */
  spawn(file: string, args: readonly string[]): ChildProcessWithoutNullStreams;
  /** A server listening on `host:port` (0: a port the OS chooses), or the bind's error. */
  listen(host: string, port: number): Promise<Server>;
  /** Host ports a forward never takes, even when free: the port `jkb serve` uses. */
  readonly reserved: readonly number[];
}

/** The one host address a forward listens on. */
export const HOST_LOOPBACK = "127.0.0.1";

/** `/proc/net/tcp`'s little-endian hex IPv4 address, dotted. */
function decodeV4(hex: string): string | undefined {
  if (!/^[0-9A-Fa-f]{8}$/.test(hex)) return undefined;
  const bytes = [6, 4, 2, 0].map((i) => parseInt(hex.slice(i, i + 2), 16));
  return bytes.join(".");
}

/** An IPv6 address's sixteen bytes, as RFC 5952 writes it (lowercase, the longest zero run as `::`). */
function formatV6(bytes: readonly number[]): string {
  const groups: number[] = [];
  for (let i = 0; i < 16; i += 2) groups.push(((bytes[i] ?? 0) << 8) | (bytes[i + 1] ?? 0));
  let best = -1;
  let bestLen = 0;
  for (let i = 0; i < 8; ) {
    if (groups[i] !== 0) {
      i++;
      continue;
    }
    let j = i;
    while (j < 8 && groups[j] === 0) j++;
    if (j - i > bestLen && j - i >= 2) {
      best = i;
      bestLen = j - i;
    }
    i = j;
  }
  const hex = groups.map((g) => g.toString(16));
  if (best < 0) return hex.join(":");
  return `${hex.slice(0, best).join(":")}::${hex.slice(best + bestLen).join(":")}`;
}

/**
 * `/proc/net/tcp6`'s hex IPv6 address: four 32-bit words, each little-endian. An IPv4-mapped
 * address (`::ffff:a.b.c.d`) is the IPv4 address it maps, which is how it is reached.
 */
function decodeV6(hex: string): string | undefined {
  if (!/^[0-9A-Fa-f]{32}$/.test(hex)) return undefined;
  const bytes: number[] = [];
  for (let w = 0; w < 4; w++) {
    const word = hex.slice(w * 8, w * 8 + 8);
    for (const i of [6, 4, 2, 0]) bytes.push(parseInt(word.slice(i, i + 2), 16));
  }
  if (bytes.slice(0, 10).every((b) => b === 0) && bytes[10] === 0xff && bytes[11] === 0xff) return bytes.slice(12).join(".");
  return formatV6(bytes);
}

/** Which repository, and which session worktree, a directory in the container is in. */
export function placeOf(cwd: string | null, reposRoot: string): { repo: string | null; checkout: string | null } {
  const root = reposRoot.replace(/\/+$/, "");
  if (cwd === null || !cwd.startsWith(`${root}/`)) return { repo: null, checkout: null };
  const parts = cwd.slice(root.length + 1).split("/");
  const repo = parts[0];
  if (repo === undefined || repo === "") return { repo: null, checkout: null };
  const worktree = (parts[1] === ".claude" && parts[2] === "worktrees") || (parts[1] === ".jkb" && parts[2] === "work");
  const name = parts[3];
  return { repo, checkout: worktree && name !== undefined && name !== "" ? name : null };
}

/**
 * The records `LISTENERS_SCRIPT` printed: NUL-ended fields, each record ended by an empty one. A
 * field holds any byte but NUL, a tab and a newline included. What follows the last NUL is no
 * record (a probe cut short).
 */
export function probeRecords(stdout: string): string[][] {
  const records: string[][] = [];
  let fields: string[] = [];
  for (const field of stdout.split("\0").slice(0, -1)) {
    if (field !== "") {
      fields.push(field);
      continue;
    }
    if (fields.length > 0) records.push(fields);
    fields = [];
  }
  return records;
}

/**
 * The listeners `LISTENERS_SCRIPT` printed: LISTEN sockets only, one per address and port (a server
 * whose workers share a port with `SO_REUSEPORT` is one listener), malformed records dropped.
 */
export function parseListeners(stdout: string, reposRoot: string = CONTAINER_REPOS): Listener[] {
  const out: Listener[] = [];
  for (const fields of probeRecords(stdout)) {
    if (fields.length !== 6) continue;
    const [proto, local, state, pidField, cwdField, commField] = fields as [string, string, string, string, string, string];
    if (state.toUpperCase() !== "0A") continue;
    const colon = local.lastIndexOf(":");
    if (colon < 0) continue;
    const hexAddr = local.slice(0, colon);
    const hexPort = local.slice(colon + 1);
    const address = proto === "tcp" ? decodeV4(hexAddr) : proto === "tcp6" ? decodeV6(hexAddr) : undefined;
    if (address === undefined || !/^[0-9A-Fa-f]{4}$/.test(hexPort)) continue;
    const port = parseInt(hexPort, 16);
    if (!isPort(port)) continue;
    if (pidField !== "-" && !/^[0-9]+$/.test(pidField)) continue;
    const pid = pidField === "-" ? null : Number(pidField);
    const cwd = cwdField.startsWith("/") ? cwdField : null;
    const command = commField === "-" || commField === "" ? null : commField;
    const key = `${address} ${port}`;
    const already = out.findIndex((l) => `${l.address} ${l.port}` === key);
    if (already >= 0) {
      // Keep the one whose process the probe could read.
      if (out[already]?.pid === null && pid !== null) out[already] = { address, port, pid, command, cwd, ...placeOf(cwd, reposRoot) };
      continue;
    }
    out.push({ address, port, pid, command, cwd, ...placeOf(cwd, reposRoot) });
  }
  return out;
}

/** The last `n` bytes of `text`, trimmed: a relay's error output, or the probe's. */
function tail(text: string, n = LAST_ERROR_BYTES): string {
  return (text.length > n ? text.slice(-n) : text).trim();
}

/** One relayed connection: the Mac socket and the `docker exec` that carries it. */
interface Relay {
  readonly socket: Socket;
  readonly child: ChildProcessWithoutNullStreams;
  stderr: string;
  exited: boolean;
  kill: ReturnType<typeof setTimeout> | undefined;
  readonly done: Promise<void>;
}

/** An open forward, as main holds it. */
interface Live {
  readonly id: string;
  readonly containerPort: number;
  readonly target: "tcp4" | "tcp6";
  readonly hostPort: number;
  readonly repo: string | null;
  readonly openedAt: string;
  readonly server: Server;
  readonly docker: string;
  readonly args: readonly string[];
  readonly relays: Set<Relay>;
  refused: number;
  lastError: string | null;
}

/** The `docker exec` argv one relayed connection runs: no TTY (`-i` only), raw bytes. */
export function relayArgs(container: string, target: "tcp4" | "tcp6", containerPort: number): string[] {
  const to = target === "tcp4" ? `TCP4:127.0.0.1:${containerPort}` : `TCP6:[::1]:${containerPort}`;
  return ["exec", "-i", container, CONTAINER_SOCAT, "-", to];
}

export class PreviewHost {
  private readonly forwards = new Map<string, Live>();
  /** Opens under way, by container port: a second click while the first binds gets the same forward. */
  private readonly opening = new Map<number, Promise<PreviewResult<Forward>>>();
  /** The last probe's listeners: which repository a forward's port belongs to. */
  private known: readonly Listener[] = [];
  private notifyPending = false;
  /** Set by `closeAll`: the app is quitting, so no forward opens, and one still binding is closed. */
  private quitting = false;

  /** `onChange` hears the forward list whenever it changes (opened, closed, a connection came or went). */
  constructor(
    private readonly env: PreviewEnvironment,
    private readonly onChange: (forwards: readonly Forward[]) => void = () => undefined,
  ) {}

  /** The `docker` client and the container, checked; or why a preview cannot reach the container. */
  private reach(): PreviewResult<{ docker: string; container: string }> {
    const docker = this.env.docker();
    if (docker === undefined) return { ok: false, error: `docker not found (looked in ${this.env.dockerSearched().join(", ")}, as run.sh does)` };
    const container = this.env.container;
    if (!CONTAINER_NAME.test(container)) return { ok: false, error: `not a container name: ${JSON.stringify(container)}` };
    return { ok: true, value: { docker, container } };
  }

  /** The container's TCP listeners (`LISTENERS_SCRIPT`), or why they could not be read. */
  async listeners(): Promise<PreviewResult<Listener[]>> {
    const reach = this.reach();
    if (!reach.ok) return reach;
    const { docker, container } = reach.value;
    const answer = await new Promise<{ code: number | null; stdout: string; stderr: string; error?: string }>((resolve) => {
      let child: ChildProcessWithoutNullStreams;
      try {
        child = this.env.spawn(docker, ["exec", container, "/bin/sh", "-c", LISTENERS_SCRIPT, "jkb-preview-listeners"]);
      } catch (e) {
        resolve({ code: null, stdout: "", stderr: "", error: e instanceof Error ? e.message : String(e) });
        return;
      }
      let stdout = "";
      let stderr = "";
      let error: string | undefined;
      child.stdin.end();
      child.stdout.setEncoding("utf8");
      child.stderr.setEncoding("utf8");
      child.stdout.on("data", (d: string) => {
        stdout += d;
        if (stdout.length > LISTENERS_MAX_BYTES) {
          error = "the listener probe printed too much";
          child.kill("SIGKILL");
        }
      });
      child.stderr.on("data", (d: string) => {
        stderr = tail(stderr + d, 8192);
      });
      const timer = setTimeout(() => {
        error = `the listener probe timed out after ${LISTENERS_TIMEOUT_MS / 1000}s`;
        child.kill("SIGKILL");
      }, LISTENERS_TIMEOUT_MS);
      child.on("error", (e) => {
        error ??= e.message;
      });
      child.on("close", (code) => {
        clearTimeout(timer);
        resolve({ code, stdout, stderr, ...(error === undefined ? {} : { error }) });
      });
    });
    if (answer.error !== undefined) return { ok: false, error: `could not list the container's listeners: ${answer.error}` };
    if (answer.code !== 0) {
      return { ok: false, error: `could not list the container's listeners (exit ${answer.code ?? "by signal"})${answer.stderr === "" ? "" : `: ${answer.stderr}`}` };
    }
    const found = parseListeners(answer.stdout);
    this.known = found;
    return { ok: true, value: found };
  }

  /** The open forwards, oldest first. */
  list(): Forward[] {
    return [...this.forwards.values()].map((f) => this.view(f));
  }

  /**
   * Forward container port `containerPort`, listened on at `address` in the container, to the Mac's
   * 127.0.0.1. Both come from the renderer and are checked here before anything runs. An open
   * forward for the same container port is answered again, not doubled.
   */
  open(containerPort: unknown, address: unknown): Promise<PreviewResult<Forward>> {
    if (!isPort(containerPort)) return Promise.resolve({ ok: false, error: `not a port: ${JSON.stringify(containerPort)}` });
    if (!isListenAddress(address)) {
      return Promise.resolve({ ok: false, error: `not an address a preview reaches: ${JSON.stringify(address)} (loopback or a wildcard only)` });
    }
    if (this.quitting) return Promise.resolve({ ok: false, error: "the app is quitting" });
    const existing = [...this.forwards.values()].find((f) => f.containerPort === containerPort);
    if (existing !== undefined) return Promise.resolve({ ok: true, value: this.view(existing) });
    const pending = this.opening.get(containerPort);
    if (pending !== undefined) return pending;
    const started = this.start(containerPort, targetOf(address)).finally(() => this.opening.delete(containerPort));
    this.opening.set(containerPort, started);
    return started;
  }

  private async start(containerPort: number, target: "tcp4" | "tcp6"): Promise<PreviewResult<Forward>> {
    const reach = this.reach();
    if (!reach.ok) return reach;
    const { docker, container } = reach.value;
    const bound = await this.bind(containerPort);
    if (!bound.ok) return bound;
    const server = bound.value;
    if (this.quitting) {
      // `closeAll` came while this bound: it waits for this open, and nothing may outlive it.
      await new Promise<void>((resolve) => server.close(() => resolve()));
      return { ok: false, error: "the app is quitting" };
    }
    const address = server.address();
    const hostPort = typeof address === "object" && address !== null ? address.port : 0;
    const known = this.known.find((l) => l.port === containerPort);
    const live: Live = {
      id: randomUUID(),
      containerPort,
      target,
      hostPort,
      repo: known?.repo ?? null,
      openedAt: new Date().toISOString(),
      server,
      docker,
      args: relayArgs(container, target, containerPort),
      relays: new Set(),
      refused: 0,
      lastError: null,
    };
    server.on("connection", (socket: Socket) => this.accept(live, socket));
    server.on("error", (e) => {
      live.lastError = e.message;
      this.changed();
    });
    this.forwards.set(live.id, live);
    this.changed();
    return { ok: true, value: this.view(live) };
  }

  /**
   * A server on 127.0.0.1: the container's port number when it is free and not reserved, else one the
   * OS chooses. Only the port is ever retried, never the host address, and a server that came up
   * anywhere but 127.0.0.1, or on a reserved port, is closed and refused.
   */
  private async bind(containerPort: number): Promise<PreviewResult<Server>> {
    const reserved = new Set(this.env.reserved);
    const tries = reserved.has(containerPort) ? [0] : [containerPort, 0];
    let last = "";
    for (const port of tries) {
      let server: Server;
      try {
        server = await this.env.listen(HOST_LOOPBACK, port);
      } catch (e) {
        const code = (e as { code?: unknown }).code;
        last = e instanceof Error ? e.message : String(e);
        if (port !== 0 && (code === "EADDRINUSE" || code === "EACCES")) continue;
        return { ok: false, error: `could not listen on ${HOST_LOOPBACK}:${port}: ${last}` };
      }
      const at = server.address();
      if (typeof at !== "object" || at === null || at.address !== HOST_LOOPBACK || reserved.has(at.port)) {
        server.close();
        last = `it came up at ${JSON.stringify(at)}`;
        continue;
      }
      return { ok: true, value: server };
    }
    return { ok: false, error: `could not listen on ${HOST_LOOPBACK}: ${last}` };
  }

  /** A connection to a forward: relayed through its own `docker exec`, or closed at once past the cap. */
  private accept(live: Live, socket: Socket): void {
    socket.on("error", () => undefined);
    if (!this.forwards.has(live.id) || live.relays.size >= MAX_CONNECTIONS) {
      live.refused += this.forwards.has(live.id) ? 1 : 0;
      socket.destroy();
      this.changed();
      return;
    }
    let child: ChildProcessWithoutNullStreams;
    try {
      child = this.env.spawn(live.docker, live.args);
    } catch (e) {
      live.lastError = e instanceof Error ? e.message : String(e);
      socket.destroy();
      this.changed();
      return;
    }
    let finish: () => void = () => undefined;
    const relay: Relay = { socket, child, stderr: "", exited: false, kill: undefined, done: new Promise((r) => (finish = r)) };
    live.relays.add(relay);
    child.stdin.on("error", () => undefined);
    child.stdout.on("error", () => undefined);
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (d: string) => {
      relay.stderr = tail(relay.stderr + d);
    });
    // Mac → container: the socket's end ends the child's stdin (`pipe`), and starts the grace.
    socket.pipe(child.stdin);
    // Container → Mac: the relay's output, and its end ends the socket's writing side.
    child.stdout.pipe(socket);
    socket.on("end", () => this.endRelay(relay));
    socket.on("close", () => this.endRelay(relay));
    child.on("error", (e) => {
      relay.stderr = tail(`${relay.stderr}\n${e.message}`);
    });
    child.on("close", () => {
      relay.exited = true;
      if (relay.kill !== undefined) clearTimeout(relay.kill);
      if (relay.stderr !== "") live.lastError = relay.stderr;
      live.relays.delete(relay);
      // The relay ended: so does the connection, once what it wrote has gone out.
      if (!socket.destroyed) {
        if (socket.writableLength === 0) socket.destroy();
        else {
          socket.end(() => socket.destroy());
          setTimeout(() => socket.destroy(), 1_000).unref();
        }
      }
      finish();
      this.changed();
    });
    this.changed();
  }

  /** The Mac side ended: close the relay's stdin (EOF reaches socat), and kill its client after the grace. */
  private endRelay(relay: Relay): void {
    if (relay.exited) return;
    if (!relay.child.stdin.writableEnded) relay.child.stdin.end();
    relay.kill ??= setTimeout(() => {
      if (!relay.exited) relay.child.kill("SIGTERM");
    }, RELAY_GRACE_MS);
  }

  /** Close forward `id` (from the renderer: checked): stop listening and end every connection. */
  close(id: unknown): PreviewResult<Forward> {
    const live = typeof id === "string" ? this.forwards.get(id) : undefined;
    if (live === undefined) return { ok: false, error: `no such forward: ${JSON.stringify(id)}` };
    this.shut(live);
    return { ok: true, value: this.view(live) };
  }

  private shut(live: Live): Promise<void> {
    this.forwards.delete(live.id);
    live.server.close();
    const done = [...live.relays].map((relay) => {
      relay.socket.destroy();
      this.endRelay(relay);
      return relay.done;
    });
    this.changed();
    return Promise.all(done).then(() => undefined);
  }

  /**
   * Close every forward (the app is quitting): resolves once every relay's client has exited and
   * every open still binding has closed what it bound. No forward opens after it.
   */
  closeAll(): Promise<void> {
    this.quitting = true;
    const binding = [...this.opening.values()].map((p) => p.then(() => undefined));
    return Promise.all([...[...this.forwards.values()].map((f) => this.shut(f)), ...binding]).then(() => undefined);
  }

  /**
   * The URL main may open for forward `id`: its own, `http://127.0.0.1:<the port its server holds>/`,
   * and only while it is open. The renderer never hands main a URL to open.
   */
  openTarget(id: string): string | undefined {
    const live = this.forwards.get(id);
    if (live === undefined) return undefined;
    const at = live.server.address();
    if (typeof at !== "object" || at === null || at.address !== HOST_LOOPBACK || at.port !== live.hostPort) return undefined;
    return forwardUrl(at.port);
  }

  private view(live: Live): Forward {
    return {
      id: live.id,
      containerPort: live.containerPort,
      target: live.target,
      hostPort: live.hostPort,
      url: forwardUrl(live.hostPort),
      repo: live.repo,
      openedAt: live.openedAt,
      connections: live.relays.size,
      refused: live.refused,
      lastError: live.lastError,
    };
  }

  /** Tell `onChange` once per turn of the event loop, however many things moved in it. */
  private changed(): void {
    if (this.notifyPending) return;
    this.notifyPending = true;
    setImmediate(() => {
      this.notifyPending = false;
      this.onChange(this.list());
    });
  }
}

/** A real server on `host:port`, half-open allowed (a client's FIN still lets the relay's answer through). */
export function listenOn(host: string, port: number): Promise<Server> {
  return new Promise((resolve, reject) => {
    const server = createServer({ allowHalfOpen: true });
    const fail = (e: Error): void => reject(e);
    server.once("error", fail);
    server.listen({ host, port, exclusive: true }, () => {
      server.off("error", fail);
      resolve(server);
    });
  });
}

/**
 * The real machine: the terminals' docker and container (`TerminalEnvironment`, by run.sh's rule),
 * the docker client started in `hostEnv`, and the reserved ports given.
 */
export function machinePreviews(
  terminal: { docker(): string | undefined; dockerSearched(): readonly string[] },
  container: string,
  env: Readonly<Record<string, string | undefined>>,
  reserved: readonly number[],
): PreviewEnvironment {
  const childEnv = hostEnv(env);
  return {
    docker: () => terminal.docker(),
    dockerSearched: () => terminal.dockerSearched(),
    container,
    spawn: (file, args) => spawnChild(file, [...args], { env: childEnv, stdio: ["pipe", "pipe", "pipe"] }),
    listen: listenOn,
    reserved,
  };
}
