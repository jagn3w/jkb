//! A stand-in `jkb serve` on loopback for the Electron smokes: `hello`, then each op answered by the
//! smoke's own `answer(req)`, anything else refused. Every op a smoke serves is checked against
//! `Request::OPS` (`SERVED_OPS`, generated into @jkb/core from crates/jkb-api), so a renamed or
//! invented op fails there rather than passing against a fiction. The app finds it through a HOME of
//! its own holding the token where `jkb serve` would write one.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as http from "node:http";
import * as os from "node:os";
import * as path from "node:path";

import { SERVED_OPS } from "../../core/dist/index.js";

/** The op names `jkb serve` advertises: `Request::OPS`, as the generated wire module has them. */
export function realOps() {
  assert.ok(SERVED_OPS.length > 0, "SERVED_OPS is empty");
  return new Set(SERVED_OPS);
}

/** The ops in `served` that `jkb serve` does not have: empty, or the smoke serves a fiction. */
export function unknownOps(served) {
  const ops = realOps();
  return served.filter((op) => !ops.has(op));
}

/** The feeds' answers every smoke gives: a group, no messages, a delete. */
export function feedAnswer(req) {
  switch (req.op) {
    case "mq.group_create":
      return { result: "created", created: true };
    case "mq.poll":
      return { result: "messages", messages: [] };
    case "mq.group_delete":
      return { result: "group_deleted", deleted: true };
    default:
      return undefined;
  }
}

const REFUSAL = Symbol("refusal");

/** An answer that is jkb's refusal: `status`, with the `ApiError` body `{ code, message }`. */
export function refusal(status, code, message) {
  return { [REFUSAL]: { status, error: { code, message } } };
}

export const FEED_OPS = ["mq.group_create", "mq.poll", "mq.group_delete"];

/**
 * Start the stand-in: `answer(req)` gives each op's reply (`undefined`: refused), `served` is what
 * `hello` advertises. Answers `{ port, home, env, close }`: `env` is what the app is launched with
 * beyond `process.env`, and `close` stops the server and removes the HOME.
 */
export async function startStandin({ token, served, answer, prefix = "jkb-app-smoke-" }) {
  const server = http.createServer((req, res) => {
    let body = "";
    req.on("data", (c) => (body += c));
    req.on("end", () => {
      const reply = (status, value) => {
        res.writeHead(status, { "content-type": "application/json" });
        res.end(JSON.stringify(value));
      };
      if (req.headers.authorization !== `Bearer ${token}`) return reply(401, { code: "unauthorized", message: "bad token" });
      if (req.method === "GET" && req.url === "/v1/hello") {
        return reply(200, { protocol: 1, schema_version: 1, supported_schema: 1, ops: served });
      }
      let parsed;
      try {
        parsed = JSON.parse(body);
      } catch {
        parsed = {};
      }
      const out = req.method === "POST" && req.url?.startsWith("/v1/op") ? answer(parsed) : undefined;
      const send = () =>
        out === undefined
          ? reply(400, { code: "invalid", message: `the stand-in does not serve ${parsed.op}` })
          : out[REFUSAL] !== undefined
            ? reply(out[REFUSAL].status, out[REFUSAL].error)
            : reply(200, out);
      // A long-poll waits a little, as the daemon's does, rather than spinning the feed.
      if (parsed.op === "mq.poll") setTimeout(send, 500);
      else send();
    });
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  const port = server.address().port;
  const home = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  const tokenDir = path.join(home, ".jkb", "daemon", String(port));
  fs.mkdirSync(tokenDir, { recursive: true });
  fs.writeFileSync(path.join(tokenDir, "token"), token, { mode: 0o600 });
  return {
    port,
    home,
    // JKB_APP_FROM_CHECKOUT: this is the checkout's build, which refuses to start without it (D53.3).
    env: { ...process.env, HOME: home, JKB_REMOTE: `127.0.0.1:${port}`, JKB_REMOTE_TOKEN_FILE: "", ELECTRON_RENDERER_URL: "", JKB_APP_FROM_CHECKOUT: "1" },
    close: async () => {
      await new Promise((r) => server.close(r));
      fs.rmSync(home, { recursive: true, force: true });
    },
  };
}
