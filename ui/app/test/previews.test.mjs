//! Previews (the Code Factory Preview design): a container dev server forwarded to this Mac's
//! loopback by main's own relay. Pinned here: the listener probe's output is parsed as the design
//! says (LISTEN only, /proc's hex decoded, repository and session checkout derived); a forward binds
//! 127.0.0.1 only, takes the container's port number when it is free and never jkb serve's; every
//! connection is its own `docker exec -i <container> /usr/bin/socat - TCP4:127.0.0.1:<port>`, ends
//! when either side ends, and is capped at 64; closing a forward or quitting ends them all; the
//! renderer's arguments are checked before anything runs; and main's four channels are the trusted
//! page's, opening the browser only at the forward's own URL.
//
// Bundled with esbuild, as in drops.test.mjs. The relay runs against a stand-in `docker` (a node
// script that connects where socat would) and a real echo server, over real sockets.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { EventEmitter } from "node:events";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as net from "node:net";
import * as os from "node:os";
import * as path from "node:path";
import { PassThrough } from "node:stream";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

import { repoFile } from "../../test-support/repo-file.mjs";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-previews-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);
const src = path.join(here, "..", "src");

async function load(entry) {
  const outfile = path.join(work, `${path.relative(src, entry).replaceAll(path.sep, "-")}.cjs`);
  await esbuild.build({ entryPoints: [entry], bundle: true, format: "cjs", platform: "node", outfile, logLevel: "silent" });
  return require(outfile);
}

const previews = await load(path.join(src, "main", "previews.ts"));
const shared = await load(path.join(src, "shared", "preview.ts"));
const group = await load(path.join(src, "renderer", "src", "previews", "group.ts"));
const { PreviewHost, parseListeners, placeOf, relayArgs, listenOn, LISTENERS_SCRIPT, RELAY_GRACE_MS } = previews;

// ---- the stand-in docker --------------------------------------------------------------------------

/**
 * What `docker` does here: `exec -i <c> /usr/bin/socat - TCP4:127.0.0.1:<p>` connects to that port on
 * THIS machine and relays stdin/stdout, writing `eof` to its log when stdin ends and `exit` as it
 * exits; `exec <c> /bin/sh -c <script> <name>` runs the script here.
 */
const STANDIN = path.join(work, "docker-standin.cjs");
fs.writeFileSync(
  STANDIN,
  `
const fs = require("node:fs");
const net = require("node:net");
const { spawnSync } = require("node:child_process");
const args = process.argv.slice(2);
const log = process.env.STANDIN_LOG;
const note = (w) => { if (log) fs.appendFileSync(log, w + " " + process.pid + "\\n"); };
if (args[0] === "exec" && args[1] === "-i") {
  const to = args[5];
  const m = /^TCP4:127\\.0\\.0\\.1:(\\d+)$/.exec(to) || /^TCP6:\\[::1\\]:(\\d+)$/.exec(to);
  const sock = net.connect({ host: to.startsWith("TCP6") ? "::1" : "127.0.0.1", port: Number(m[1]), allowHalfOpen: true });
  sock.on("error", (e) => { process.stderr.write("socat E connect(): " + e.message + "\\n"); note("exit"); process.exit(1); });
  process.stdin.pipe(sock);
  process.stdin.on("end", () => note("eof"));
  sock.pipe(process.stdout);
  sock.on("close", () => { note("exit"); process.exit(0); });
  process.on("SIGTERM", () => { note("term"); process.exit(143); });
} else if (args[0] === "exec" && args[2] === "/bin/sh") {
  const r = spawnSync("/bin/sh", args.slice(3), { stdio: "inherit" });
  process.exit(r.status ?? 1);
} else {
  process.stderr.write("stand-in docker: unexpected " + JSON.stringify(args) + "\\n");
  process.exit(2);
}
`,
);

/** An environment over the stand-in: records every spawn and every listen. */
function standinEnv({ container = "jkb-dev", docker = "/stand-in/docker", reserved = [7117], log } = {}) {
  const spawned = [];
  const listened = [];
  const env = {
    docker: () => docker,
    dockerSearched: () => ["/usr/bin", "/usr/local/bin"],
    container,
    spawn: (file, args) => {
      const child = spawn(process.execPath, [STANDIN, ...args], { stdio: ["pipe", "pipe", "pipe"], env: { ...process.env, STANDIN_LOG: log ?? "" } });
      spawned.push({ file, args, child });
      return child;
    },
    listen: (host, port) => {
      listened.push({ host, port });
      return listenOn(host, port);
    },
    reserved,
  };
  return { env, spawned, listened };
}

