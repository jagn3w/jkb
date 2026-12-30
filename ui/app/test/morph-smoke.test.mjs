//! The link morph and the Appearance preferences in the built app, in Electron (the Code Factory
//! design, "Link jumps morph the shared element" and "Appearance: the app's own preferences"):
//! - a run request's Jump lifts a box on its command at once, flies it to the task's title in the
//!   Design tab, and leaves nothing behind;
//! - a click mid-flight reaches what it was aimed at and ends the morph, the landing seen again;
//! - a source whose key lands nowhere jumps at once, with nothing left drawn;
//! - a passage's Jump flies to the span's mark in the editor and flashes there for the whole flash,
//!   an editor update during it notwithstanding, under Motion On and Reduced;
//! - with the OS asking for reduced motion nothing flies, and the landing flashes in place;
//! - with Motion set Off (over the bridge) neither;
//! - after every case no landing is left unseen;
//! - choosing Dark sets the scheme for the window, and a relaunch's first frame is dark.
//
// The app talks to the stand-in `jkb serve` answering the layout fixtures plus a run request and
// `task.show` (fixtures/morph.mjs), in a HOME of its own, at the harness's fixed window size.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import test, { after, before } from "node:test";

import { launch, mainEntry, quit, SMOKE_TEST_MS, smokeSkip } from "./electron-harness.mjs";
import { answer, JUMP_REQUEST, SERVED, SPAN_REQUEST } from "./fixtures/morph.mjs";
import { startStandin, unknownOps } from "./standin-daemon.mjs";

const skip = smokeSkip();
// Every test's options: a stall fails as that test, by name, within the bound (electron-harness.mjs).
const opts = { skip, timeout: SMOKE_TEST_MS };

test("every op the morph stand-in answers is one jkb serve has (Request::OPS)", { timeout: SMOKE_TEST_MS }, () => {
  assert.deepEqual(unknownOps(SERVED), [], "the stand-in serves an op jkb does not");
});

let standin;
let app;
let page;

before(async () => {
  if (skip !== undefined) return;
  assert.ok(fs.existsSync(mainEntry), `${mainEntry} is missing: run pnpm run build first`);
  standin = await startStandin({ token: "morph-smoke-token", served: SERVED, answer, prefix: "jkb-app-morph-smoke-" });
  ({ app, page } = await launch(standin.env));
  await page.waitForSelector('[role="tablist"]');
  // The window has the focus, as a window clicked in does: nothing is drawn for one in the background.
  await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0]?.focus());
});

after(async () => {
  if (app !== undefined) await quit(app);
  if (standin !== undefined) await standin.close();
});

/** A run request's card (the Jump to a task's, unless named) in the Sessions tab's rail, the session picked. */
async function requestCard(id = JUMP_REQUEST.id) {
  await page.locator("#tab-sessions").click();
  const pane = page.locator("#pane-sessions");
  const chip = pane.locator(".session-chip").first();
  if ((await chip.getAttribute("data-selected")) === null) {
    await pane.getByRole("button", { name: "Refresh", exact: true }).click();
    await chip.click();
  }
  const card = page.locator(`.request-card[aria-label="Run request ${id}"]`);
  await card.waitFor({ state: "visible" });
  return card;
}

/** A Design Tasks view row's title, the Design tab open on its Tasks view. */
async function taskRow(title) {
  await page.locator("#tab-design").click();
  await page.locator("#view-tasks").click();
  const row = page.locator("#view-pane-tasks .plan-tasks button.plan-task").filter({ hasText: title }).first();
  await row.waitFor({ state: "visible" });
  return row;
}

/**
 * Start recording, in the page: each ghost added (at what time after the start), each element given
 * `data-morph-landing`, each flash (`.morph-block`) added and removed, and, each frame a flash shows,
 * whether it still covers its landing. Read with {@link recorded}. `editorUpdate`: as each flash is
 * added, update the design editor under it — a foreign attribute put on the span's mark, then the
 * editor focused and its selection moved, which CodeMirror answers with an update that redraws the
 * mark's attributes — and note, as `log.hook`, whether it came (the probe gone two frames later).
 */
