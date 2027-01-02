//! The built app's layout, in Electron, by geometry (the "landing gate runs the Electron smoke tests"
//! design): for each tab against fixed fixtures, the top bar and the tab strip are uncovered and on one
//! row and the pane fills its frame; the Sessions History's lane labels are uncovered and unclipped and
//! its controls row is one row; the Design Tasks view's rows do not overlap and each task title is one
//! line; the Design Document view draws a hard-wrapped paragraph as one paragraph in the UI font, its
//! code in the mono font and no band behind a span, and finished text with no mark in the text or the
//! margin while the sidebar row shows only what is left; its prose is held to the reading measure, headings
//! in the body text's pixels, while code and tables run wider, and an empty thread margin collapses. Each view is then saved as a PNG (electron-harness.mjs's `shoot`, when JKB_SMOKE_SHOTS names a
//! directory) for a person to read against the design, in the light scheme and in the dark one (the
//! look design). The window's first frame is the page's own ground in each scheme. Two self-tests
//! prove the helpers can fire.
//
// The app talks to the stand-in `jkb serve` (standin-daemon.mjs) answering from fixtures/layout/,
// in a HOME of its own; anything else is refused, which every tab survives. The window is the
// harness's fixed size. The fixtures are drawn as of the run's start (answers.mjs's DRAWN_AT), since
// the app reads the real clock. Times ("3 h ago", an axis's hours) are not asserted on: they move
// with the clock, and the screenshots carry that variance. The Shells tab is checked for its frame only and never shot:
// its content is a live shell prompt.

import assert from "node:assert/strict";
import test, { after, before } from "node:test";

import { countOnce, launch, mainEntry, quit, shoot, SMOKE_TEST_MS, smokeSkip, WINDOW } from "./electron-harness.mjs";
import { LANES_IN_DAY } from "./fixtures/history-lanes.mjs";
import { DECIDE_TASK, DECIDE_TITLE } from "./fixtures/layout/decide.mjs";
import {
  answer,
  DECIDE,
  FINISHED,
  LONG_CODE,
  LONG_PARAGRAPH,
  PARAGRAPH,
  SERVED,
  SESSION,
  TABLE_CELL,
  UNFINISHED,
  WORK,
} from "./fixtures/layout/answers.mjs";
import { WORK_BRANCHES } from "./fixtures/layout/work-frame.mjs";
import { fills, noOverlap, oneLine, oneRow, spans, unclipped, uncovered } from "./layout.mjs";
import { startStandin, unknownOps } from "./standin-daemon.mjs";
import * as fs from "node:fs";
import * as path from "node:path";

const skip = smokeSkip();
// Every test's options: a stall fails as that test, by name, within the bound (electron-harness.mjs).
const opts = { skip, timeout: SMOKE_TEST_MS };

test("every op the layout stand-in answers is one jkb serve has (Request::OPS)", { timeout: SMOKE_TEST_MS }, () => {
  assert.deepEqual(unknownOps(SERVED), [], "the stand-in serves an op jkb does not");
});

let standin;
let app;
let page;

before(async () => {
  if (skip !== undefined) return;
  assert.ok(fs.existsSync(mainEntry), `${mainEntry} is missing: run pnpm run build first`);
  standin = await startStandin({ token: "layout-smoke-token", served: SERVED, answer, prefix: "jkb-app-layout-smoke-" });
  ({ app, page } = await launch(standin.env));
  await page.waitForSelector('[role="tablist"]');
});

after(async () => {
  if (app !== undefined) await quit(app);
  if (standin !== undefined) await standin.close();
});

const say = (what, fact) => `${what}: ${JSON.stringify(fact)}`;

/** The top tab strip's tabs, by id. */
const TABS = ["sessions", "design", "code", "shells", "setup"];

/** Open top tab `id` and wait for its pane. */
async function open(id) {
  await page.locator(`#tab-${id}`).click();
  await page.locator(`#pane-${id}`).waitFor({ state: "visible" });
}

/** The facts every tab must hold: the strip uncovered and on one row, the pane filling its frame. */
async function frame(id) {
  for (const t of TABS) {
    const f = await uncovered(page.locator(`#tab-${t}`));
    assert.ok(f.ok, say(`${id}: the ${t} tab is uncovered`, f));
  }
  const row = await oneRow(page.locator(TABS.map((t) => `#tab-${t}`).join(", ")));
  assert.ok(row.ok, say(`${id}: the tab strip is one row`, row));
  const pane = page.locator(`#pane-${id}`);
  const filled = await fills(pane, page.locator(".panes"));
  assert.ok(filled.ok, say(`${id}: the pane fills its frame`, filled));
}

/**
 * Save the page as `<name>-light` and `<name>-dark`, each scheme emulated in turn, then hand the
 * scheme back to the system's, so the merge queue's artifact shows a view in both. Nothing (and no
 * emulation) when no screenshots are asked for.
 */
async function shootSchemes(name) {
  if (!process.env.JKB_SMOKE_SHOTS) return;
  try {
    for (const colorScheme of ["light", "dark"]) {
      await page.emulateMedia({ colorScheme });
      await shoot(page, `${name}-${colorScheme}`);
    }
  } finally {
    await page.emulateMedia({ colorScheme: null });
  }
}

/**
 * Run `body`, then save the page as `name` (in both schemes) whether it passed or not, so a failing
 * view leaves its picture in the artifact (the Lanes view's did not, 2026-12-20). A failed screenshot
 * never hides the body's own failure.
 */