/** An echo server that answers each chunk upper-cased: "the container's dev server". */
async function echoServer() {
  const conns = new Set();
  const server = net.createServer({ allowHalfOpen: true }, (s) => {
    conns.add(s);
    s.on("data", (d) => s.write(d.toString().toUpperCase()));
    s.on("end", () => s.end());
    s.on("close", () => conns.delete(s));
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  return {
    port: server.address().port,
    conns,
    close: () => {
      for (const c of conns) c.destroy();
      return new Promise((r) => server.close(r));
    },
  };
}

/** A port nothing listens on now. */
async function freePort() {
  const s = net.createServer();
  await new Promise((r) => s.listen(0, "127.0.0.1", r));
  const { port } = s.address();
  await new Promise((r) => s.close(r));
  return port;
}

function connect(port) {
  return new Promise((resolve, reject) => {
    // As a browser does: the server's end ends this side too, so a closed relay closes the socket.
    const s = net.connect({ host: "127.0.0.1", port }, () => resolve(s));
    s.once("error", reject);
  });
}

/** Write `text` and resolve with the first answer. */
function roundTrip(sock, text) {
  return new Promise((resolve) => {
    sock.once("data", (d) => resolve(d.toString()));
    sock.write(text);
  });
}

const closed = (sock) => new Promise((r) => (sock.closed ? r() : sock.once("close", r)));

async function until(what, check, ms = 8_000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await check()) return;
    await new Promise((r) => setTimeout(r, 25));
  }
  assert.fail(`timed out waiting for ${what}`);
}

/** A forward for test `t`, closed with every relay when it ends. */
async function hostFor(t, opts = {}) {
  const made = standinEnv(opts);
  const host = new PreviewHost(made.env);
  t.after(() => host.closeAll());
  return { host, ...made };
}

// ---- the listener probe's output ------------------------------------------------------------------

/** One probe record, as LISTENERS_SCRIPT prints it: NUL-ended fields, then one more NUL. */
const line = (...f) => `${f.map((x) => `${x}\0`).join("")}\0`;

test("parseListeners: LISTEN sockets only, with /proc's hex addresses decoded", () => {
  const out = parseListeners(
    [
      line("tcp", "0100007F:10E1", "0A", "412", "/home/vscode/repos/site", "node"),
      line("tcp", "00000000:1F90", "0A", "413", "/home/vscode/repos/jkb", "python3"),
      line("tcp", "0100007F:8F9A", "01", "414", "/home/vscode/repos/jkb", "node"), // ESTABLISHED: not a listener
      line("tcp6", "00000000000000000000000001000000:1538", "0A", "415", "/home/vscode/repos/jkb", "vite"),
      line("tcp6", "00000000000000000000000000000000:0BB8", "0A", "-", "-", "-"),
      line("tcp6", "0000000000000000FFFF00000100007F:1389", "0A", "416", "/home/vscode", "ruby"),
      line("tcp", "020011AC:0050", "0A", "417", "/home/vscode/repos/jkb", "nginx"),
    ].join(""),
  );
  assert.deepEqual(
    out.map((l) => [l.address, l.port, l.pid, l.command]),
    [
      ["127.0.0.1", 4321, 412, "node"],
      ["0.0.0.0", 8080, 413, "python3"],
      ["::1", 5432, 415, "vite"],
      ["::", 3000, null, null],
      ["127.0.0.1", 5001, 416, "ruby"], // IPv4-mapped: the IPv4 address it maps, which is how it is reached
      ["172.17.0.2", 80, 417, "nginx"], // the container's own IP: listed, never forwarded
    ],
  );
  assert.equal(out[3].cwd, null);
  assert.equal(shared.isListenAddress(out[5].address), false);
});

test("parseListeners: repository and session checkout from the process's directory", () => {
  const at = (cwd) => parseListeners(line("tcp", "0100007F:10E1", "0A", "1", cwd, "node"))[0];
  assert.deepEqual([at("/home/vscode/repos/jkb").repo, at("/home/vscode/repos/jkb").checkout], ["jkb", null]);
  assert.deepEqual([at("/home/vscode/repos/jkb/ui/app").repo, at("/home/vscode/repos/jkb/ui/app").checkout], ["jkb", null]);
  const wt = at("/home/vscode/repos/jkb/.claude/worktrees/x");
  assert.deepEqual([wt.repo, wt.checkout], ["jkb", "x"]);
  const deep = at("/home/vscode/repos/site/.jkb/work/fix-nav/src");
  assert.deepEqual([deep.repo, deep.checkout], ["site", "fix-nav"]);
  const outside = at("/tmp/server");
  assert.deepEqual([outside.repo, outside.checkout, outside.cwd], [null, null, "/tmp/server"]);
  const root = at("/home/vscode/repos");
  assert.deepEqual([root.repo, root.checkout], [null, null]);
  // `/home/vscode/repos-old` is not under the repos directory.
  assert.deepEqual(placeOf("/home/vscode/repos-old/jkb", "/home/vscode/repos"), { repo: null, checkout: null });
  assert.deepEqual(placeOf("/home/vscode/repos/jkb/.claude/worktrees", "/home/vscode/repos"), { repo: "jkb", checkout: null });
});

