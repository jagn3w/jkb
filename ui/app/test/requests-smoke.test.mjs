//! A session's run requests in the built app, in Electron (the Sessions tab design, and the
//! Executions design it carries): the session's chip carries the red dot while a request waits; its
//! needs-you rail shows the request as its command, escaped, and where it runs; *Review & run* opens
//! the full review in a request sub-tab of its own ("exec-1 · review", after Agents & rules), where Run stays disabled while main cannot say what would run
//! (here: the directory is not on this machine) and Decline asks for a note before it sends anything;
//! a failure not yet opened is in the rail with its exit code and dot, a run that succeeded is listed
//! below it with no dot (uncounted, reopenable), and opening the failure shows its output and moves it
//! from the failures to the recent runs.
//
// The app talks to a stand-in `jkb serve` on loopback (lifecycle-smoke.test.mjs's pattern) answering
// `hello`, the registry (`session.list`, `notify.open_sessions`), `exec.list` (every session's, and one
// session's), `exec.status`, `exec.decline` and the feeds' `mq.*`; anything else is refused, which the
// tab survives (no names from `session.summary`, no designs' prompts). The skip, and where a skip is a
// failure, are electron-harness.mjs's.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as http from "node:http";
import * as os from "node:os";
import * as path from "node:path";
import test, { after, before } from "node:test";

import { _electron as electron } from "playwright-core";

import { appDir, binary, mainEntry, quit, smokeSkip } from "./electron-harness.mjs";

const skip = smokeSkip();
const TOKEN = "requests-smoke-token";
const PIN = { head: "a".repeat(40), changes: "b".repeat(64) };
const NOW = Date.now();
const base = {
  topic: "exec/1", target: "host", dir_side: "host", session: "sess-1", role: "implementer", agent_type: "implementer",
  timeout_ms: 900000, created_at: NOW, expires_at: NOW + 3_600_000, pin: PIN,
};
const PENDING = { ...base, id: "exec-1", state: "pending", dir: "/nowhere/repo", argv: ["rm", "-rf‮", "x "], reason: "the sandbox cannot reach docker" };
const tail = (s) => ({ tail_b64: Buffer.from(s).toString("base64"), total_bytes: s.length, truncated: false, chunks: 1 });
const FINISHED = {
  ...base, id: "exec-2", topic: "exec/2", state: "finished", dir: "/nowhere/repo", argv: ["make"], reason: "build", outcome: "exited", exit_status: 0,
  started_at: NOW - 5_000, ended_at: NOW - 2_000, output: tail("built\n"),
};
const FAILED = {
  ...base, id: "exec-3", topic: "exec/3", state: "finished", dir: "/nowhere/repo", argv: ["make", "check"], reason: "check", outcome: "exited", exit_status: 2,
  // Ended after the app's first start, so its failure is one the operator has not seen.
  started_at: NOW + 60_000, ended_at: NOW + 90_000, output: tail("error: the check failed\n"),
};
const ALL = [PENDING, FINISHED, FAILED];
const declines = [];

const holder = { session: "sess-1", pid: "1", instance: "host#boot", cwd: "/nowhere/repo", started_at: NOW - 60_000, start_source: null, seen_at: NOW, ended_at: null, end_reason: null };