async function pictured(name, body) {
  let failed = false;
  try {
    await body();
  } catch (e) {
    failed = true;
    throw e;
  } finally {
    try {
      await shootSchemes(failed ? `${name}-failed` : name);
    } catch (e) {
      if (!failed) throw e;
    }
  }
}

/** `#rrggbb` as the `rgb(r, g, b)` a computed style reads. */
const rgb = (hex) => `rgb(${[1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16)).join(", ")})`;

test("the window's first frame is the page's own ground, in the light scheme and in the dark one", opts, async () => {
  // createWindow picks the first frame's colour by nativeTheme before the page has a stylesheet; a
  // frame of the other colour flashes. Held here to the ground the page then computes.
  const main = fs.readFileSync(path.join(import.meta.dirname, "..", "src", "main", "index.ts"), "utf8");
  const literal = /backgroundColor: nativeTheme\.shouldUseDarkColors \? "(#[0-9a-f]{6})" : "(#[0-9a-f]{6})"/i.exec(main);
  assert.ok(literal, "createWindow picks its backgroundColor by nativeTheme");
  try {
    for (const [colorScheme, hex] of [["dark", literal[1]], ["light", literal[2]]]) {
      await page.emulateMedia({ colorScheme });
      const ground = await page.evaluate(() => getComputedStyle(document.body).backgroundColor);
      assert.equal(ground, rgb(hex), `${colorScheme}: the body's ground is createWindow's ${hex}`);
    }
  } finally {
    await page.emulateMedia({ colorScheme: null });
  }
});

for (const id of TABS) {
  test(`${id}: the tab strip is uncovered and one row, and the pane fills its frame`, opts, async () => {
    const check = async () => {
      await open(id);
      await frame(id);
    };
    // The Shells tab is never shot: its content is a live shell prompt.
    if (id === "shells") await check();
    else await pictured(`tab-${id}`, check);
  });
}

/**
 * The top tab now selected, by id, so a test that moves the app can put it back (see `restoring`).
 */
function activeTab() {
  return page.locator('[role="tablist"][aria-label="Sections"] [role="tab"][aria-selected="true"]').evaluate((el) => el.id.replace(/^tab-/, ""));
}

/**
 * Run `body`, then open the top tab that was selected before it, whether it passed or not, so a
 * test that moves the app does not move the tests after it. A failed restore never hides the body's
 * own failure.
 */
async function restoring(body) {
  const found = await activeTab();
  let failed = false;
  try {
    await body();
  } catch (e) {
    failed = true;
    throw e;
  } finally {
    try {
      await open(found);
    } catch (e) {
      if (!failed) throw e;
    }
  }
}

/**
 * Open the first session's History in the Lanes view and wait for a lane label. Each step selects
 * rather than toggles, so it holds from any state, a reload's included.
 */
async function openLanes() {
  await open("sessions");
  const pane = page.locator("#pane-sessions");
  await pane.locator(".session-chip").first().click();
  await pane.getByRole("tablist", { name: "Session", exact: true }).getByRole("tab", { name: "History", exact: true }).click();
  await pane.getByRole("radiogroup", { name: "View" }).getByRole("radio", { name: "Lanes" }).click();
  await pane.locator(".lanes-grid button.lanes-label").first().waitFor();
  return pane;
}

test("Sessions, History in Lanes: every lane label is uncovered and unclipped, and the controls are one row", opts, () =>
  pictured("sessions-history-lanes", async () => {
    const pane = await openLanes();
    const labels = pane.locator(".lanes-grid button.lanes-label");
    const grid = pane.locator(".lanes-grid");
    const n = await countOnce(labels, LANES_IN_DAY);
    assert.equal(n, LANES_IN_DAY, `every lane is drawn, grouped (${n})`);
    for (let i = 0; i < n; i += 1) {
      const label = labels.nth(i);
      const u = await uncovered(label);
      assert.ok(u.ok, say(`lane label ${i} is uncovered`, u));
      const c = await unclipped(label, grid);
      assert.ok(c.ok, say(`lane label ${i} is unclipped`, c));
    }
    const controls = pane.locator(".journal-controls").first().locator("button, [role=radio]");
    const row = await oneRow(controls);
    assert.ok(row.ok, say("the History controls are one row", row));
    const chips = pane.locator(".journal-held .journal-chip");
    const overlap = await noOverlap(chips);
    assert.ok(overlap.ok, say("no task pill overlaps another", overlap));
    for (let i = 0; i < (await chips.count()); i += 1) {
      const u = await uncovered(chips.nth(i));
      assert.ok(u.ok, say(`task pill ${i} is uncovered`, u));
    }
  }));

/**
 * The session's Work sub-tab: its staging frame. The stand-in session's checkout is outside the repos
 * directory, so its branch is drawn as not known, with the reason, and its untargeted work is offered
 * no branch — never a merged or open guess.
 */