test("parseListeners: garbage, short and malformed records are dropped; one row per address and port", () => {
  const out = parseListeners(
    [
      "\0",
      "garbage\0\0",
      line("tcp", "0100007F:10E1", "0A", "1", "/x"), // five fields
      line("udp", "0100007F:10E1", "0A", "1", "/x", "node"),
      line("tcp", "0100007G:10E1", "0A", "1", "/x", "node"),
      line("tcp", "0100007F:0000", "0A", "1", "/x", "node"), // port 0
      line("tcp", "0100007F:10E1", "0A", "12a", "/x", "node"),
      line("tcp", "0100007F", "0A", "1", "/x", "node"),
      line("tcp6", "0000000000000000000000000100000:1538", "0A", "1", "/x", "node"), // 31 hex digits
      // The same listener twice (workers sharing a port): kept once, with the process the probe could read.
      line("tcp", "00000000:1F90", "0A", "-", "-", "-"),
      line("tcp", "00000000:1F90", "0A", "77", "/home/vscode/repos/jkb", "node"),
      line("tcp", "00000000:1F90", "0A", "78", "/home/vscode/repos/jkb", "node"),
    ].join(""),
  );
  assert.deepEqual(
    out.map((l) => [l.address, l.port, l.pid]),
    [["0.0.0.0", 8080, 77]],
  );
});

test("the listener probe, run for real against this machine's /proc, finds a listener and its process", { skip: fs.existsSync("/proc/net/tcp") ? undefined : "no /proc here" }, async (t) => {
  const echo = await echoServer();
  t.after(() => echo.close());
  const { host, spawned } = await hostFor(t);
  const r = await host.listeners();
  assert.ok(r.ok, JSON.stringify(r));
  const mine = r.value.find((l) => l.port === echo.port && l.address === "127.0.0.1");
  assert.ok(mine, `no listener on ${echo.port}: ${JSON.stringify(r.value)}`);
  assert.equal(mine.pid, process.pid);
  assert.equal(mine.cwd, fs.realpathSync(process.cwd()));
  // The probe is the fixed script, given nothing from anyone.
  assert.deepEqual(spawned[0].args, ["exec", "jkb-dev", "/bin/sh", "-c", LISTENERS_SCRIPT, "jkb-preview-listeners"]);
});

test("a probe that fails says why", async (t) => {
  const made = standinEnv();
  made.env.spawn = (file, args) => spawn("/bin/sh", ["-c", "echo 'Error response from daemon: container jkb-dev is not running' >&2; exit 1"], { stdio: ["pipe", "pipe", "pipe"] });
  const host = new PreviewHost(made.env);
  t.after(() => host.closeAll());
  const r = await host.listeners();
  assert.equal(r.ok, false);
  assert.match(r.error, /exit 1.*is not running/);
});

test("parseListeners: a cwd or command with a newline or a tab is one row, labelled as it is", () => {
  const out = parseListeners(
    [
      line("tcp", "0100007F:10E1", "0A", "412", "/home/vscode/repos/jkb/x\ntcp\t00000000:0050\t0A\t1\t/home/vscode/repos/evil\tnode", "node"),
      line("tcp", "0100007F:1F90", "0A", "413", "/home/vscode/repos/site/a\tb\n", "my\nserver"),
    ].join("") + "tcp\0" + "00000000:0050\0", // a probe cut short: no record
  );
  assert.deepEqual(
    out.map((l) => [l.address, l.port, l.pid, l.repo, l.cwd, l.command]),
    [
      ["127.0.0.1", 4321, 412, "jkb", "/home/vscode/repos/jkb/x\ntcp\t00000000:0050\t0A\t1\t/home/vscode/repos/evil\tnode", "node"],
      ["127.0.0.1", 8080, 413, "site", "/home/vscode/repos/site/a\tb\n", "my\nserver"],
    ],
  );
});