function answer(req) {
  switch (req.op) {
    case "session.list":
      return { result: "claude_sessions", sessions: [holder], next: null };
    case "notify.open_sessions":
      return { result: "sessions", sessions: [] };
    case "exec.list": {
      let rows = req.state === undefined ? ALL : ALL.filter((r) => r.state === req.state);
      if (req.session !== undefined) rows = rows.filter((r) => r.session === req.session);
      if (req.newest_first === true) rows = [...rows].reverse();
      return { result: "exec_requests", requests: rows };
    }
    case "exec.status": {
      const row = ALL.find((r) => r.id === req.id);
      return row === undefined ? undefined : { result: "exec_request", request: row };
    }
    case "exec.decline":
      declines.push(req);
      return { result: "exec_request", request: { ...PENDING, state: "declined", note: req.note } };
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

let server;
let app;
let page;
let home;

before(async () => {
  if (skip !== undefined) return;
  assert.ok(fs.existsSync(mainEntry), `${mainEntry} is missing: run pnpm run build first`);
  server = http.createServer((req, res) => {
    let body = "";
    req.on("data", (c) => (body += c));
    req.on("end", () => {
      const reply = (status, value) => {
        res.writeHead(status, { "content-type": "application/json" });
        res.end(JSON.stringify(value));
      };
      if (req.headers.authorization !== `Bearer ${TOKEN}`) return reply(401, { code: "unauthorized", message: "bad token" });
      if (req.method === "GET" && req.url === "/v1/hello") {
        return reply(200, { protocol: 1, schema_version: 1, supported_schema: 1, ops: ["exec.list", "exec.decline", "session.list"] });
      }
      let parsed;
      try {
        parsed = JSON.parse(body);
      } catch {
        parsed = {};
      }
      const out = req.method === "POST" && req.url?.startsWith("/v1/op") ? answer(parsed) : undefined;
      // A long-poll waits a little, as the daemon's does, rather than spinning the feed.
      const send = () => (out === undefined ? reply(400, { code: "invalid", message: `the stand-in does not serve ${parsed.op}` }) : reply(200, out));
      if (parsed.op === "mq.poll") setTimeout(send, 500);
      else send();
    });
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  const port = server.address().port;
  home = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-requests-smoke-"));
  const tokenDir = path.join(home, ".jkb", "daemon", String(port));
  fs.mkdirSync(tokenDir, { recursive: true });
  fs.writeFileSync(path.join(tokenDir, "token"), TOKEN, { mode: 0o600 });
  app = await electron.launch({
    executablePath: binary,
    args: [appDir],
    env: { ...process.env, HOME: home, JKB_REMOTE: `127.0.0.1:${port}`, JKB_REMOTE_TOKEN_FILE: "", ELECTRON_RENDERER_URL: "", JKB_APP_FROM_CHECKOUT: "1" },
  });
  page = await app.firstWindow();
  await page.waitForSelector('[role="tablist"]');
  await page.getByRole("tab", { name: "Sessions", exact: true }).click();
});

after(async () => {
  if (app !== undefined) await quit(app);
  if (server !== undefined) await new Promise((r) => server.close(r));
  if (home !== undefined) fs.rmSync(home, { recursive: true, force: true });
});

test("the session's chip carries the dot, and its request is shown by its command and where it runs", { skip }, async () => {
  const pane = page.locator("#pane-sessions");
  const chip = pane.locator(".session-chip").first();
  await chip.locator(".needs-dot").waitFor();
  assert.equal(await page.locator("#tab-sessions .needs-dot").count(), 1, "and so does the tab");
  const card = pane.getByRole("article", { name: "Run request exec-1" });
  await card.waitFor();
  // innerText: the command as shown, without its explanation (a hidden node, for aria-describedby).
  assert.equal(await card.locator(".request-command code").innerText(), "rm -rf\\u{202e} x␠");
  assert.equal(await card.locator('.target-badge[data-target="host"]').textContent(), "HOST");
  assert.equal(await card.locator(".request-id").innerText(), "exec-1", "its number, as sessions name it");
  assert.equal(await card.getByRole("button", { name: "Run", exact: true }).count(), 0, "Run is only in the review");
});

test("Review & run shows the full argv; Run stays disabled; Decline needs a note", { skip }, async () => {
  const pane = page.locator("#pane-sessions");
  await pane.getByRole("article", { name: "Run request exec-1" }).getByRole("button", { name: "Review & run" }).click();
  // The review is a request sub-tab of its own, after Agents & rules, and its page: no overlay.
  const tabs = pane.getByRole("tablist", { name: "Session", exact: true }).getByRole("tab");
  await pane.getByRole("tab", { name: "exec-1 · review" }).waitFor();
  assert.equal(await tabs.last().getAttribute("aria-selected"), "true", "opened and shown, last in the row");
  assert.equal(await pane.getByRole("dialog").count(), 0, "nothing floats over the sub-tabs");
  const review = pane.getByRole("tabpanel", { name: "exec-1 · review" });
  await review.waitFor();
  // Covered by the page, the rail and the terminal are inert: out of reach of the keyboard and pointer.
  assert.equal(await pane.locator(".needs-rail").getAttribute("inert"), "");
  assert.equal(await pane.locator(".session-stage").getAttribute("inert"), "");
  const argv = review.getByRole("list", { name: "argv" }).locator("li");
  assert.deepEqual(await argv.locator("code").allTextContents(), ["rm", "-rf\\u{202e}", "x␠"]);
  assert.match(await review.textContent(), /the sandbox cannot reach docker/);
  const run = review.getByRole("button", { name: "Run", exact: true });
  // The directory is not on this machine: main says so, and Run stays disabled.
  await page.waitForFunction(() => !document.body.textContent?.includes("Pinning the tree"));
  assert.equal(await run.isDisabled(), true);
  assert.equal(await run.getAttribute("tabindex"), "-1", "the keyboard never lands on Run");
  await review.getByRole("button", { name: "Decline…" }).click();
  const submit = review.getByRole("button", { name: "Decline", exact: true });
  assert.equal(await submit.isDisabled(), true, "no note, no decline");
  await review.getByRole("textbox").fill("ask for make check");
  await submit.click();
  for (let i = 0; i < 50 && declines.length === 0; i++) await new Promise((r) => setTimeout(r, 100));
  assert.deepEqual(declines.map((d) => [d.id, d.note]), [["exec-1", "ask for make check"]]);
  // Closing the review closes its tab, and the Terminal sub-tab with its rail is live again.
  await review.getByRole("button", { name: "Close the review" }).click();
  await pane.getByRole("tab", { name: "exec-1 · review" }).waitFor({ state: "detached" });
  assert.equal(await pane.locator(".needs-rail").getAttribute("inert"), null);
});

test("the rail holds an unopened failure, with its exit code and dot, until its output is opened; a success is below, uncounted", { skip }, async () => {
  const pane = page.locator("#pane-sessions");
  // The rail is beside the Terminal sub-tab: shown first, so no page covers it (whatever the last
  // test left open).
  await pane.locator('.session-subtabs [role="tab"]').first().click();
  const failed = pane.getByRole("button", { name: "Output of exec-3" });
  await failed.waitFor();
  assert.match(await failed.textContent(), /exit 2/);
  assert.equal(await failed.locator(".history-status").getAttribute("data-alert"), "true");
  assert.equal(await failed.locator(".needs-dot").count(), 1);
  // A run that succeeded needs nothing of you: it is listed below what does, with no dot, so it can be
  // reopened from here (operator, 2026-12-17: a closed request's tab left no way back to it).
  const recent = pane.getByRole("list", { name: "Running and recent runs" });
  const succeeded = recent.getByRole("button", { name: "Output of exec-2" });
  await succeeded.waitFor();
  assert.equal(await succeeded.locator(".needs-dot").count(), 0);
  assert.equal(await recent.getByRole("button", { name: "Output of exec-3" }).count(), 0, "an unseen failure is listed once, above");
  await failed.click();
  // Its output opens in a request sub-tab of its own.
  const output = pane.getByRole("tabpanel", { name: "exec-3 · output" });
  await output.locator(".exec-pre", { hasText: "the check failed" }).waitFor();
  // Seen, it leaves the failures and joins the recent runs, still reopenable.
  await pane.getByRole("list", { name: "Failed runs you have not opened" }).waitFor({ state: "detached" });
  await recent.getByRole("button", { name: "Output of exec-3" }).waitFor();
  const kept = await page.evaluate(() => JSON.parse(window.localStorage.getItem("jkb.app.exec.opened") ?? "{}"));
  assert.deepEqual(kept.ids, ["exec-3"], "opened is the window's own record");
});

