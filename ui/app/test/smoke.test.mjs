//! The built app, launched in Electron and driven by Playwright: one smoke per tab (D53.2).
//
// Finding the binary, the skip (and where a skip is a failure) and the bounded quit are shared with
// the other Electron smokes in electron-harness.mjs, which says why each is as it is.
//
// The app is pointed at a daemon that is not there (a closed loopback port, and a HOME of its
// own holding a token for that port), so it never talks to the operator's real `jkb serve`, and
// its request really goes out and is refused: the status reads unreachable for the transport,
// not for a missing token.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import * as fs from "node:fs";
import * as http from "node:http";
import * as os from "node:os";
import * as path from "node:path";
import test, { after, before } from "node:test";

import { _electron as electron } from "playwright-core";

import { appDir, binary, mainEntry, quit, smokeSkip } from "./electron-harness.mjs";

const skip = smokeSkip();

let app;
let page;
let home;
let port;

before(async () => {
  if (skip !== undefined) return;
  assert.ok(fs.existsSync(mainEntry), `${mainEntry} is missing: run pnpm run build first`);
  home = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-smoke-"));
  // A port nothing listens on: bind one, note it, close it.
  const probe = http.createServer();
  await new Promise((r) => probe.listen(0, "127.0.0.1", r));
  port = probe.address().port;
  await new Promise((r) => probe.close(r));
  // A token where jkb serve on that port would write one, so the hello gets as far as the socket.
  const tokenDir = path.join(home, ".jkb", "daemon", String(port));
  fs.mkdirSync(tokenDir, { recursive: true });
  fs.writeFileSync(path.join(tokenDir, "token"), "smoke-token", { mode: 0o600 });

  app = await electron.launch({
    executablePath: binary,
    args: [appDir],
    // JKB_APP_FROM_CHECKOUT: this is the checkout's build, which refuses to start without it (D53.3).
    env: { ...process.env, HOME: home, JKB_REMOTE: `127.0.0.1:${port}`, JKB_REMOTE_TOKEN_FILE: "", ELECTRON_RENDERER_URL: "", JKB_APP_FROM_CHECKOUT: "1" },
  });
  page = await app.firstWindow();
  await page.waitForSelector('[role="tablist"]');
});

after(async () => {
  if (app !== undefined) await quit(app);
  if (home !== undefined) fs.rmSync(home, { recursive: true, force: true });
});

// The installed copy is what runs (D53.3): the checkout's build, started without the opt-in, says
// why and exits before it opens a window.
test("run from a checkout without JKB_APP_FROM_CHECKOUT=1, the app refuses to start", { skip }, () => {
  const env = { ...process.env, HOME: home, ELECTRON_RENDERER_URL: "" };
  delete env.JKB_APP_FROM_CHECKOUT;
  const r = spawnSync(binary, [appDir], { env, encoding: "utf8", timeout: 30_000 });
  assert.equal(r.status, 1, `exit ${r.status}, signal ${r.signal}; stderr: ${r.stderr}`);
  assert.match(r.stderr, /not running from its installed copy/);
  assert.match(r.stderr, /JKB_APP_FROM_CHECKOUT=1/);
});

// D53.1: an inherited ELECTRON_RENDERER_URL must not make a remote page the one main trusts with
// the bridge. Which URLs pass is pinned by dev-renderer.test.mjs; this is the refusal, in main.
test("pointed at a renderer off loopback, the app refuses to start", { skip }, () => {
  const env = { ...process.env, HOME: home, JKB_APP_FROM_CHECKOUT: "1", JKB_APP_DEV_RENDERER: "1", ELECTRON_RENDERER_URL: "http://example.net" };
  const r = spawnSync(binary, [appDir], { env, encoding: "utf8", timeout: 30_000 });
  assert.equal(r.status, 1, `exit ${r.status}, signal ${r.signal}; stderr: ${r.stderr}`);
  assert.match(r.stderr, /must be an http:\/\/ URL on loopback/);
});

// What the window was made with, from main: the renderer-side checks below cannot see `sandbox`
// (a renderer with `sandbox: false` but context isolation still shows no require or process).
test("the window's renderer is sandboxed and isolated, with no Node integration", { skip }, async () => {
  const prefs = await app.evaluate(({ BrowserWindow }) => {
    const contents = BrowserWindow.getAllWindows()[0]?.webContents;
    if (contents === undefined) return "no window";
    // Undocumented but long-standing (Electron's own lib reads it); if it goes, this fails loudly.
    if (typeof contents.getLastWebPreferences !== "function") return "no getLastWebPreferences";
    const p = contents.getLastWebPreferences();
    return { sandbox: p.sandbox, contextIsolation: p.contextIsolation, nodeIntegration: p.nodeIntegration, webviewTag: p.webviewTag };
  });
  assert.deepEqual(prefs, { sandbox: true, contextIsolation: true, nodeIntegration: false, webviewTag: false });
});