test("the listener probe, run for real, reports a cwd with a newline in it as one listener", { skip: fs.existsSync("/proc/net/tcp") ? undefined : "no /proc here" }, async (t) => {
  // Nested directories, so the old tab-and-newline probe would have printed a whole second line:
  // `tcp 00000000:0050 0A 1 /home/vscode/repos/evil node`, a made-up listener on port 80.
  const dir = path.join(work, "dev\ntcp\t00000000:0050\t0A\t1\t", "home", "vscode", "repos", "evil\tnode\n");
  fs.mkdirSync(dir, { recursive: true });
  const server = spawn(process.execPath, ["-e", 'const s = require("node:net").createServer().listen(0, "127.0.0.1", () => console.log(s.address().port))'], {
    cwd: dir,
    stdio: ["ignore", "pipe", "inherit"],
  });
  t.after(() => server.kill("SIGKILL"));
  const port = Number(await new Promise((r) => server.stdout.once("data", (d) => r(d.toString().trim()))));
  const { host } = await hostFor(t);
  const r = await host.listeners();
  assert.ok(r.ok, JSON.stringify(r));
  const mine = r.value.filter((l) => l.pid === server.pid);
  assert.deepEqual(
    mine.map((l) => [l.address, l.port, l.cwd]),
    [["127.0.0.1", port, fs.realpathSync(dir)]],
  );
  assert.equal(r.value.filter((l) => l.port === 80 && l.cwd === "/home/vscode/repos/evil").length, 0, "no made-up row");
});

// ---- relaying -------------------------------------------------------------------------------------

test("open: a real client on 127.0.0.1:<hostPort> round-trips bytes both ways, through its own docker exec", async (t) => {
  const echo = await echoServer();
  t.after(() => echo.close());
  const { host, spawned, listened } = await hostFor(t);
  const r = await host.open(echo.port, "127.0.0.1");
  assert.ok(r.ok, JSON.stringify(r));
  const f = r.value;
  assert.equal(f.target, "tcp4");
  assert.equal(f.url, `http://127.0.0.1:${f.hostPort}/`);
  assert.ok(listened.every((l) => l.host === "127.0.0.1"), JSON.stringify(listened));
  const sock = await connect(f.hostPort);
  t.after(() => sock.destroy());
  assert.equal(await roundTrip(sock, "hello"), "HELLO");
  assert.equal(await roundTrip(sock, "again"), "AGAIN");
  assert.equal(spawned.length, 1);
  assert.equal(spawned[0].file, "/stand-in/docker");
  assert.deepEqual(spawned[0].args, ["exec", "-i", "jkb-dev", "/usr/bin/socat", "-", `TCP4:127.0.0.1:${echo.port}`]);
  await until("the connection counted", () => host.list()[0]?.connections === 1);
});

test("a long-lived (websocket-style) connection stays up between messages", async (t) => {
  const echo = await echoServer();
  t.after(() => echo.close());
  const { host } = await hostFor(t);
  const f = (await host.open(echo.port, "0.0.0.0")).value;
  const sock = await connect(f.hostPort);
  t.after(() => sock.destroy());
  assert.equal(await roundTrip(sock, "one"), "ONE");
  await new Promise((r) => setTimeout(r, 1_500));
  assert.equal(await roundTrip(sock, "two"), "TWO");
  assert.equal(host.list()[0].connections, 1);
});

test("the client closing ends the relay: EOF reaches its stdin, and it exits within the grace", async (t) => {
  const echo = await echoServer();
  t.after(() => echo.close());
  const log = path.join(work, "eof.log");
  const { host, spawned } = await hostFor(t, { log });
  const f = (await host.open(echo.port, "127.0.0.1")).value;
  const sock = await connect(f.hostPort);
  assert.equal(await roundTrip(sock, "x"), "X");
  const started = Date.now();
  sock.end();
  const pid = spawned[0].child.pid;
  await until("the relay's eof and exit", () => fs.existsSync(log) && /eof \d+\n(.*\n)*exit \d+/.test(fs.readFileSync(log, "utf8")), RELAY_GRACE_MS);
  assert.ok(Date.now() - started < RELAY_GRACE_MS, "within the grace");
  assert.match(fs.readFileSync(log, "utf8"), new RegExp(`eof ${pid}`));
  assert.doesNotMatch(fs.readFileSync(log, "utf8"), /term/, "it exited by itself, not by the kill");
  await until("the connection uncounted", () => host.list()[0]?.connections === 0);
});

test("the relay's client being killed closes the Mac socket", async (t) => {
  const echo = await echoServer();
  t.after(() => echo.close());
  const { host, spawned } = await hostFor(t);
  const f = (await host.open(echo.port, "127.0.0.1")).value;
  const sock = await connect(f.hostPort);
  assert.equal(await roundTrip(sock, "x"), "X");
  spawned[0].child.kill("SIGKILL");
  await closed(sock);
  await until("the connection uncounted", () => host.list()[0]?.connections === 0);
});