async function record(editorUpdate = false) {
  await page.evaluate((update) => {
    const MARK = '.cm-content [data-morph-land="span:paragraph"]';
    const updateEditor = () => {
      const mark = document.querySelector(MARK);
      const content = document.querySelector(".cm-content");
      if (mark === null || content === null) return { ran: false };
      mark.setAttribute("data-probe", "");
      content.focus();
      // The selection moved somewhere it is not: inside the mark's own text, one place along.
      const text = document.createTreeWalker(mark, NodeFilter.SHOW_TEXT).nextNode();
      const sel = document.getSelection();
      if (text !== null && sel !== null) sel.collapse(text, sel.anchorNode === text && sel.anchorOffset === 1 ? 2 : 1);
      const out = { ran: true, stripped: undefined };
      requestAnimationFrame(() =>
        requestAnimationFrame(() => {
          out.stripped = document.querySelector(MARK)?.hasAttribute("data-probe") === false;
        }),
      );
      return out;
    };
    const log = { t0: performance.now(), ghosts: [], landing: [], block: [], blockGone: [], uncovered: 0, hook: null };
    window.__morphLog?.observer.disconnect();
    const covers = (b, l) => b.left <= l.left + 1 && b.top <= l.top + 1 && b.right >= l.right - 1 && b.bottom >= l.bottom - 1;
    const watch = (el) => {
      const frame = () => {
        if (!el.isConnected) return;
        const land = document.querySelector(`[data-morph-land="${CSS.escape(el.dataset.key)}"]`);
        if (land === null || !covers(el.getBoundingClientRect(), land.getBoundingClientRect())) log.uncovered++;
        requestAnimationFrame(frame);
      };
      requestAnimationFrame(frame);
    };
    const observer = new MutationObserver((list) => {
      const at = performance.now() - log.t0;
      for (const m of list) {
        if (m.type === "childList") {
          for (const n of m.addedNodes) {
            if (!(n instanceof HTMLElement)) continue;
            if (n.classList.contains("morph-ghost")) log.ghosts.push(at);
            if (n.classList.contains("morph-block")) {
              log.block.push({ at, key: n.dataset.key });
              watch(n);
              if (update) log.hook = updateEditor();
            }
          }
          for (const n of m.removedNodes) if (n instanceof HTMLElement && n.classList.contains("morph-block")) log.blockGone.push(at);
        }
        if (m.type === "attributes" && m.target instanceof Element && m.target.hasAttribute(m.attributeName)) {
          log.landing.push({ at, key: m.target.getAttribute("data-morph-land"), inEditor: m.target.closest(".cm-editor") !== null });
        }
      }
    });
    observer.observe(document.body, { childList: true, subtree: true, attributes: true, attributeFilter: ["data-morph-landing"] });
    window.__morphLog = { log, observer };
  }, editorUpdate);
}

/** What {@link record} saw so far. */
const recorded = () => page.evaluate(() => window.__morphLog.log);

/** Nothing of a morph is left: no ghost, no flash, and no landing left unseen. */
async function settled(what) {
  const left = await page.evaluate(() => ({
    ghosts: document.querySelectorAll(".morph-ghost").length,
    landing: document.querySelectorAll("[data-morph-landing]").length,
    block: document.querySelectorAll(".morph-block").length,
  }));
  assert.deepEqual(left, { ghosts: 0, landing: 0, block: 0 }, `${what}: nothing of the morph is left`);
}

/** Wait until nothing of a morph is left, or fail saying what is. */
async function untilSettled(what, ms = 2_000) {
  await page
    .waitForFunction(() => document.querySelectorAll(".morph-ghost, .morph-block, [data-morph-landing]").length === 0, null, { timeout: ms })
    .catch(() => undefined);
  await settled(what);
}