test("the renderer has no Node, only the bridge", { skip }, async () => {
  const globals = await page.evaluate(() => ({
    require: typeof globalThis.require,
    process: typeof globalThis.process,
    bridge: Object.keys(window.jkb).sort(),
  }));
  assert.deepEqual(globals, { require: "undefined", process: "undefined", bridge: ["code", "container", "design", "exec", "hello", "info", "notify", "op", "sessions", "terminal"] });
});

test("the daemon's status is shown, and an absent daemon reads unreachable", { skip }, async () => {
  const status = page.locator(".daemon-status");
  await status.and(page.locator('[data-state="failed"]')).waitFor();
  assert.match(await status.innerText(), /unreachable/);
  // The request went out (the token was read) and nothing answered on the port.
  assert.match(await status.getAttribute("title"), new RegExp(`cannot reach jkb serve at http://127\\.0\\.0\\.1:${port}`));
});

test("the window opens on Sessions, with the tabs in order of use", { skip }, async () => {
  // By id: a tab's text would include a dot's hidden explanation (Setup's, on a machine whose
  // container is stopped).
  assert.deepEqual(
    await page.locator('.tablist [role="tab"]').evaluateAll((tabs) => tabs.map((t) => t.id)),
    ["tab-sessions", "tab-queue", "tab-design", "tab-code", "tab-shells", "tab-setup"],
  );
  assert.equal(await page.getByRole("tab", { name: "Sessions", exact: true }).getAttribute("aria-selected"), "true");
});

/** Show one of Setup's sections (the shell design, "Setup: Workflows and Container, one tab"). */
async function openSection(label) {
  await page.getByRole("tab", { name: "Setup", exact: true }).click();
  await page.locator("#pane-setup").getByRole("tab", { name: label, exact: true }).click();
}

for (const [id, label] of [
  ["workflows", "Workflows"],
  ["container", "Container"],
]) {
  test(`Setup's ${label} section opens in Setup, the other section hidden`, { skip }, async () => {
    await openSection(label);
    const section = page.locator(`#setup-${id}`);
    await section.waitFor({ state: "visible" });
    assert.equal(await page.getByRole("tab", { name: "Setup", exact: true }).getAttribute("aria-selected"), "true");
    assert.equal(await page.locator(`#setup-tab-${id}`).getAttribute("aria-selected"), "true");
    assert.equal((await section.getByRole("heading", { level: 1 }).textContent())?.trim(), label);
    assert.equal(await page.locator('.setup-tab > [role="tabpanel"]:visible').count(), 1, "only one section is shown");
    assert.equal(await page.locator('.panes > [role="tabpanel"]:visible').count(), 1, "only one pane is shown");
  });
}

for (const [id, label] of [
  ["design", "Design"],
  ["code", "Code"],
  ["queue", "Queue"],
  ["sessions", "Sessions"],
]) {
  test(`the ${label} tab opens its pane`, { skip }, async () => {
    const tab = page.getByRole("tab", { name: label, exact: true });
    await tab.click();
    const pane = page.locator(`#pane-${id}`);
    await pane.waitFor({ state: "visible" });
    assert.equal(await tab.getAttribute("aria-selected"), "true");
    // The text, not innerText: a pane may style its title (the Design sidebar's is an uppercase
    // label), and what is asserted is the heading's name.
    assert.equal((await pane.getByRole("heading", { level: 1 }).textContent())?.trim(), label);
    assert.equal(await page.locator('.panes > [role="tabpanel"]:visible').count(), 1, "only one pane is shown");
  });
}