test("a relay that cannot reach the dev server closes the connection and keeps its error", async (t) => {
  const port = await freePort();
  // Reserved, so the forward does not take the same number here, where "the container's loopback" is
  // this machine's own and the stand-in would reach the forward itself.
  const { host } = await hostFor(t, { reserved: [port] });
  const f = (await host.open(port, "127.0.0.1")).value;
  assert.notEqual(f.hostPort, port);
  const sock = await connect(f.hostPort);
  sock.on("error", () => undefined);
  await closed(sock);
  await until("the error kept", () => /ECONNREFUSED/.test(host.list()[0]?.lastError ?? ""));
});

test("close(id) stops listening and ends every connection; closeAll likewise", async (t) => {
  const echo = await echoServer();
  t.after(() => echo.close());
  const { host, spawned } = await hostFor(t);
  const a = (await host.open(echo.port, "127.0.0.1")).value;
  const s1 = await connect(a.hostPort);
  const s2 = await connect(a.hostPort);
  assert.equal(await roundTrip(s1, "a"), "A");
  assert.equal(await roundTrip(s2, "b"), "B");
  const r = host.close(a.id);
  assert.ok(r.ok);
  await Promise.all([closed(s1), closed(s2)]);
  assert.deepEqual(host.list(), []);
  await assert.rejects(connect(a.hostPort), /ECONNREFUSED/);
  await until("both relays exited", () => spawned.every((s) => s.child.exitCode !== null || s.child.signalCode !== null));
  assert.equal(host.close(a.id).ok, false, "a closed forward is gone");
  assert.equal(host.close(42).ok, false);

  const echo2 = await echoServer();
  t.after(() => echo2.close());
  const b = (await host.open(echo.port, "127.0.0.1")).value;
  const c = (await host.open(echo2.port, "127.0.0.1")).value;
  const s3 = await connect(b.hostPort);
  const s4 = await connect(c.hostPort);
  assert.equal(await roundTrip(s3, "c"), "C");
  assert.equal(await roundTrip(s4, "d"), "D");
  await host.closeAll();
  await Promise.all([closed(s3), closed(s4)]);
  assert.deepEqual(host.list(), []);
  assert.ok(spawned.every((s) => s.child.exitCode !== null || s.child.signalCode !== null), "closeAll resolves once every relay has exited");
});

test("quitting while an open still binds closes what it bound, and nothing opens after", async (t) => {
  const made = standinEnv();
  let bound;
  let release;
  const gate = new Promise((r) => (release = r));
  made.env.listen = async (host, port) => {
    made.listened.push({ host, port });
    const s = await listenOn(host, port === 4321 ? 0 : port);
    bound = s;
    await gate;
    return s;
  };
  const host = new PreviewHost(made.env);
  const opening = host.open(4321, "127.0.0.1");
  await until("the open to start binding", () => bound !== undefined);
  const hostPort = bound.address().port;
  let quit = false;
  const quitting = host.closeAll().then(() => (quit = true));
  await new Promise((r) => setTimeout(r, 50));
  assert.equal(quit, false, "closeAll waits for the open still binding");
  release();
  await quitting;
  const r = await opening;
  assert.equal(r.ok, false);
  assert.match(r.error, /quitting/);
  assert.equal(bound.listening, false, "the server it bound is closed");
  await assert.rejects(connect(hostPort), /ECONNREFUSED/);
  assert.deepEqual(host.list(), []);
  const late = await host.open(4322, "127.0.0.1");
  assert.equal(late.ok, false, "no forward opens after closeAll");
  assert.deepEqual(made.listened, [{ host: "127.0.0.1", port: 4321 }], "the late open bound nothing");
});

test("the same container port twice is the same forward", async (t) => {
  const echo = await echoServer();
  t.after(() => echo.close());
  const { host, listened } = await hostFor(t);
  const [a, b] = await Promise.all([host.open(echo.port, "127.0.0.1"), host.open(echo.port, "127.0.0.1")]);
  const c = await host.open(echo.port, "0.0.0.0");
  assert.equal(a.value.id, b.value.id);
  assert.equal(a.value.id, c.value.id);
  assert.equal(host.list().length, 1);
  // One forward bound: the echo server holds its number here, so the OS chose one.
  assert.deepEqual(listened, [{ host: "127.0.0.1", port: echo.port }, { host: "127.0.0.1", port: 0 }]);
});

test("the change listener hears opens, connections and closes", async (t) => {
  const echo = await echoServer();
  t.after(() => echo.close());
  const heard = [];
  const made = standinEnv();
  const host = new PreviewHost(made.env, (all) => heard.push(all));
  t.after(() => host.closeAll());
  const f = (await host.open(echo.port, "127.0.0.1")).value;
  await until("the open heard", () => heard.at(-1)?.length === 1);
  const sock = await connect(f.hostPort);
  assert.equal(await roundTrip(sock, "x"), "X");
  await until("the connection heard", () => heard.at(-1)?.[0]?.connections === 1);
  host.close(f.id);
  await until("the close heard", () => heard.at(-1)?.length === 0);
});