test("Sessions, Work: the staging frame's sections do not overlap, and their headings are uncovered and one line", opts, () =>
  pictured("sessions-work", async () => {
    await open("sessions");
    const pane = page.locator("#pane-sessions");
    await pane.locator(".session-chip").first().click();
    await pane.getByRole("tablist", { name: "Session", exact: true }).getByRole("tab", { name: "Work", exact: true }).click();
    // The staging frame is the list view; the sub-tab opens on the floor.
    await pane.getByRole("button", { name: "Everything as a list", exact: true }).click();
    const sections = pane.locator(".work-tree > section");
    await sections.first().waitFor();
    await pane.locator(".work-staging[data-state]").first().waitFor();
    const overlap = await noOverlap(sections);
    assert.ok(overlap.ok, say("no section of the frame overlaps another", overlap));
    const heads = pane.locator(".work-tree .work-landing-head");
    for (let i = 0; i < (await heads.count()); i += 1) {
      const u = await uncovered(heads.nth(i));
      assert.ok(u.ok, say(`section heading ${i} is uncovered`, u));
      const l = await oneLine(heads.nth(i));
      assert.ok(l.ok, say(`section heading ${i} is one line`, l));
    }
    const state = await pane.locator(".work-staging").first().getAttribute("data-state");
    assert.equal(state, "unknown", "a branch the repository did not answer for is not known, never open or merged");
    const titles = pane.locator(".work-tree .task-title");
    for (let i = 0; i < (await titles.count()); i += 1) {
      const l = await oneLine(titles.nth(i));
      assert.ok(l.ok, say(`task title ${i} is one line`, l));
    }
  }));

/**
 * The Work sub-tab's frame as the repository tells it (fixtures/layout/work-frame.mjs): the session
 * answers with staging work, and main's checkout and branch reads answer through stand-in handlers put
 * in its place for this test — the host jkb is never run. Open branches with their counts, buckets and
 * pending items, the stranded work, the offer with its choices and the history fold are all drawn.
 */