// The fixed frame (operator feedback, 2026-10-14): each pane fills the row between the top bar and
// the terminal, the row itself never scrolls, and each tab's own region scrolls under a header that
// stays put. With no daemon the tabs are near empty, so each region is given a tall block to scroll
// first. `root` is the tab's own element, `region` what scrolls, `headers` what must stay in view.
// A pane bar is sticky within its own section (Workflows stacks two), so that one is checked with
// the block inside its section (`tallIn`), scrolled part way rather than to the end. The agents pane
// is drawn at its natural height below the Lifecycle picture, so the column scrolls as a whole: the
// region is first scrolled to where that section (`from`) meets its top, the bar's resting place,
// and then on by `by` within it. A `section` of Setup fills what its pane leaves under Setup's row
// of sections, down to the pane's bottom.
for (const { id, label, section, root, region, headers, tallIn = region, from, by } of [
  { id: "design", label: "Design", root: ".design-tab", region: ".design-sidebar", headers: [".design-sidebar .sidebar-bar"] },
  { id: "setup", label: "Workflows", section: "workflows", root: ".workflows-tab", region: ".workflows-main", headers: [".workflows-tab > .design-bar"] },
  {
    id: "setup",
    label: "Workflows",
    section: "workflows",
    root: ".workflows-tab",
    region: ".workflows-main",
    headers: [".workflows-tab > .design-bar", ".agents-pane .pane-bar"],
    tallIn: ".agents-pane .pane-body",
    from: ".agents-pane",
    by: 1000,
  },
  { id: "setup", label: "Container", section: "container", root: ".container-tab", region: ".container-body", headers: [".container-tab > .design-bar"] },
  { id: "sessions", label: "Sessions", root: ".sessions-tab", region: ".sessions-list", headers: [".sessions-tab > .design-bar"] },
  { id: "code", label: "Code", root: ".code-tab", region: ".code-files", headers: [".code-tab > .design-bar", ".code-files > .pane-bar"] },
  { id: "queue", label: "Queue", root: ".queue-tab", region: ".queue-body", headers: [".queue-tab > .design-bar"] },
]) {
  const how = by === undefined ? "to the end" : `${by}px within ${tallIn}${from === undefined ? "" : ` from the top of ${from}`}`;
  const what = section === undefined ? `the ${label} tab` : `Setup's ${label} section`;
  test(`${what} fills the frame, which never scrolls, and ${headers.join(", ")} stay in view scrolled ${how}`, { skip }, async () => {
    if (section === undefined) await page.getByRole("tab", { name: label, exact: true }).click();
    else await openSection(label);
    await page.locator(section === undefined ? `#pane-${id}` : `#setup-${section}`).waitFor({ state: "visible" });
    const got = await page.evaluate(
      ({ id, section, root, region, headers, tallIn, from, by }) => {
        const pane = document.getElementById(`pane-${id}`);
        // What the tab's root fills: its pane, or its section of Setup.
        const home = section === null ? pane : document.getElementById(`setup-${section}`);
        const panes = document.querySelector(".panes");
        const scroller = pane.querySelector(region);
        const tall = document.createElement("div");
        tall.style.height = "5000px";
        // Not shrinkable: in a flex column (the Design sidebar, the Workflows main column) an empty
        // item's automatic minimum is 0, so it would shrink to fit and leave nothing to scroll.
        tall.style.flex = "none";
        pane.querySelector(tallIn).append(tall);
        // Rounded up, so a sticky bar is already at rest when `before` is read.
        const offset = (el) => el.getBoundingClientRect().top - scroller.getBoundingClientRect().top + scroller.scrollTop;
        const start = from === null ? 0 : Math.ceil(offset(pane.querySelector(from)));
        scroller.scrollTop = start;
        const before = headers.map((h) => pane.querySelector(h).getBoundingClientRect().top);
        scroller.scrollTop = by === null ? scroller.scrollHeight : start + by;
        const box = pane.getBoundingClientRect();
        const after = headers.map((h) => {
          const r = pane.querySelector(h).getBoundingClientRect();
          return { top: r.top, inView: r.top >= box.top - 0.5 && r.bottom <= box.bottom + 0.5 };
        });
        const out = {
          scrolled: scroller.scrollTop,
          framesScroll: panes.scrollHeight - panes.clientHeight,
          paneScrolls: pane.scrollHeight - pane.clientHeight,
          paneHeight: pane.clientHeight,
          framesHeight: panes.clientHeight,
          rootHeight: home.querySelector(root).getBoundingClientRect().height,
          homeHeight: home.getBoundingClientRect().height,
          homeBottomGap: pane.getBoundingClientRect().bottom - home.getBoundingClientRect().bottom,
          before,
          after,
        };
        scroller.scrollTop = 0;
        tall.remove();
        return out;
      },
      { id, section: section ?? null, root, region, headers, tallIn, from: from ?? null, by: by ?? null },
    );
    assert.ok(got.scrolled > 0, `${region} scrolls its own content: ${JSON.stringify(got)}`);
    assert.equal(got.framesScroll, 0, `.panes has nothing to scroll: ${JSON.stringify(got)}`);
    assert.equal(got.paneScrolls, 0, `the pane has nothing to scroll: ${JSON.stringify(got)}`);
    assert.equal(got.paneHeight, got.framesHeight, "the pane fills the row");
    assert.ok(Math.abs(got.rootHeight - got.homeHeight) <= 1, `the tab fills its pane or section: ${JSON.stringify(got)}`);
    assert.ok(Math.abs(got.homeBottomGap) <= 1, `down to the pane's bottom: ${JSON.stringify(got)}`);
    got.after.forEach((a, i) => {
      assert.ok(a.inView, `${headers[i]} is in view scrolled ${how}: ${JSON.stringify(got)}`);
      assert.ok(Math.abs(a.top - got.before[i]) <= 0.5, `${headers[i]} did not move: ${JSON.stringify(got)}`);
    });
  });
}