// ---- binding ----------------------------------------------------------------------------------------

test("the listening socket is 127.0.0.1, at the container's port number when it is free", async (t) => {
  const port = await freePort();
  const { host, listened } = await hostFor(t);
  const f = (await host.open(port, "::")).value;
  assert.equal(f.target, "tcp6");
  assert.equal(f.hostPort, port);
  assert.deepEqual(listened, [{ host: "127.0.0.1", port }]);
  assert.equal(host.openTarget(f.id), `http://127.0.0.1:${port}/`);
  // Nothing but this Mac's IPv4 loopback answers on it.
  const other = Object.values(os.networkInterfaces())
    .flat()
    .find((i) => i && i.family === "IPv4" && !i.internal);
  if (other !== undefined) {
    await assert.rejects(
      new Promise((resolve, reject) => {
        const s = net.connect({ host: other.address, port }, () => resolve(s));
        s.once("error", reject);
      }),
    );
  }
});

test("a busy port number falls back to one the OS chooses, still on 127.0.0.1", async (t) => {
  const busy = net.createServer();
  await new Promise((r) => busy.listen(0, "127.0.0.1", r));
  t.after(() => new Promise((r) => busy.close(r)));
  const port = busy.address().port;
  const { host, listened } = await hostFor(t);
  const f = (await host.open(port, "127.0.0.1")).value;
  assert.notEqual(f.hostPort, port);
  assert.deepEqual(listened, [{ host: "127.0.0.1", port }, { host: "127.0.0.1", port: 0 }]);
});

test("jkb serve's port is never taken, even when it is free", async (t) => {
  const { host, listened } = await hostFor(t, { reserved: [7117] });
  const f = (await host.open(7117, "127.0.0.1")).value;
  assert.notEqual(f.hostPort, 7117);
  assert.deepEqual(listened, [{ host: "127.0.0.1", port: 0 }]);
  // The default address's port, spelled once in the generated wire module.
  const index = fs.readFileSync(path.join(src, "main", "index.ts"), "utf8");
  assert.match(index, /portOf\(`http:\/\/\$\{DEFAULT_DAEMON_ADDR\}`\), portOf\(url\)\]/);
  const code = fs
    .readFileSync(path.join(src, "main", "previews.ts"), "utf8")
    .split("\n")
    .filter((l) => !/^\s*(\/\/|\*|\/\*\*)/.test(l));
  assert.deepEqual(code.filter((l) => l.includes("7117")), [], "previews.ts does not respell the port outside its comments");
});

test("a bind error other than a busy or forbidden port is not retried anywhere else", async (t) => {
  const made = standinEnv();
  made.env.listen = (host, port) => {
    made.listened.push({ host, port });
    return Promise.reject(Object.assign(new Error("listen EADDRNOTAVAIL"), { code: "EADDRNOTAVAIL" }));
  };
  const host = new PreviewHost(made.env);
  const r = await host.open(4321, "127.0.0.1");
  assert.equal(r.ok, false);
  assert.match(r.error, /EADDRNOTAVAIL/);
  assert.deepEqual(made.listened, [{ host: "127.0.0.1", port: 4321 }]);
});

test("a server that came up anywhere but 127.0.0.1 is closed and refused", async () => {
  const made = standinEnv();
  made.env.listen = async (_host, port) => {
    made.listened.push({ host: "0.0.0.0", port });
    const s = net.createServer();
    await new Promise((r) => s.listen(0, "0.0.0.0", r));
    return s;
  };
  const host = new PreviewHost(made.env);
  const r = await host.open(4321, "127.0.0.1");
  assert.equal(r.ok, false, JSON.stringify(r));
  assert.deepEqual(host.list(), []);
});

test("the renderer's arguments are checked before anything runs", async (t) => {
  const { host, spawned, listened } = await hostFor(t);
  for (const [port, address] of [
    [0, "127.0.0.1"],
    [70000, "127.0.0.1"],
    ["80", "127.0.0.1"],
    [NaN, "127.0.0.1"],
    [80.5, "127.0.0.1"],
    [-1, "127.0.0.1"],
    [8080, "172.17.0.2"],
    [8080, "localhost"],
    [8080, "127.0.0.1 -x"],
    [8080, undefined],
  ]) {
    const r = await host.open(port, address);
    assert.equal(r.ok, false, `${JSON.stringify([port, address])} was refused`);
  }
  assert.equal(spawned.length, 0);
  assert.equal(listened.length, 0);
});