test("Sessions, Work: an open frame draws its branches, buckets, pending items, offer and history without overlap", opts, () =>
  restoring(() =>
    pictured("sessions-work-open", async () => {
      WORK.on = true;
      try {
        await app.evaluate(({ ipcMain }, fx) => {
          ipcMain.removeHandler("jkb:sessions:place");
          ipcMain.handle("jkb:sessions:place", () => ({ ok: true, value: fx.place }));
          ipcMain.removeHandler("jkb:code:branches");
          ipcMain.handle("jkb:code:branches", () => ({ ok: true, value: fx.branches }));
        }, { place: { root: WORK_BRANCHES.top, repo: "jkb", branch: "fleet/next" }, branches: WORK_BRANCHES });
        await open("sessions");
        const pane = page.locator("#pane-sessions");
        await pane.getByRole("button", { name: "Refresh", exact: true }).click();
        await pane.locator(".session-chip").first().click();
        await pane.getByRole("tablist", { name: "Session", exact: true }).getByRole("tab", { name: "Work", exact: true }).click();
        // The staging frame is the list view; the sub-tab opens on the floor.
        await pane.getByRole("button", { name: "Everything as a list", exact: true }).click();
        const next = pane.locator('.work-staging[aria-label="Staging branch fleet/next"][data-state="open"]');
        await next.waitFor();
        await pane.locator(".work-history > summary").click();
        for (const bucket of ["landable", "review", "waiting", "design"]) {
          assert.equal(await next.locator(`.work-bucket[data-bucket="${bucket}"]`).count(), 1, `the ${bucket} bucket is drawn`);
        }
        assert.match(await next.locator(".work-staging-state").innerText(), /12 commits not in main yet · 3 not pushed · PR #99 open/);
        const pending = await next.locator(".work-pending li").allInnerTexts();
        assert.equal(pending.length, 2, say("a running landing and a waiting push", pending));
        assert.equal(await pane.locator('.work-staging[aria-label="Staging branch fleet/side"][data-state="open"]').count(), 1);
        assert.equal(await pane.locator('section[aria-label="Set to land on fleet/old"]').count(), 1, "stranded work is drawn apart");
        const choices = await pane.locator('section[aria-label="No land target"] select option').allInnerTexts();
        assert.deepEqual(choices, ["fleet/next", "fleet/side"], "the checkout's branch first, the other choosable");
        assert.equal(await pane.locator(".work-history-row").count(), 2, "the merged and the gone branch");
        const sections = pane.locator(".work-tree > section, .work-tree > details");
        const overlap = await noOverlap(sections);
        assert.ok(overlap.ok, say("no section of the frame overlaps another", overlap));
        const heads = pane.locator(".work-tree .work-landing-head, .work-tree .work-bucket-head");
        for (let i = 0; i < (await heads.count()); i += 1) {
          const u = await uncovered(heads.nth(i));
          assert.ok(u.ok, say(`heading ${i} is uncovered`, u));
          const l = await oneLine(heads.nth(i));
          assert.ok(l.ok, say(`heading ${i} is one line`, l));
        }
        // Two pictures: the stranded work, the offer and the history at the foot, then the open
        // branch at the head (the picture `pictured` takes).
        await pane.locator(".work-history").scrollIntoViewIfNeeded();
        await shootSchemes("sessions-work-history");
        await next.evaluate((el) => el.scrollIntoView({ block: "start" }));
      } finally {
        WORK.on = false;
      }
    }),
  ));

/** Show the rail's switch position named `label` ("Run requests" or "Read & decide"), once the rail is drawn. */
async function railShows(pane, label) {
  const position = pane.locator(".needs-rail").getByRole("radiogroup", { name: "What the rail shows" }).getByRole("radio", { name: new RegExp(`^${label}`) });
  await position.waitFor();
  if ((await position.getAttribute("aria-checked")) !== "true") await position.click();
  await pane.locator(`.needs-rail .rail-switch [aria-checked="true"]`, { hasText: label }).waitFor();
}

/**
 * The rail's switch (the Sessions tab design's needs-you rail): Run requests | Read & decide, each
 * with its count, on one row within the rail's fixed width, uncovered, in the light scheme and the
 * dark; the terminal's box is the same with either position shown, so the terminal's size never
 * depends on the rail. With a design waiting here and in another session, Read & decide lists both,
 * this session's first, and its count is 2 while Run requests shows.
 */
test("Sessions, the rail's switch: one row within the rail's width, either position leaving the terminal's size as it was", opts, () =>
  restoring(() =>
    pictured("sessions-rail-switch", async () => {
      DECIDE.on = true;
      try {
        await open("sessions");
        const pane = page.locator("#pane-sessions");
        await pane.getByRole("button", { name: "Refresh", exact: true }).click();
        await pane.locator(".session-chip").first().click();
        await pane.getByRole("tablist", { name: "Session", exact: true }).getByRole("tab", { name: /^Terminal/ }).click();
        const rail = pane.locator(".needs-rail");
        const sw = rail.locator(".rail-switch");
        await railShows(pane, "Run requests");
        await page.waitForFunction(() => document.querySelector('.rail-switch [data-position="decide"] .rail-switch-count')?.textContent === "2");
        assert.equal(await sw.locator('[data-position="decide"] .rail-switch-count').getAttribute("data-alert"), "true", "the hidden count is alert-coloured");
        const box = (l) => l.evaluate((el) => {
          const r = el.getBoundingClientRect();
          return { x: r.x, y: r.y, width: r.width, height: r.height };
        });
        const stage = pane.locator(".session-stage");
        const withRequests = await box(stage);
        await shootSchemes("sessions-rail-switch-requests");
        for (const scheme of ["light", "dark"]) {
          await page.emulateMedia({ colorScheme: scheme });
          try {
            const row = await oneRow(sw.locator('[role="radio"]'));
            assert.ok(row.ok, say(`${scheme}: the switch is one row`, row));
            for (const p of ["requests", "decide"]) {
              const one = await oneLine(sw.locator(`[data-position="${p}"]`));
              assert.ok(one.ok, say(`${scheme}: ${p} is one line`, one));
              const u = await uncovered(sw.locator(`[data-position="${p}"]`));
              assert.ok(u.ok, say(`${scheme}: ${p} is uncovered`, u));
            }
            const [s, r] = [await box(sw), await box(rail)];
            assert.ok(s.x >= r.x - 0.5 && s.x + s.width <= r.x + r.width + 0.5, say(`${scheme}: the switch is within the rail`, { s, r }));
          } finally {
            await page.emulateMedia({ colorScheme: null });
          }
        }
        await railShows(pane, "Read & decide");
        const rows = rail.locator("[data-waiting-task]");
        await rows.nth(1).waitFor();
        assert.deepEqual(await rows.evaluateAll((els) => els.map((el) => el.getAttribute("data-waiting-task"))), [DECIDE_TASK, "task:d-other"], "this session's first");
        assert.deepEqual(await box(stage), withRequests, "the terminal's box is the same with either position shown");
        await shootSchemes("sessions-rail-switch-decide");
        await railShows(pane, "Run requests");
        assert.deepEqual(await box(stage), withRequests);
      } finally {
        DECIDE.on = false;
      }
    }),
  ));

/**
 * A design waiting on you (fixtures/layout/decide.mjs): the rail's row offers *Read & decide*, which
 * opens the design in a sub-tab of its own, named by the task; its head, summary, declared decisions
 * and foot are uncovered, the head and the buttons each one row, and the design scrolls between them.
 */
test("Sessions, a design waiting on you: Read & decide opens it in its own tab, with Approve and Reject", opts, () =>
  restoring(() =>
    pictured("sessions-design-decision", async () => {
      DECIDE.on = true;
      try {
        await open("sessions");
        const pane = page.locator("#pane-sessions");
        await pane.getByRole("button", { name: "Refresh", exact: true }).click();
        await pane.locator(".session-chip").first().click();
        await pane.getByRole("tablist", { name: "Session", exact: true }).getByRole("tab", { name: /^Terminal/ }).click();
        // The rail is where the window left it (Run requests): a design arriving only moves Read &
        // decide's count, and the operator switches to it.
        await railShows(pane, "Read & decide");
        const decide = pane.locator(`.needs-rail [data-waiting-task="${DECIDE_TASK}"]`).getByRole("button", { name: "Read & decide", exact: true });
        await decide.waitFor();
        await shootSchemes("sessions-design-rail");
        const tab = pane.getByRole("tablist", { name: "Session", exact: true }).getByRole("tab", { name: /· design$/ });
        // The terminal area's open-work row opens the same tab the rail's does.
        await pane.locator(".session-work .task-title", { hasText: DECIDE_TITLE }).click();
        await tab.waitFor();
        await pane.locator(".design-decision .overlay-head").getByRole("button", { name: "Close the design" }).click();
        await tab.waitFor({ state: "detached" });
        await pane.getByRole("tablist", { name: "Session", exact: true }).getByRole("tab", { name: /^Terminal/ }).click();
        await decide.click();
        await tab.waitFor();
        assert.match(await tab.textContent(), /^Approve its design rows… · design/, say("the tab is named by the task, cut to 24", DECIDE_TITLE));
        const view = pane.locator(".design-decision");
        await view.locator(".design-card").waitFor();
        for (const part of [".overlay-head", ".review-summary", ".design-decision-kinds", ".overlay-foot"]) {
          const u = await uncovered(view.locator(part).first());
          assert.ok(u.ok, say(`${part} is uncovered`, u));
        }
        const close = await uncovered(view.locator(".overlay-head").getByRole("button", { name: "Close the design" }));
        assert.ok(close.ok, say("the head's × is uncovered", close));
        const buttons = await oneRow(view.locator(".overlay-foot > button"));
        assert.ok(buttons.ok, say("Approve and Reject are one row", buttons));
        assert.equal(await view.getByRole("button", { name: "Reject", exact: true }).isDisabled(), true, "Reject waits for a note");
        assert.equal(await view.getByRole("button", { name: "Approve", exact: true }).isDisabled(), false);
        await view.locator(".design-decision-note textarea").fill("Split the second step: the digest check is its own change.");
        assert.equal(await view.getByRole("button", { name: "Reject", exact: true }).isDisabled(), false, "a note lets Reject through");
        await view.locator(".design-decision-earlier > summary").click();
      } finally {
        DECIDE.on = false;
      }
    }),
  ));

/** Open the design waiting on you from the rail, in the session the stand-in answers with, and wait for its card. */
async function openDecision() {
  await open("sessions");
  const pane = page.locator("#pane-sessions");
  await pane.getByRole("button", { name: "Refresh", exact: true }).click();
  await pane.locator(".session-chip").first().click();
  const strip = pane.getByRole("tablist", { name: "Session", exact: true });
  // A design tab left open by an earlier test still shows the design it read: close it first.
  const left = strip.getByRole("tab", { name: /· design$/ });
  if ((await left.count()) > 0) {
    await left.click();
    await pane.locator(".design-decision .overlay-head").getByRole("button", { name: "Close the design" }).click();
    await left.waitFor({ state: "detached" });
  }
  await strip.getByRole("tab", { name: /^Terminal/ }).click();
  await railShows(pane, "Read & decide");
  await pane.locator(`.needs-rail [data-waiting-task="${DECIDE_TASK}"]`).getByRole("button", { name: "Read & decide", exact: true }).click();
  const view = pane.locator(".design-decision");
  await view.locator(".design-card").waitFor();
  return { pane, view };
}

/**
 * A long design waiting on you (fixtures/layout/decide.mjs's LONG_DESIGN, a real one): the card and
 * every fold span the pane; a prose line is held to the reading measure, in the prose font's pixels,
 * and a heading to the same; the card opens at the top, unscrolled, within one window height; a
 * Contents entry opens its part and shows it; Open all opens every part. Then the Decisions sub-tab:
 * its sections span the sub-tab, what needs you is open, and Decided (N) is closed.
 */
test("Sessions, a long design waiting on you: a card, then the design folded part by part, every block the pane's width", opts, () =>
  restoring(() =>
    pictured("sessions-design-decision-long", async () => {
      DECIDE.on = true;
      DECIDE.long = true;
      try {
        const { pane, view } = await openDecision();
        const body = view.locator(".overlay-body");
        const parts = view.locator(".design-part");
        await parts.first().waitFor();
        // The card first, at the top, unscrolled, and no taller than the window.
        const top = await body.evaluate((el) => {
          const card = el.querySelector(".design-card").getBoundingClientRect();
          const b = el.getBoundingClientRect();
          return { scrollTop: el.scrollTop, cardTop: card.top, cardHeight: card.height, bodyTop: b.top };
        });
        assert.equal(top.scrollTop, 0, say("the design opens unscrolled", top));
        assert.ok(top.cardTop >= top.bodyTop && top.cardTop - top.bodyTop < 40, say("the card is first in the body", top));
        assert.ok(top.cardHeight <= WINDOW.height, say("the card fits in one window height", top));
        const summary = await uncovered(view.locator(".design-card-summary"));
        assert.ok(summary.ok, say("the summary is uncovered", summary));
        // Every block spans the pane: the card, and each fold (the shadow's margin counted).
        const card = await spans(view.locator(".design-card"), body, 1);
        assert.ok(card.ok, say("the card spans the pane", card));
        const n = await parts.count();
        assert.ok(n >= 10, say("the long design is folded part by part", { n }));
        for (let i = 0; i < n; i += 1) {
          const s = await spans(parts.nth(i), body, 1);
          assert.ok(s.ok, say(`fold ${i} spans the pane`, s));
        }
        assert.equal(await view.locator(".design-part[open]").count(), 0, "every fold starts closed");
        // The guard fires: a fold held to half the pane does not span it.
        await parts.first().evaluate((el) => (el.style.maxWidth = "50%"));
        assert.equal((await spans(parts.first(), body, 1)).ok, false, "a narrowed fold is caught");
        await parts.first().evaluate((el) => (el.style.maxWidth = ""));
        // A prose line is held to the measure (Wide, 100ch in the prose font), a heading to the same pixels.
        const prose = await view.locator(".design-card .design-prose").first().evaluate((root) => {
          const probe = document.createElement("div");
          Object.assign(probe.style, { position: "absolute", visibility: "hidden", width: "100ch" });
          root.append(probe);
          const ch100 = probe.getBoundingClientRect().width;
          probe.remove();
          const lines = [...document.querySelectorAll(".design-decision .design-prose .design-line")];
          const widest = Math.max(...lines.map((l) => l.getBoundingClientRect().width));
          const line = lines[0];
          const heading = document.querySelector(".design-decision .design-prose .design-heading");
          return {
            ch100,
            widest,
            lineMax: Number.parseFloat(getComputedStyle(line).maxWidth),
            headingMax: heading === null ? null : Number.parseFloat(getComputedStyle(heading).maxWidth),
            font: getComputedStyle(line).fontFamily,
            pane: document.querySelector(".design-decision .overlay-body").clientWidth,
          };
        });
        assert.ok(Math.abs(prose.lineMax - prose.ch100) <= 1, say("a prose line is held to 100ch in the prose font", prose));
        assert.ok(prose.widest <= prose.ch100 + 1, say("no prose line runs past the measure", prose));
        assert.ok(prose.pane > prose.ch100 + 50, say("the pane is wider than the measure, so the guard can fire", prose));
        assert.ok(!/monospace/.test(prose.font), say("the prose is in the UI font", prose));
        // Contents: an entry opens its part and brings it into view.
        const entry = view.locator(".design-contents button", { hasText: "3. THE VIEW" });
        const at = await entry.getAttribute("data-goto");
        await entry.click();
        const target = view.locator(`.design-part[data-part="${at}"]`);
        await view.locator(`.design-part[data-part="${at}"][open]`).waitFor();
        await page.waitForFunction(
          ([sel]) => {
            const b = document.querySelector(".design-decision .overlay-body").getBoundingClientRect();
            const t = document.querySelector(sel).getBoundingClientRect();
            return t.top >= b.top - 1 && t.top < b.bottom - 20;
          },
          [`.design-decision .design-part[data-part="${at}"]`],
        );
        assert.equal(await view.locator(".design-part[open]").count(), 1, "only that part opened");
        assert.ok(await target.isVisible());
        // Open all opens every part; Close all closes them.
        await view.getByRole("button", { name: "Open all", exact: true }).click();
        assert.equal(await countOnce(view.locator(".design-part[open]"), n), n, "Open all opens every part");
        await view.getByRole("button", { name: "Close all", exact: true }).click();
        assert.equal(await countOnce(view.locator(".design-part[open]"), 0), 0, "Close all closes them");
        await body.evaluate((el) => (el.scrollTop = 0));

        // The Decisions sub-tab: full width, what needs you open, the rest under a closed Decided (N).
        await pane.getByRole("tablist", { name: "Session", exact: true }).getByRole("tab", { name: /^Decisions/ }).click();
        const decided = pane.locator(".approved-decided");
        await decided.waitFor();
        const subtab = pane.locator(".agents-page");
        const sections = pane.locator(".decisions-page .rules-section");
        for (let i = 0; i < (await sections.count()); i += 1) {
          const s = await spans(sections.nth(i), subtab, 1);
          assert.ok(s.ok, say(`Decisions section ${i} spans the sub-tab`, s));
        }
        assert.equal(await decided.evaluate((el) => el.open), false, "Decided is closed");
        assert.match(await decided.locator("> summary").textContent(), /Decided \(3\)/);
        const attention = pane.locator(".approved-without-you > .approved-list > .approved-entry");
        assert.equal(await attention.count(), 2, "the new one and the one sent back to you");
        assert.equal(await pane.locator(".approved-without-you > .approved-list .approved-entry-fold[open]").count(), 2, "both open");
        await shootSchemes("sessions-decisions-page");
      } finally {
        DECIDE.on = false;
        DECIDE.long = false;
      }
    }),
  ));

test(`Design, Tasks: rows do not overlap and every task title is one line (${SESSION})`, opts, () =>
  pictured("design-tasks", async () => {
    await open("design");
    await page.locator(".design-sidebar .design-tree").waitFor();
    await page.locator(".design-sidebar").getByRole("button", { name: "Shown", exact: true }).click();
    await page.locator("#view-tasks").click();
    const rows = page.locator("#view-pane-tasks .plan-tasks > li");
    await rows.nth(2).waitFor();
    const overlap = await noOverlap(rows);
    assert.ok(overlap.ok, say("no task row overlaps another", overlap));
    const titles = page.locator("#view-pane-tasks .plan-tasks .task-title");
    for (let i = 0; i < (await titles.count()); i += 1) {
      const l = await oneLine(titles.nth(i));
      assert.ok(l.ok, say(`task title ${i} is one line`, l));
    }
  }));

test("Design, Document: a hard-wrapped paragraph is one paragraph in the UI font, code is monospace, spans have no band", opts, () =>
  pictured("design-document", async () => {
    await open("design");
    await page.locator(".design-sidebar .design-tree").waitFor();
    await page.locator(".design-sidebar").getByRole("button", { name: "Shown", exact: true }).click();
    await page.locator("#view-design").click();
    const doc = page.locator("#view-pane-design .design-editor");
    await doc.locator(".cm-line .cm-md-code").first().waitFor();
    await doc.locator(".cm-state-span").first().waitFor();
    const seen = await doc.evaluate(
      (root, { first, last }) => {
        // A family as the page resolves it: a probe set to the token, read back computed.
        const family = (token) => {
          const probe = document.createElement("span");
          probe.style.fontFamily = `var(${token})`;
          root.append(probe);
          const f = getComputedStyle(probe).fontFamily;
          probe.remove();
          return f;
        };
        const lines = [...root.querySelectorAll(".cm-line")];
        const para = lines.find((l) => l.textContent.includes(first));
        const fence = lines.find((l) => l.classList.contains("cm-md-codeblock") && l.textContent.includes("fenced code"));
        const code = root.querySelector(".cm-line .cm-md-code");
        const bands = [...root.querySelectorAll(".cm-state-span")]
          .map((s) => getComputedStyle(s).backgroundColor)
          .filter((c) => c !== "transparent" && c !== "rgba(0, 0, 0, 0)");
        return {
          ui: family("--font-ui"),
          mono: family("--font-mono"),
          para: para === undefined ? null : { font: getComputedStyle(para).fontFamily, text: para.textContent },
          wholeParagraph: para !== undefined && para.textContent.includes(last),
          fence: fence === undefined ? null : getComputedStyle(fence).fontFamily,
          code: code === null ? null : getComputedStyle(code).fontFamily,
          spans: root.querySelectorAll(".cm-state-span").length,
          bands,
        };
      },
      { first: PARAGRAPH[0], last: PARAGRAPH[2] },
    );
    assert.ok(seen.para !== null, say("the paragraph is drawn", seen));
    assert.ok(!/monospace/.test(seen.ui), say("the UI font is no monospace stack", seen));
    assert.equal(seen.para.font, seen.ui, say("the paragraph is in the UI font, not the base theme's monospace", seen));
    assert.equal(seen.fence, seen.mono, say("the fenced block is in the mono font", seen));
    assert.equal(seen.code, seen.mono, say("the inline code is in the mono font", seen));
    assert.ok(seen.wholeParagraph, say("the three source lines draw as one line block: one paragraph", seen));
    assert.ok(seen.spans > 0, say("the approved span is drawn", seen));
    assert.deepEqual(seen.bands, [], say("no span has a band behind it", seen));
  }));

test("Design, Document: finished text is unmarked", opts, () =>
  pictured("design-document-finished", async () => {
    await open("design");
    await page.locator(".design-sidebar .design-tree").waitFor();
    await page.locator(".design-sidebar").getByRole("button", { name: "Shown", exact: true }).click();
    await page.locator("#view-design").click();
    const doc = page.locator("#view-pane-design .design-editor");
    await doc.locator(".cm-state-implemented").first().waitFor();
    await doc.locator(".cm-state-gutter .cm-state-bar").first().waitFor();
    const seen = await doc.evaluate(
      (root, { finished, unfinished }) => {
        const line = (text) => [...root.querySelectorAll(".cm-line")].find((l) => l.textContent.includes(text));
        // The margin's element beside a line: the gutter element whose top is the line's. A line
        // with no marker may have none (the gutter renders no empty elements).
        const gutterOf = (l) => {
          const top = l.getBoundingClientRect().top;
          return [...root.querySelectorAll(".cm-state-gutter .cm-gutterElement")].find((g) => Math.abs(g.getBoundingClientRect().top - top) < 2);
        };
        const done = line(finished);
        const todo = line(unfinished);
        const span = done?.querySelector(".cm-state-implemented");
        return {
          done: done === undefined ? null : { bar: gutterOf(done)?.querySelector(".cm-state-bar") != null },
          decoration: span === null || span === undefined ? null : getComputedStyle(span).textDecorationLine,
          underlineClass: span?.classList.contains("cm-state-span") ?? null,
          todo: todo === undefined ? null : { proposed: gutterOf(todo)?.querySelector(".cm-state-bar-proposed") != null },
        };
      },
      { finished: FINISHED, unfinished: UNFINISHED },
    );
    assert.ok(seen.done !== null && seen.todo !== null, say("both lines are drawn", seen));
    assert.equal(seen.done.bar, false, say("the finished line has no bar in the margin", seen));
    assert.equal(seen.decoration, "none", say("the finished text is not underlined", seen));
    assert.equal(seen.underlineClass, false, say("the finished text has no underline class", seen));
    assert.equal(seen.todo.proposed, true, say("the unfinished line keeps its proposed bar", seen));

    const row = page.locator(".design-sidebar .tree-row").filter({ has: page.getByRole("button", { name: "Shown", exact: true }) });
    assert.equal(await row.locator(".tree-bar").count(), 0, "the row draws no state bar");
    const counts = row.locator(".tree-review");
    await counts.waitFor();
    assert.match(await counts.textContent(), /3 tasks/, "the row shows its open tasks");
    const u = await uncovered(counts);
    assert.ok(u.ok, say("the row's counts are uncovered", u));
    const l = await oneLine(counts);
    assert.ok(l.ok, say("the row's counts are one line", l));
  }));

/** Open the fixture design's Document view, its long paragraph drawn. */
async function openDocument() {
  await open("design");
  await page.locator(".design-sidebar .design-tree").waitFor();
  await page.locator(".design-sidebar").getByRole("button", { name: "Shown", exact: true }).click();
  await page.locator("#view-design").click();
  const doc = page.locator("#view-pane-design .design-editor");
  await doc.locator(".cm-line", { hasText: LONG_PARAGRAPH.slice(0, 40) }).waitFor();
  await doc.locator(".cm-line.cm-md-table").first().waitFor();
  return doc;
}

/** Pick reading measure `name` (Narrow, Wide or Full) and wait for the page to take it. */
async function pickMeasure(name) {
  const radio = page.locator("#view-pane-design .measure-picker").getByRole("radio", { name, exact: true });
  await radio.click();
  await page.locator(`#view-pane-design .document-with-margin[data-measure="${name.toLowerCase()}"]`).waitFor();
}

/** The Document view's line geometry: what the reading measure is held against. */
function measureFacts(doc) {
  return doc.evaluate(
    (root, { para, code, cell }) => {
      const lines = [...root.querySelectorAll(".cm-line")];
      const line = (pred) => {
        const l = lines.find(pred);
        if (l === undefined) return null;
        const r = l.getBoundingClientRect();
        return { maxWidth: getComputedStyle(l).maxWidth, width: r.width, left: r.left, right: r.right };
      };
      // 100ch in the prose font, as .cm-content resolves it: a probe beside the content, never in it,
      // which CodeMirror owns.
      const scroller = root.querySelector(".cm-scroller");
      const probe = document.createElement("div");
      Object.assign(probe.style, { position: "absolute", visibility: "hidden", width: "100ch" });
      scroller.append(probe);
      const ch100 = probe.getBoundingClientRect().width;
      probe.remove();
      const content = root.querySelector(".cm-content").getBoundingClientRect();
      const margin = document.querySelector("#view-pane-design .thread-margin");
      return {
        ch100,
        content: { left: content.left, right: content.right, width: content.width },
        para: line((l) => l.textContent.includes(para)),
        h1: line((l) => l.classList.contains("cm-md-h1")),
        code: line((l) => l.classList.contains("cm-md-codeblock") && l.textContent.includes(code)),
        table: line((l) => l.classList.contains("cm-md-table") && l.textContent.includes(cell)),
        margin: margin === null ? null : { collapsed: margin.hasAttribute("data-collapsed"), width: margin.getBoundingClientRect().width },
        checked: document.querySelector('#view-pane-design .measure-picker [aria-checked="true"]')?.textContent ?? null,
      };
    },
    { para: LONG_PARAGRAPH.slice(0, 40), code: LONG_CODE.slice(0, 20), cell: TABLE_CELL },
  );
}

const px = (s) => Number.parseFloat(s);

// It reloads the page, which drops every pane's state, and leaves the Design tab open: `restoring`
// puts back the top tab it found, and a later test that needs more than a tab opens it itself.
test("Design, Document: prose holds the measure; code and tables may be wider; an empty margin collapses", opts, () =>
  restoring(() => pictured("design-measure", async () => {
    // The app runs in a HOME of its own, so nothing is stored yet: this is the default.
    const doc = await openDocument();
    const wide = await measureFacts(doc);
    assert.equal(wide.checked, "Wide", say("Wide is the default, and checked", wide));
    assert.ok(wide.para !== null && wide.h1 !== null && wide.code !== null && wide.table !== null, say("every line is drawn", wide));
    assert.ok(Math.abs(px(wide.para.maxWidth) - wide.ch100) <= 1, say("a prose line is held to 100ch in the prose font", wide));
    // The guard that fires: an unregistered --design-line-max lets the h1 resolve 100ch in its own font.
    assert.equal(wide.h1.maxWidth, wide.para.maxWidth, say("the heading is held to the body text's measure, in the same pixels", wide));
    assert.ok(wide.content.width > wide.ch100 + 50, say("the window is wide enough for code to run past the measure", wide));
    for (const which of ["code", "table"]) {
      const l = wide[which];
      assert.ok(l.width > wide.para.width + 50, say(`the ${which} line is wider than the prose line`, wide));
      assert.ok(l.left >= wide.content.left - 1 && l.right <= wide.content.right + 1, say(`the ${which} line stays inside the editor`, wide));
    }
    assert.ok(wide.margin !== null && wide.margin.collapsed, say("a margin with no thread and no draft is collapsed", wide));
    assert.ok(wide.margin.width < 300, say("a collapsed margin gives its width away", wide));

    await pickMeasure("Narrow");
    const narrow = await measureFacts(doc);
    const ratio = px(narrow.para.maxWidth) / px(wide.para.maxWidth);
    assert.ok(Math.abs(ratio - 0.8) < 0.01, say("Narrow is 80ch: 0.8 of Wide", { ratio, narrow }));
    assert.ok(narrow.para.width <= px(narrow.para.maxWidth) + 1, say("the prose line is held to Narrow", narrow));

    await pickMeasure("Full");
    const full = await measureFacts(doc);
    assert.ok(Math.abs(full.para.width - full.content.width) <= 1, say("at Full a prose line runs the editor's width", full));
    await frame("design");

    // Kept as the sidebar's width is: a reload restores the last choice.
    await page.reload();
    await page.waitForSelector('[role="tablist"]');
    const again = await measureFacts(await openDocument());
    assert.equal(again.checked, "Full", say("the last choice is still selected after a reload", again));
    await pickMeasure("Wide");
  })));

test("the helpers fire: a panel over a lane label is covered, a wrapped pill is more than one line", opts, async () => {
  await openLanes();
  const label = page.locator("#pane-sessions .lanes-grid button.lanes-label").first();
  await label.evaluate((el) => {
    // Scrolled first as `uncovered` scrolls it, so the fixed panel stays over it: earlier tests left
    // the lanes scrolled to their last label, and a label that moves leaves the panel behind.
    el.scrollIntoView({ block: "center", inline: "center" });
    const r = el.getBoundingClientRect();
    const panel = document.createElement("div");
    panel.id = "layout-self-test-panel";
    Object.assign(panel.style, { position: "fixed", left: `${r.left}px`, top: `${r.top}px`, width: `${r.width}px`, height: `${r.height}px`, background: "grey", zIndex: "99999" });
    document.body.append(panel);
  });
  const covered = await uncovered(label);
  await page.evaluate(() => document.getElementById("layout-self-test-panel")?.remove());
  assert.equal(covered.ok, false, say("a panel over the label is reported", covered));

  const chip = page.locator("#pane-sessions .journal-held .journal-chip").first();
  await chip.waitFor();
  const before = await chip.evaluate((el) => el.getAttribute("style"));
  await chip.evaluate((el) => Object.assign(el.style, { width: "40px", whiteSpace: "normal", display: "inline-block" }));
  const wrapped = await oneLine(chip);
  await chip.evaluate((el, s) => (s === null ? el.removeAttribute("style") : el.setAttribute("style", s)), before);
  assert.equal(wrapped.ok, false, say("a pill narrowed to 40 px is reported as wrapped", wrapped));
});