// The Design tab (D53.4): with no daemon there are no designs to list, and the pane says why rather
// than showing an empty editor. Editing, live sync and Discuss against a real jkb are pinned by
// design.test.mjs and yjs-wire.test.mjs.
test("the Design tab says why it has no designs when the daemon is unreachable", { skip }, async () => {
  await page.getByRole("tab", { name: "Design", exact: true }).click();
  const pane = page.locator("#pane-design");
  await pane.locator(".design-empty", { hasText: "Cannot list designs" }).waitFor();
  // The design tree says so too, rather than offering an empty list.
  await pane.locator(".design-sidebar .sidebar-hint", { hasText: "Cannot list designs" }).waitFor();
});

// The Workflows tab (D53.7): with no daemon there are no templates to draw, and the pane says why.
// The graph, the side panel's save and the lifecycle against a real jkb are pinned by the CLI and
// API tests over the same ops; Contribute's script by workflows.test.mjs.
test("Setup's Workflows section says why it has no agents when the daemon is unreachable", { skip }, async () => {
  await openSection("Workflows");
  const pane = page.locator("#setup-workflows");
  await pane.locator(".plan-hint", { hasText: "Cannot list agent templates" }).waitFor();
  assert.equal(await pane.getByRole("combobox", { name: "Agent set" }).isDisabled(), true);
  // "Workflow" no longer names the agent set: the picker is the only header control it could be.
  assert.equal(await pane.getByRole("combobox", { name: "Workflow", exact: true }).count(), 0);
});

// The Workflows legend: open on first visit, the model's words one per line, and folded by its
// toggle, which the window remembers. With no daemon there is no graph, so it says nothing about
// the strategy; that half is pinned with data by lifecycle-smoke.test.mjs.
test("the Workflows legend defines the terms, and folding it hides them and is remembered", { skip }, async () => {
  await openSection("Workflows");
  const legend = page.locator("#setup-workflows").getByRole("region", { name: "Legend", exact: true });
  const toggle = legend.getByRole("button", { name: "Legend", exact: true });
  await toggle.waitFor();
  assert.equal(await toggle.getAttribute("aria-expanded"), "true", "open on first visit");
  assert.deepEqual(await legend.locator("dt").allInnerTexts(), ["Role", "Agent", "Agent set", "Graph", "Strategy"]);
  assert.equal(await legend.locator(".workflows-legend-changes").count(), 0, "no graph, so nothing on the strategy");
  await toggle.click();
  assert.equal(await toggle.getAttribute("aria-expanded"), "false");
  assert.equal(await legend.locator("dt").count(), 0, "folded, the terms are hidden");
  assert.equal(await page.evaluate(() => window.localStorage.getItem("jkb.app.workflows.legend")), "collapsed");
  await toggle.click();
  assert.equal(await legend.locator("dt").count(), 5);
  assert.equal(await page.evaluate(() => window.localStorage.getItem("jkb.app.workflows.legend")), "expanded");
});

// The Sessions tab (D53.9): with no daemon there is no registry to list and no notification to dot,
// and the pane says why. The join, the dot's rule, the claude/notify feed, the git-file reader and
// re-attach are pinned by sessions.test.mjs (app and core); the ops by the jkb-api tests.
test("the Sessions tab says why it lists nothing when the daemon is unreachable", { skip }, async () => {
  await page.getByRole("tab", { name: "Sessions", exact: true }).click();
  const pane = page.locator("#pane-sessions");
  await pane.locator(".plan-hint", { hasText: "Cannot list sessions" }).waitFor();
  await pane.locator(".design-notice", { hasText: "claude/notify" }).first().waitFor();
  // A notice coming or going never changes the work area's height: it floats over it.
  assert.equal(await pane.locator(".sessions-notices").evaluate((el) => getComputedStyle(el).position), "absolute");
  assert.equal(await page.locator("#tab-sessions .needs-dot").count(), 0, "no dot without a record of one");
  // The Executions tab folded in here: there is no such tab, and a session's history is its History
  // sub-tab, not an overlay. Beside the terminal, the needs-you rail keeps its width with nothing in it.
  assert.equal(await page.getByRole("tab", { name: "Executions", exact: true }).count(), 0);
  assert.equal(await pane.locator('[role="dialog"][aria-label="Timeline"]').count(), 0);
  const rail = pane.getByRole("complementary", { name: "Needs you" });
  assert.match(await rail.textContent(), /No pending requests/);
  assert.equal(await rail.evaluate((el) => Math.round(el.getBoundingClientRect().width)), 300, "the rail's width is fixed, even empty");
});