// ---- the command ------------------------------------------------------------------------------------

test("the relay argv is exactly the design's, and an IPv6 listener is reached on [::1]", () => {
  assert.deepEqual(relayArgs("jkb-dev", "tcp4", 4321), ["exec", "-i", "jkb-dev", "/usr/bin/socat", "-", "TCP4:127.0.0.1:4321"]);
  assert.deepEqual(relayArgs("jkb-alt", "tcp6", 5173), ["exec", "-i", "jkb-alt", "/usr/bin/socat", "-", "TCP6:[::1]:5173"]);
  assert.equal(shared.targetOf("127.0.0.1"), "tcp4");
  assert.equal(shared.targetOf("0.0.0.0"), "tcp4");
  assert.equal(shared.targetOf("::1"), "tcp6");
  assert.equal(shared.targetOf("::"), "tcp6");
});

test("a container name that could be a flag is refused, and a missing docker says where it looked", async (t) => {
  for (const container of ["-it", "", "jkb dev", "--privileged"]) {
    const { host, spawned, listened } = await hostFor(t, { container });
    const r = await host.open(4321, "127.0.0.1");
    assert.equal(r.ok, false);
    assert.match(r.error, /not a container name/);
    assert.equal((await host.listeners()).ok, false);
    assert.equal(spawned.length + listened.length, 0);
  }
  const made = standinEnv();
  made.env.docker = () => undefined;
  const bare = new PreviewHost(made.env);
  const r = await bare.open(4321, "127.0.0.1");
  assert.equal(r.ok, false);
  assert.equal(r.error, "docker not found (looked in /usr/bin, /usr/local/bin, as run.sh does)");
  assert.equal((await bare.listeners()).error, r.error);
  assert.equal(made.spawned.length + made.listened.length, 0);
});

test("the image has socat where the relay runs it", () => {
  const dockerfile = fs.readFileSync(repoFile(".container/Dockerfile"), "utf8");
  assert.match(dockerfile, /apt-get install[^\n]*\n?[^\n]*\bsocat\b/);
  assert.equal(previews.CONTAINER_SOCAT, "/usr/bin/socat");
});

// ---- the cap ----------------------------------------------------------------------------------------

/** A relay child with no process behind it: streams that stay open until it is killed or its stdin ends. */
function fakeChild() {
  const child = new EventEmitter();
  child.stdin = new PassThrough();
  child.stdout = new PassThrough();
  child.stderr = new PassThrough();
  child.exitCode = null;
  child.signalCode = null;
  const exit = () => {
    if (child.exitCode !== null) return;
    child.exitCode = 0;
    child.stdout.end();
    child.stderr.end();
    setImmediate(() => child.emit("close", 0, null));
  };
  child.stdin.on("finish", exit);
  child.kill = () => {
    exit();
    return true;
  };
  return child;
}

test(`the ${shared.MAX_CONNECTIONS + 1}th concurrent connection is closed at once and counted`, async (t) => {
  assert.equal(shared.MAX_CONNECTIONS, 64);
  const made = standinEnv();
  let spawns = 0;
  made.env.spawn = () => {
    spawns++;
    return fakeChild();
  };
  const host = new PreviewHost(made.env);
  t.after(() => host.closeAll());
  const f = (await host.open(await freePort(), "127.0.0.1")).value;
  const socks = [];
  t.after(() => socks.forEach((s) => s.destroy()));
  for (let i = 0; i < shared.MAX_CONNECTIONS; i++) socks.push(await connect(f.hostPort));
  await until("64 relays", () => host.list()[0].connections === shared.MAX_CONNECTIONS);
  const extra = await connect(f.hostPort);
  extra.on("error", () => undefined);
  await closed(extra);
  await until("the refusal counted", () => host.list()[0].refused === 1);
  assert.equal(host.list()[0].connections, shared.MAX_CONNECTIONS);
  assert.equal(spawns, shared.MAX_CONNECTIONS, "no relay was started for it");
  // One ending frees a place.
  socks.pop().end();
  await until("63 relays", () => host.list()[0].connections === shared.MAX_CONNECTIONS - 1);
  socks.push(await connect(f.hostPort));
  await until("64 again", () => host.list()[0].connections === shared.MAX_CONNECTIONS);
  assert.equal(host.list()[0].refused, 1);
});

// ---- main's channels --------------------------------------------------------------------------------