/** A passage's Jump, with an editor update during the flash: the flash shows for `ms` and covers the mark throughout. */
async function spanJump(what, ms) {
  const card = await requestCard(SPAN_REQUEST.id);
  await record(true);
  await card.getByRole("button", { name: /^Jump/ }).click();
  await page.waitForFunction(() => window.__morphLog.log.blockGone.length > 0, null, { timeout: 3_000 });
  await page.waitForTimeout(100);
  const log = await recorded();
  assert.equal(log.block.length, 1, `${what}: one flash`);
  assert.equal(log.block[0].key, "span:paragraph", `${what}: at the span's mark`);
  assert.deepEqual(log.hook, { ran: true, stripped: true }, `${what}: the editor updated during the flash, redrawing the mark's attributes`);
  const shown = log.blockGone[0] - log.block[0].at;
  assert.ok(shown >= ms - 15, `${what}: the flash showed for ${shown} ms, its whole ${ms} ms, the update notwithstanding`);
  assert.equal(log.uncovered, 0, `${what}: the flash covered the mark at every frame`);
  assert.deepEqual(
    log.landing.filter((l) => l.inEditor),
    [],
    `${what}: nothing was set on the editor's own nodes`,
  );
  await untilSettled(what);
  return log;
}

const TASK_TITLE = '#pane-design .pane-bar h2[data-morph-land="task:origin"]';

test("a run request's Jump lifts its command at once, flies to the task's title, and leaves nothing", opts, async () => {
  const card = await requestCard();
  await record();
  await card.getByRole("button", { name: /^Jump/ }).click();
  // The lift: on the link within a frame of the click, before the jump has read where the task is.
  const lift = await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(document.querySelectorAll(".morph-ghost").length)))));
  assert.ok(lift > 0, "a ghost within a frame of the click");
  await page.locator(TASK_TITLE).waitFor({ state: "visible" });
  await page.waitForFunction(() => window.__morphLog.log.block.length > 0, null, { timeout: 3_000 });
  const log = await recorded();
  assert.deepEqual(
    log.landing.map((l) => l.key),
    ["task:origin"],
    "it flew to the task's title, unseen under the box",
  );
  assert.equal(log.block[0].key, "task:origin", "and flashed there");
  await page.waitForTimeout(400);
  await settled("400 ms after landing");
  assert.equal((await recorded()).block.length, 1, "one flash");
  assert.equal(await page.locator(TASK_TITLE).evaluate((el) => getComputedStyle(el).opacity), "1", "the title is seen");
});

test("a click mid-flight reaches what it was aimed at, removes every ghost and shows the landing again", opts, async () => {
  const card = await requestCard();
  await page.evaluate(() => document.documentElement.style.setProperty("--morph-flight", "2000ms"));
  try {
    await card.getByRole("button", { name: /^Jump/ }).click();
    await page.waitForSelector("[data-morph-landing]", { state: "attached", timeout: 3_000 });
    await page.waitForTimeout(300);
    assert.ok((await page.locator(".morph-ghost").count()) > 0, "still in flight");
    await page.locator("#tab-code").click();
    assert.ok(await page.locator("#pane-code").isVisible(), "the click opened the Code tab");
    await settled("after the click");
    assert.equal(await page.locator(TASK_TITLE).evaluate((el) => getComputedStyle(el).opacity), "1", "the landing is seen again");
  } finally {
    await page.evaluate(() => document.documentElement.style.removeProperty("--morph-flight"));
  }
});

test("a source whose key lands nowhere jumps at once, and nothing is left drawn", opts, async () => {
  await page.locator("#tab-sessions").click();
  // A top tab named as a source of a key no landing carries: the tab still opens.
  await page.evaluate(() => document.querySelector("#tab-code")?.setAttribute("data-morph", "task:nowhere"));
  try {
    await page.locator("#tab-code").click();
    assert.ok(await page.locator("#pane-code").isVisible(), "the jump happened");
    await page.waitForTimeout(500);
    await settled("500 ms after");
  } finally {
    await page.evaluate(() => document.querySelector("#tab-code")?.removeAttribute("data-morph"));
  }
});