// The Container tab (D53.8): a button per kit run.sh flag, and an answer from the kit -- on a CI
// runner there is none, so it says how to install one. The kit is found under the ACCOUNT's home,
// not the smoke's HOME, so on a machine with a kit this reads that kit's (read-only) --status. What
// main runs and refuses is pinned by container.test.mjs; run.sh's side by
// scripts/tests/container-status.test.sh.
test("Setup's Container section offers the kit's buttons and says what the kit answered", { skip }, async () => {
  await openSection("Container");
  const pane = page.locator("#setup-container");
  for (const label of ["Build", "Verify", "Install extensions", "Stop", "Remove"]) {
    await pane.getByRole("button", { name: label, exact: true }).waitFor();
  }
  await pane.locator(".container-error, .container-findings").first().waitFor();
});

// The integrated terminal (D53.10), in the Shells tab that replaced the bottom drawer. A new terminal
// is a container terminal, labelled so; "+ host" opens a login shell on the host, where it is a real
// shell. The container side is not exercised here (no dev container in CI): what it runs is pinned by
// terminal.test.mjs.
test("shells open in the Shells tab, in the container by default, and a host shell is a login shell", { skip }, async () => {
  assert.equal(await page.locator(".drawer-toggle, .terminal-drawer").count(), 0, "there is no bottom drawer");
  await page.getByRole("tab", { name: "Shells", exact: true }).click();
  const pane = page.locator("#pane-shells");
  await pane.getByRole("button", { name: "New terminal", exact: true }).click();
  const tab = pane.locator(".terminal-tab").first();
  await tab.waitFor();
  assert.equal(await tab.locator(".target-badge").innerText(), "container");
  // A terminal's target is fixed when it opens (D53.10): there is no toggle to move it.
  assert.equal(await page.getByRole("group", { name: "Where this terminal runs" }).count(), 0);

  await pane.getByRole("button", { name: "New host terminal" }).click();
  const hostTab = pane.locator(".terminal-tab").nth(1);
  await hostTab.locator('.target-badge[data-target="host"]').waitFor();
  assert.equal(await hostTab.locator(".target-badge").innerText(), "host");

  const screen = pane.locator(".terminal-panel:not([hidden]) .xterm");
  await screen.click();
  await page.keyboard.type("echo jkb-$((40 + 2))");
  await page.keyboard.press("Enter");
  await pane.locator(".xterm-rows", { hasText: "jkb-42" }).waitFor({ timeout: 15_000 });

  // A shell's × asks first while a program runs in it, naming the program; Escape keeps it.
  await page.keyboard.type("sleep 300");
  await page.keyboard.press("Enter");
  const ask = page.getByRole("alertdialog");
  const closeHost = async () => {
    await hostTab.getByRole("button", { name: /^Close / }).click();
  };
  // The foreground is read when × is pressed: until the shell has started sleep, it is idle and closes.
  await page.waitForTimeout(2_000);
  await closeHost();
  await ask.waitFor();
  assert.match(await ask.innerText(), /sleep is running in it/);
  await page.keyboard.press("Escape");
  await ask.waitFor({ state: "detached" });
  assert.equal(await pane.locator(".terminal-tab").count(), 2, "Escape kept it open");
  await closeHost();
  await ask.getByRole("button", { name: "Close and end it" }).click();
  await page.waitForFunction(() => document.querySelectorAll("#pane-shells .terminal-tab").length === 1, undefined, { timeout: 15_000 });

  // There is no dev container here, so the container terminal's `docker exec` fails by itself; wait
  // for that before closing it. Closed while that exec is still failing, its end is run inside the
  // container, cannot be confirmed, and the tab rightly stays ("Close the tab again to forget it").
  await tab.locator(".terminal-status[data-failed]").waitFor({ timeout: 15_000 });
  await tab.getByRole("button", { name: /^Close / }).click();
  await page.waitForFunction(() => document.querySelectorAll("#pane-shells .terminal-tab").length === 0, undefined, { timeout: 15_000 });
});