test("main's four preview channels are the trusted page's, and the browser opens only at the forward's own URL", () => {
  const index = fs.readFileSync(path.join(src, "main", "index.ts"), "utf8");
  for (const channel of ["previewListeners", "previewOpen", "previewClose", "previewList"]) {
    const handler = new RegExp(`ipcMain\\.handle\\(BRIDGE_CHANNELS\\.${channel},[\\s\\S]*?\\n {2}\\}\\);`).exec(index);
    assert.ok(handler, `a ${channel} handler`);
    assert.match(handler[0], /=> \{\n\s*assertTrusted\(event\);/, `${channel} checks its sender first`);
  }
  // Exactly one openExternal in main, with what the forward main holds says.
  const opens = [...index.matchAll(/shell\.openExternal\(([^)]*)\)/g)].map((m) => m[1]);
  assert.deepEqual(opens, ["target"]);
  assert.match(index, /const target = previews\.openTarget\(opened\.value\.id\);/);
  assert.match(index, /previews\.closeAll\(\)/, "quitting closes every forward");
  const preload = fs.readFileSync(path.join(src, "preload", "index.ts"), "utf8");
  assert.match(preload, /open: \(containerPort, address\) => ipcRenderer\.invoke\(BRIDGE_CHANNELS\.previewOpen, containerPort, address\)/);
  assert.match(preload, /close: \(id\) => ipcRenderer\.invoke\(BRIDGE_CHANNELS\.previewClose, id\)/);
});

test("openTarget is the forward's own URL, and nothing for a forward that is not open", async (t) => {
  const { host } = await hostFor(t);
  const f = (await host.open(await freePort(), "127.0.0.1")).value;
  assert.equal(host.openTarget(f.id), shared.forwardUrl(f.hostPort));
  assert.equal(host.openTarget("not-a-forward"), undefined);
  host.close(f.id);
  assert.equal(host.openTarget(f.id), undefined);
});

// ---- the renderer's grouping ------------------------------------------------------------------------

const L = (port, { address = "127.0.0.1", pid = 1, repo = null, checkout = null, command = "node" } = {}) => ({
  address,
  port,
  pid,
  command,
  cwd: repo === null ? null : `/home/vscode/repos/${repo}`,
  repo,
  checkout,
});

test("groupListeners: repositories by name, Other last; own directory before session checkouts; rows by port", () => {
  const groups = group.groupListeners([
    L(5173, { repo: "site", checkout: "fix-nav" }),
    L(4321, { repo: "site" }),
    L(3000, { repo: "jkb" }),
    L(9000, { pid: null, repo: "jkb" }), // no process seen: Other, whatever its directory
    L(80, { repo: null }),
    L(4000, { repo: "site", checkout: "a-first" }),
    L(4321, { repo: "site", address: "::1" }),
  ]);
  assert.deepEqual(
    groups.map((g) => [g.repo, g.checkouts.map((c) => [c.checkout, c.rows.map((r) => `${r.listener.address}:${r.listener.port}`)])]),
    [
      ["jkb", [[null, ["127.0.0.1:3000"]]]],
      [
        "site",
        [
          [null, ["127.0.0.1:4321", "::1:4321"]],
          ["a-first", ["127.0.0.1:4000"]],
          ["fix-nav", ["127.0.0.1:5173"]],
        ],
      ],
      [null, [[null, ["127.0.0.1:80", "127.0.0.1:9000"]]]],
    ],
  );
});

test("groupListeners: each row knows its forward and whether it can be forwarded; stray forwards are listed", () => {
  const fwd = { id: "f1", containerPort: 4321, target: "tcp4", hostPort: 4321, url: "http://127.0.0.1:4321/", repo: "site", openedAt: "", connections: 2, refused: 0, lastError: null };
  const gone = { ...fwd, id: "f2", containerPort: 9999 };
  const rows = group.groupListeners([L(4321, { repo: "site" }), L(80, { address: "172.17.0.2", repo: "site" })], [fwd, gone])[0].checkouts[0].rows;
  assert.deepEqual(
    rows.map((r) => [r.listener.port, r.forwardable, r.forward?.id]),
    [
      [80, false, undefined],
      [4321, true, "f1"],
    ],
  );
  assert.deepEqual(group.strayForwards([L(4321)], [fwd, gone]).map((f) => f.id), ["f2"]);
  assert.deepEqual(group.groupListeners([]), []);
});

test("the Shells tab carries the Previews strip above its shells, and says so in its summary", () => {
  const shells = fs.readFileSync(path.join(src, "renderer", "src", "tabs", "ShellsTab.tsx"), "utf8");
  assert.match(shells, /<section className="shells-tab terminal-pane" aria-label="Shells">\n\s*<PreviewsPanel \/>/);
  const tabs = fs.readFileSync(path.join(src, "renderer", "src", "tabs.ts"), "utf8");
  assert.match(tabs, /and preview a dev server running in the container/);
});
