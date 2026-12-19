//! A session's History drawn as Lanes in the built app, in Electron (the Sessions usability design,
//! Point 5): with 40 tasks and a title 300 characters long, nothing covers a lane's label, the range
//! picker is a controls row above the legend, and every task pill in the strip is one line, no wider
//! than the strip. history-lanes.test.mjs guards the cause without a window; this guards the picture.
//
// The app talks to a stand-in `jkb serve` on loopback (requests-smoke.test.mjs's pattern) answering
// `hello`, the registry (`session.list`, `notify.open_sessions`), `session.summary` and
// `timeline.session` from fixtures/history-lanes.mjs, an empty `exec.list`, and the feeds' `mq.*`;
// anything else is refused, which the tab survives. The skip, and where a skip is a failure, are
// electron-harness.mjs's.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as http from "node:http";
import * as os from "node:os";
import * as path from "node:path";
import test, { after, before } from "node:test";

import { _electron as electron } from "playwright-core";

import { appDir, binary, mainEntry, quit, smokeSkip } from "./electron-harness.mjs";
import { lanesFixture } from "./fixtures/history-lanes.mjs";

const skip = smokeSkip();
const TOKEN = "history-lanes-smoke-token";
const SESSION = "sess-lanes";
const NOW = Date.now();
const F = lanesFixture(NOW, SESSION);

const holder = { session: SESSION, pid: "1", instance: "host#boot", cwd: "/w", started_at: NOW - 72 * 3_600_000, start_source: null, seen_at: NOW, ended_at: null, end_reason: null };

function answer(req) {
  switch (req.op) {
    case "session.list":
      return { result: "claude_sessions", sessions: [holder], next: null };
    case "notify.open_sessions":
      return { result: "sessions", sessions: [] };
    case "session.summary":
      return { result: "session_summaries", sessions: [F.card] };
    case "timeline.session":
      return { result: "timeline_session", timeline: F.timeline };
    case "exec.list":
      return { result: "exec_requests", requests: [] };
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
        return reply(200, { protocol: 1, schema_version: 1, supported_schema: 1, ops: ["session.list", "session.summary", "timeline.session", "exec.list"] });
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
  home = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-history-lanes-smoke-"));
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

test("Lanes: every label is uncovered, the range picker sits above the legend, and each task pill is one line", { skip }, async () => {
  const pane = page.locator("#pane-sessions");
  await pane.locator(".session-chip").first().click();
  await pane.getByRole("tablist", { name: "Session", exact: true }).getByRole("tab", { name: "History", exact: true }).click();
  await pane.getByRole("radiogroup", { name: "View" }).getByRole("radio", { name: "Lanes" }).click();
  await pane.locator(".lanes-grid button.lanes-label").first().waitFor();

  const seen = await page.evaluate(() => {
    const box = (el) => el.getBoundingClientRect();
    // Each label is scrolled into view first: below the window's fold, elementFromPoint finds nothing.
    const labels = [...document.querySelectorAll(".lanes-grid button.lanes-label")].map((l) => {
      l.scrollIntoView({ block: "center" });
      const b = box(l);
      const hit = document.elementFromPoint(b.left + b.width / 2, b.top + b.height / 2);
      return { text: l.textContent ?? "", covered: hit === null || !(hit === l || l.contains(hit)), by: hit === null ? null : hit.className };
    });
    const picker = document.querySelector('[role="radiogroup"][aria-label="Range"]')?.closest(".journal-controls");
    const legend = document.querySelector('[aria-label="Legend"]');
    const strip = document.querySelector(".journal-held");
    const chips = [...document.querySelectorAll(".journal-held .journal-chip")].map((c) => {
      const b = box(c);
      const style = getComputedStyle(c);
      const line = Number.parseFloat(style.lineHeight) || Number.parseFloat(style.fontSize) * 1.2;
      return { height: b.height, width: b.width, line, padding: Number.parseFloat(style.paddingTop) + Number.parseFloat(style.paddingBottom) + Number.parseFloat(style.borderTopWidth) + Number.parseFloat(style.borderBottomWidth) };
    });
    const pickerLine = picker === null || picker === undefined ? null : Number.parseFloat(getComputedStyle(picker).lineHeight) || Number.parseFloat(getComputedStyle(picker).fontSize) * 1.2;
    return {
      labels,
      picker: picker === null || picker === undefined ? null : { ...box(picker).toJSON(), line: pickerLine },
      legend: legend === null ? null : box(legend).toJSON(),
      strip: strip === null ? null : box(strip).toJSON(),
      chips,
    };
  });

  assert.ok(seen.labels.length >= 11, `every lane is drawn (${seen.labels.length})`);
  for (const l of seen.labels) {
    assert.notEqual(l.text.trim(), "", "a lane has a name");
    assert.equal(l.covered, false, `nothing covers the label "${l.text.slice(0, 40)}" (covered by ${l.by})`);
  }
  assert.ok(seen.picker !== null && seen.legend !== null, "the range picker and the legend are drawn");
  // Two text lines, with room for the buttons' frames: a picker stretched over the pane is far taller.
  assert.ok(seen.picker.height <= 2 * seen.picker.line + 16, `the range picker is a row (${seen.picker.height}px)`);
  assert.ok(seen.picker.bottom <= seen.legend.top, "the range picker is above the legend");
  assert.equal(seen.chips.length, 10, "one pill per held task");
  for (const c of seen.chips) {
    assert.ok(c.height - c.padding <= 1.5 * c.line, `a pill is one line (${c.height}px, line ${c.line}px)`);
    assert.ok(c.width <= seen.strip.width, "no pill is wider than the strip");
  }
});