test("a passage's Jump flies to the span's mark, and flashes there for its whole --morph-land, an editor update during it notwithstanding", opts, async () => {
  const log = await spanJump("On", 80);
  assert.ok(log.ghosts.length > 0, "a box flew");
});

test("under Reduced, a passage's Jump flashes the span's mark for its whole 120 ms, an editor update during it notwithstanding", opts, async () => {
  await page.evaluate(() => window.jkb.appearance.set({ motion: "reduced" }));
  try {
    await page.waitForFunction(() => document.documentElement.dataset.motion === "reduced");
    const log = await spanJump("Reduced", 120);
    assert.deepEqual(log.ghosts, [], "no ghost");
  } finally {
    await page.evaluate(() => window.jkb.appearance.set({ motion: "system" }));
  }
  await page.waitForFunction(() => document.documentElement.dataset.motion === "on");
});

test("with the OS asking for reduced motion, no ghost is ever drawn and the landing flashes in place", opts, async () => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  try {
    await page.waitForFunction(() => document.documentElement.dataset.motion === "reduced");
    const row = await taskRow("Write the docs");
    await record();
    await row.click();
    await page.waitForFunction(() => window.__morphLog.log.block.length > 0, null, { timeout: 3_000 });
    const log = await recorded();
    assert.deepEqual(log.ghosts, [], "no ghost");
    assert.deepEqual(log.landing, [], "nothing flew");
    assert.equal(log.block[0].key, "task:other", "the landing flashed");
    await untilSettled("after the flash");
  } finally {
    await page.emulateMedia({ reducedMotion: null });
  }
  await page.waitForFunction(() => document.documentElement.dataset.motion === "on");
});

test("with Motion set Off, neither a ghost nor a flash", opts, async () => {
  await page.evaluate(() => window.jkb.appearance.set({ motion: "off" }));
  try {
    await page.waitForFunction(() => document.documentElement.dataset.motion === "off");
    const row = await taskRow("Build the sidebar");
    await record();
    await row.click();
    await page.locator(TASK_TITLE).waitFor({ state: "visible" });
    await page.waitForTimeout(500);
    const log = await recorded();
    assert.deepEqual(log, { ...log, ghosts: [], landing: [], block: [] }, "nothing drawn");
    await settled("Off");
  } finally {
    await page.evaluate(() => window.jkb.appearance.set({ motion: "system" }));
  }
});

test("choosing Dark sets the window's scheme, and a relaunch's first frame is dark", opts, async () => {
  // No emulated scheme: the page follows what main set.
  await page.emulateMedia({ colorScheme: null, reducedMotion: null });
  await page.evaluate(() => window.jkb.appearance.set({ scheme: "dark" }));
  assert.equal(await app.evaluate(({ nativeTheme }) => nativeTheme.themeSource), "dark");
  // The page draws on the dark ground: prefers-color-scheme follows the scheme main set.
  const bg = () => getComputedStyle(document.documentElement).getPropertyValue("--bg").trim().toLowerCase();
  await page.waitForFunction(() => matchMedia("(prefers-color-scheme: dark)").matches, null, { timeout: 5_000 }).catch(() => undefined);
  assert.equal(await page.evaluate(bg), "#0c0c12", "the page's ground is the dark one");
  await quit(app);
  app = undefined;
  ({ app, page } = await launch(standin.env));
  const first = await app.evaluate(({ BrowserWindow, nativeTheme }) => ({ bg: BrowserWindow.getAllWindows()[0]?.getBackgroundColor(), source: nativeTheme.themeSource }));
  assert.equal(first.source, "dark", "read back before the window");
  assert.equal(first.bg?.toLowerCase(), "#0c0c12", "the first frame is the dark ground");
});
